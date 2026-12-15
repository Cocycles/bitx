//! `bitx fork <source> [target-name]` (legacy scopes/component/forking): a new component from an existing
//! one - in the workspace (files copied as they are) or on its remote scope (fetched; its id and names
//! replaced, unless `preserve`; its dependencies saved to the workspace policy). The original's
//! configuration comes along, with `forkedFrom` unless `no_link`.

use crate::program::BIT;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::fs_version::WorkspaceContext;
use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::files::{component_files, WorkspaceIgnore};
use crate::workspace::{BitMapEntry, Workspace};

pub struct ForkOptions {
    pub scope: Option<String>,
    pub path: Option<String>,
    /// update imports of the original across the workspace (workspace components only)
    pub refactor: bool,
    pub preserve: bool,
    /// no forkedFrom
    pub no_link: bool,
    /// the new component's env
    pub env: Option<String>,
    /// none of the original's configuration
    pub skip_config: bool,
}

pub struct ForkReport {
    pub source: String,
    pub target: ComponentId,
    pub dir: String,
    pub remote: bool,
    pub files: usize,
    /// dependencies added to the workspace policy (remote forks)
    pub policy_added: usize,
    pub refactored: Vec<ComponentId>,
}

/// `fork` of every component a pattern names: comma-separated ids, a remote scope's wildcard (`scope/*`), or a
/// workspace pattern (legacy's pattern syntax). Several sources need `--scope` and no target name.
pub fn fork_many(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    sources: &str,
    target_name: Option<&str>,
    opts: &ForkOptions,
) -> Result<Vec<ForkReport>> {
    if !sources.contains([',', '*', '$', '!']) {
        return Ok(vec![fork(ws, remote, sources, target_name, opts)?]);
    }
    let bitmap = ws.bitmap()?;
    let mut ids: Vec<String> = Vec::new();
    for term in sources.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let local = crate::deprecation::matching(ws, &bitmap.entries, term).ok();
        match local {
            Some(found) => ids.extend(found.iter().map(|i| i.to_string())),
            // not in the workspace: a remote id, or a remote scope's wildcard
            None => ids.extend(crate::import::expand_patterns(
                remote,
                &[term.to_string()],
                false,
            )?),
        }
    }
    if ids.len() > 1 && target_name.is_some() {
        bail!("forking several components takes no target name (they keep their names; --scope sets the new scope)");
    }
    ids.iter()
        .map(|id| fork(ws, remote, id, target_name, opts))
        .collect()
}

/// `bitx scope fork <original-scope> [new-scope] [pattern]` (legacy forkScope): every component of a remote scope (or
/// those the pattern names) forked into the new scope (default: the workspace's) under its own name, each in its
/// default directory - moved aside (`_1`, `_2`, …) when it nests with another component's - and the forks' code
/// pointed at each other's new packages and ids.
pub fn fork_scope(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    original: &str,
    new_scope: Option<&str>,
    pattern: Option<&str>,
) -> Result<Vec<ForkReport>> {
    let new_scope = match new_scope {
        Some(s) => s.to_string(),
        None => ws.default_scope()?.unwrap_or_default(),
    };
    let mut ids: Vec<ComponentId> = remote
        .list(original, None)?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    if ids.is_empty() {
        bail!("unable to find components to fork from {original}");
    }
    if let Some(p) = pattern {
        let patterns: Vec<String> = p
            .split(',')
            .map(str::trim)
            .map(|p| {
                if p.starts_with(&format!("{original}/")) {
                    p.to_string()
                } else {
                    format!("{original}/{p}")
                }
            })
            .collect();
        ids.retain(|id| {
            patterns
                .iter()
                .any(|p| crate::models::matches_pattern(id, p) || id.to_string() == *p)
        });
    }
    ids.sort_by_key(|id| id.to_string());
    let bitmap = ws.bitmap()?;
    for id in &ids {
        if let Some(e) = bitmap.entries.iter().find(|e| e.id() == *id) {
            bail!("unable to fork \"{id}\". the workspace has a component \"{}\" with the same name and same scope", e.id_with_version());
        }
    }
    let ws_config = ws.config()?.unwrap_or(Value::Null);
    let default_dir = ws_config["teambit.workspace/workspace"]["defaultDirectory"]
        .as_str()
        .unwrap_or("{scope}/{name}")
        .to_string();
    let mut reports = Vec::new();
    for id in &ids {
        let target = ComponentId::new(&new_scope, &id.name);
        let root_dirs: Vec<String> = ws
            .bitmap()?
            .entries
            .iter()
            .map(|e| e.root_dir().to_string())
            .collect();
        let path = path_beside_others(
            &crate::import::component_dir(&default_dir, &target),
            &root_dirs,
        );
        let opts = ForkOptions {
            scope: Some(new_scope.clone()),
            path: Some(path),
            refactor: false,
            preserve: false,
            no_link: false,
            env: None,
            skip_config: false,
        };
        reports.push(fork(ws, remote, &id.to_string(), None, &opts)?);
    }
    // the forks' imports of each other: the new packages (and ids) instead of the originals'
    for (id, r) in ids.iter().zip(&reports) {
        let old_pkg = crate::rename::package_name_for(&ws_config, id, "");
        let new_pkg = crate::rename::package_name_for(&ws_config, &r.target, &r.dir);
        if old_pkg != new_pkg {
            crate::rename::replace_package_in_workspace(ws, &old_pkg, &new_pkg, None)?;
        }
    }
    Ok(reports)
}

/// legacy's getNewComponentPath with incrementPathIfConflicted: a directory that is, contains or is inside (by prefix,
/// as legacy compares) another component's gets `_1` (`_2`, …) - on the outer one when it nests in another, since a
/// suffix on the inner path would still nest.
fn path_beside_others(path: &str, root_dirs: &[String]) -> String {
    let parent = root_dirs
        .iter()
        .any(|d| d.starts_with(&format!("{path}/")) || d == path);
    let child = root_dirs
        .iter()
        .filter(|d| !d.is_empty() && *d != ".")
        .find(|d| path.starts_with(d.as_str()));
    if !parent && child.is_none() {
        return path.to_string();
    }
    let base = child.map(String::as_str).unwrap_or(path);
    (1..)
        .map(|n| format!("{base}_{n}"))
        .find(|p| !root_dirs.contains(p))
        .expect("a free path")
}

pub fn fork(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    source: &str,
    target_name: Option<&str>,
    opts: &ForkOptions,
) -> Result<ForkReport> {
    if let Some(env) = &opts.env {
        let (id, _) = ComponentId::parse(env);
        if env.contains(char::is_whitespace)
            || id.name.is_empty()
            || (id.scope.is_empty() && !id.name.contains('/'))
        {
            bail!("\"{env}\" isn't a valid env id: use the env's full id (scope/name)");
        }
    }
    let mut bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let ws_default = ws.default_scope()?.unwrap_or_default();
    let ws_config = ws.config()?.unwrap_or(Value::Null);
    let local = crate::show::find_entry(ws, &bitmap.entries, source).cloned();

    // the source: its id, files (relative path → content), extensions (for the config) and package
    let (source_id, version, files, extensions): (
        ComponentId,
        String,
        Vec<(String, Vec<u8>)>,
        Vec<Value>,
    ) = match &local {
        Some(entry) => {
            let id = entry.id();
            let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
            let ignore = WorkspaceIgnore::new(&ws.root, false)?;
            let root_dirs: Vec<String> = bitmap
                .entries
                .iter()
                .map(|e| e.root_dir().to_string())
                .collect();
            let model = ModelComponent::load(&repo, &id)?;
            let built = crate::show::build_from_workspace(
                &ctx,
                &ignore,
                &root_dirs,
                entry,
                Some(&repo),
                model.as_ref(),
            )?;
            let prefix = format!("{}/", entry.root_dir());
            let nested: Vec<String> = root_dirs
                .iter()
                .filter(|d| d.starts_with(&prefix))
                .cloned()
                .collect();
            let mut files = Vec::new();
            for f in component_files(&ignore, entry.root_dir(), &nested)? {
                files.push((f.relative_path.clone(), std::fs::read(&f.abs)?));
            }
            (
                id,
                entry.version().to_string(),
                files,
                built.value["extensions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default(),
            )
        }
        None => {
            let (mut id, ver) = ComponentId::parse(source);
            // a scope without a dot (a scope directory remote) is known by its remote entry
            if id.scope.is_empty() {
                if let Some((scope, name)) = id
                    .name
                    .split_once('/')
                    .filter(|(s, _)| remote.is_configured_remote(s))
                {
                    id = ComponentId::new(scope, name);
                }
            }
            if id.scope.is_empty() {
                bail!("\"{source}\" isn't a workspace component: fork a remote one by its full id (scope/name)");
            }
            crate::import::fetch_main_heads(&repo, remote, std::slice::from_ref(&id))?;
            let m = ModelComponent::load(&repo, &id)?
                .ok_or_else(|| anyhow!("{id} wasn't found on {}", id.scope))?;
            let hash = match ver.as_deref() {
                Some(v) => m
                    .resolve(v)
                    .ok_or_else(|| anyhow!("{id} has no version {v}"))?,
                None => m
                    .head()
                    .ok_or_else(|| anyhow!("{id} has no versions on main"))?,
            };
            crate::checkout::ensure_version(&repo, remote, &id, &hash)?;
            let v = Version::load(&repo, &hash)?
                .ok_or_else(|| anyhow!("{} didn't return {id}@{hash}", id.scope))?;
            let mut files = Vec::new();
            for f in v.files() {
                files.push((f.relative_path.clone(), repo.load_required(&f.hash)?.body));
            }
            let version = m.tag_of(&hash).unwrap_or(hash);
            (
                id,
                version,
                files,
                v.value["extensions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default(),
            )
        }
    };
    let is_remote = local.is_none();
    if opts.refactor && is_remote {
        bail!("{source_id} isn't in the workspace, so nothing here imports it: --refactor only applies to forking workspace components");
    }

    // the target: the name given (default: the source's), the scope given (default: the workspace's)
    let name = target_name.unwrap_or(&source_id.name).to_string();
    let target_scope = opts.scope.clone().unwrap_or(ws_default.clone());
    let target = ComponentId::new(&target_scope, &name);
    if bitmap
        .entries
        .iter()
        .any(|e| e.id().name == name && (e.id().scope == target_scope || e.id().scope.is_empty()))
    {
        bail!("there's already a workspace component named {name} - give the fork another name: {BIT} fork {source} <new-name>");
    }
    let default_dir = ws_config["teambit.workspace/workspace"]["defaultDirectory"]
        .as_str()
        .unwrap_or("{scope}/{name}")
        .to_string();
    let dir = opts
        .path
        .clone()
        .unwrap_or_else(|| crate::import::component_dir(&default_dir, &target));
    if ws.root.join(&dir).exists() {
        bail!("{dir} already exists: choose a directory with --path");
    }

    // remote forks: the id string, then names (unless --preserve) and file names replaced, like legacy
    let mut replacements: Vec<(String, String)> = Vec::new();
    let (old_leaf, new_leaf) = (
        source_id
            .name
            .rsplit('/')
            .next()
            .unwrap_or(&source_id.name)
            .to_string(),
        name.rsplit('/').next().unwrap_or(&name).to_string(),
    );
    if is_remote {
        replacements.push((source_id.to_string(), target.to_string()));
        if !opts.preserve {
            replacements.extend(crate::rename::identifier_replacements(&old_leaf, &new_leaf));
        }
    }
    let source_main = match &local {
        Some(e) => e.main_file().to_string(),
        None => remote_main_file(&repo, &source_id, &version).unwrap_or_else(|| "index.ts".into()),
    };
    let mut main_file = source_main.clone();
    for (rel, content) in &files {
        let new_rel = if is_remote && !opts.preserve {
            rel.replacen(&old_leaf, &new_leaf, 1)
        } else {
            rel.clone()
        };
        let out = match std::str::from_utf8(content) {
            Ok(text) if !content.contains(&0) && !replacements.is_empty() => {
                crate::rename::replace_all(text, &replacements).into_bytes()
            }
            _ => content.clone(),
        };
        let abs = ws.root.join(&dir).join(&new_rel);
        if let Some(parent) = abs.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&abs, out)?;
        if *rel == source_main {
            main_file = new_rel.clone();
        }
    }

    // config: the original's (all aspects but pkg/renaming, empty ones too), forkedFrom, the env given
    let mut config = Map::new();
    if !opts.skip_config {
        let (specific, rest): (Vec<&Value>, Vec<&Value>) = extensions
            .iter()
            .partition(|e| e["config"]["__specific"] == true);
        // a workspace component also has the aspects it gets on load (workspace-root with rootComponents)
        let workspace_root = json!({ "name": "teambit.workspace/workspace-root", "config": {} });
        let loaded: Vec<&Value> = if !is_remote
            && ws_config["teambit.dependencies/dependency-resolver"]["rootComponents"] == true
        {
            vec![&workspace_root]
        } else {
            vec![]
        };
        for e in specific.into_iter().chain(rest).chain(loaded) {
            let Some(id) = ext_id(e) else { continue };
            if id == "teambit.pkg/pkg"
                || id == "teambit.component/renaming"
                || id == "teambit.component/forking"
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
    }
    if !opts.no_link {
        let mut from = Map::new();
        from.insert("scope".into(), source_id.scope.clone().into());
        from.insert("name".into(), source_id.name.clone().into());
        if !version.is_empty() {
            from.insert("version".into(), version.clone().into());
        }
        config.insert(
            "teambit.component/forking".into(),
            json!({ "forkedFrom": Value::Object(from) }),
        );
    }
    if let Some(env) = &opts.env {
        // the env given replaces the original's
        if let Some(old) = config
            .get("teambit.envs/envs")
            .and_then(|v| v["env"].as_str())
            .map(String::from)
        {
            config.retain(|k, _| k.split('@').next() != Some(old.as_str()));
        }
        let bare = env.split('@').next().unwrap_or(env).to_string();
        config.insert(env.clone(), json!({}));
        config.insert("teambit.envs/envs".into(), json!({ "env": bare }));
    }

    let mut value = Map::new();
    value.insert("name".into(), name.clone().into());
    value.insert("scope".into(), "".into());
    value.insert("version".into(), "".into());
    value.insert("defaultScope".into(), target_scope.clone().into());
    value.insert("mainFile".into(), main_file.into());
    value.insert("rootDir".into(), dir.clone().into());
    value.insert("config".into(), Value::Object(config));
    bitmap.entries.push(BitMapEntry {
        key: name.clone(),
        value: Value::Object(value),
    });
    ws.write_bitmap(&bitmap)?;

    let mut report = ForkReport {
        source: format!(
            "{source_id}{}",
            if version.is_empty() {
                String::new()
            } else {
                format!("@{version}")
            }
        ),
        target: target.clone(),
        dir,
        remote: is_remote,
        files: files.len(),
        policy_added: 0,
        refactored: vec![],
    };

    // remote forks: the original's detected dependencies into the workspace policy (legacy saveDeps)
    if is_remote {
        report.policy_added = save_deps(ws, &extensions)?;
    }
    // --refactor: the workspace's imports of the original's package
    if opts.refactor {
        if let Some(entry) = &local {
            let source_pkg =
                crate::rename::package_name_for(&ws_config, &source_id, entry.root_dir());
            let target_pkg = crate::rename::package_name_for(&ws_config, &target, &report.dir);
            report.refactored = crate::rename::replace_package_in_workspace(
                ws,
                &source_pkg,
                &target_pkg,
                Some(&target),
            )?;
        }
    }
    Ok(report)
}

fn remote_main_file(repo: &Repository, id: &ComponentId, version: &str) -> Option<String> {
    let m = ModelComponent::load(repo, id).ok().flatten()?;
    let v = Version::load(repo, &m.resolve(version)?).ok().flatten()?;
    v.value["mainFile"].as_str().map(String::from)
}

/// The original's auto-detected dependencies as workspace policy entries (^version; snaps as 0.0.0-<hash>;
/// dev dependencies as runtime), written into workspace.jsonc. Returns how many.
fn save_deps(ws: &Workspace, extensions: &[Value]) -> Result<usize> {
    let deps: Vec<Value> = extensions
        .iter()
        .find(|e| ext_id(e).as_deref() == Some(crate::fs_version::DEP_RESOLVER_ASPECT))
        .and_then(|e| e["data"]["dependencies"].as_array().cloned())
        .unwrap_or_default();
    let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    let mut src = std::fs::read_to_string(&path)?;
    let mut n = 0;
    for d in deps.iter().filter(|d| d["source"] == "auto") {
        let name = d["packageName"]
            .as_str()
            .or(d["id"].as_str())
            .unwrap_or_default()
            .to_string();
        if name.is_empty() || name == "@teambit/legacy" {
            continue;
        }
        let version = d["version"].as_str().unwrap_or_default();
        let version = if crate::hash::is_hash(version) {
            format!("0.0.0-{version}")
        } else if crate::semver::Semver::parse(version).is_some() {
            format!("^{version}")
        } else {
            version.to_string()
        };
        let field = if d["lifecycle"] == "peer" {
            "peerDependencies"
        } else {
            "dependencies"
        };
        src = crate::workspace::jsonc::set_string(
            &src,
            &[
                "teambit.dependencies/dependency-resolver",
                "policy",
                field,
                &name,
            ],
            &version,
        )?;
        n += 1;
    }
    if n > 0 {
        crate::workspace::jsonc::parse(&src)?;
        std::fs::write(&path, src)?;
    }
    Ok(n)
}
