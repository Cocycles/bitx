//! `bitx show <id>` (legacy `bit show`, scopes/component/component/show): a component's metadata,
//! dependencies and configuration - the rows legacy's show fragments render.
//!
//! A workspace component is shown as it is on the filesystem: its Version built the way `bitx snap` would
//! build it (files, dev files, aspects, detected dependencies). A component only in the local scope (or a
//! version other than the workspace's) is shown from its stored Version.

use crate::program::BIT;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::fs_version::WorkspaceContext;
use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use std::collections::BTreeMap;

use crate::workspace::files::{component_files, ComponentFile, WorkspaceIgnore};
use crate::workspace::Workspace;

pub struct ShowReport {
    /// `scope/name@version` (a new component: no version)
    pub id: String,
    pub modified: bool,
    pub scope: String,
    pub name: String,
    pub env: Option<String>,
    pub removed: Value,
    pub deprecated: Value,
    pub package_name: String,
    pub renamed_from: Option<String>,
    pub forked_from: Option<String>,
    pub internal: bool,
    pub main_file: String,
    pub files: Vec<String>,
    /// aspect → its dev files (legacy's order: as the Version records them)
    pub dev_files: Vec<(String, Vec<String>)>,
    /// the Version's extensions: { id, config, data }
    pub aspects: Vec<Value>,
    /// the dependency-resolver's serialized dependencies (lifecycle, __type, packageName, version…)
    pub dependencies: Vec<Value>,
}

pub fn show(ws: &Workspace, id_str: &str) -> Result<ShowReport> {
    let bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path).ok();
    let (wanted, wanted_version) = ComponentId::parse(id_str);
    let entry = find_entry(ws, &bitmap.entries, id_str);
    let model = |id: &ComponentId| {
        repo.as_ref()
            .and_then(|r| ModelComponent::load(r, id).ok().flatten())
    };
    match entry {
        // the workspace's own version (or no version asked): as it is on the filesystem
        // (a deleted component's files are gone: shown from the scope, below)
        Some(entry)
            if wanted_version
                .as_deref()
                .is_none_or(|v| v == entry.version())
                && ws.root.join(entry.root_dir()).is_dir() =>
        {
            let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
            let ignore = WorkspaceIgnore::new(&ws.root, false)?;
            let root_dirs: Vec<String> = bitmap
                .entries
                .iter()
                .map(|e| e.root_dir().to_string())
                .collect();
            let id = entry.id();
            let m = model(&id);
            // a .bitmap version the local scope lacks but the remote has: outdated objects (legacy ComponentsPendingImport)
            if !entry.version().is_empty()
                && !entry.scope().is_empty()
                && m.as_ref()
                    .is_some_and(|m| m.resolve(entry.version()).is_none())
            {
                crate::status::ensure_not_pending_import(&id, entry.version())?;
            }
            let b =
                build_from_workspace(&ctx, &ignore, &root_dirs, entry, repo.as_ref(), m.as_ref())?;
            let (built, modified) = (b.value, b.modified);
            // (a version the scope doesn't have on a never-exported component - its scope lost - is new again: none)
            let version = (!entry.version().is_empty()
                && (m.is_some() || !entry.scope().is_empty()))
            .then(|| entry.version().to_string());
            // the head's config decides deprecation/removal (legacy's getHeadComponent): when the workspace
            // is at the head, that's the workspace's own (.bitmap config included)
            let at_head = m
                .as_ref()
                .and_then(|m| m.head())
                .is_some_and(|h| m.as_ref().and_then(|m| m.resolve(entry.version())) == Some(h));
            let head = match (&repo, &m) {
                (Some(r), Some(m)) if !at_head => {
                    m.head().and_then(|h| Version::load(r, &h).ok().flatten())
                }
                _ => None,
            };
            let mut r = report(
                &id,
                version.as_deref(),
                modified,
                &built,
                head.as_ref(),
                m.as_ref(),
            );
            // rootComponents workspaces: every component gets the workspace-root aspect (loaded, not stored)
            if ws.config()?.is_some_and(|c| {
                c["teambit.dependencies/dependency-resolver"]["rootComponents"] == true
            }) && !r
                .aspects
                .iter()
                .any(|a| a["id"] == "teambit.workspace/workspace-root")
            {
                r.aspects.push(
                    json!({ "id": "teambit.workspace/workspace-root", "config": {}, "data": {} }),
                );
            }
            Ok(r)
        }
        _ => {
            // the local scope: the version asked for, or the head (on the current lane, its lane head)
            let id = entry.map(|e| e.id()).unwrap_or_else(|| wanted.clone());
            // a dotless scope (a scope directory's, a self-hosted one) doesn't parse as one: `scope/name` the local
            // scope has
            // and a bare name is the workspace's default scope's (a component deleted from the workspace, say)
            let in_scope = |c: &ComponentId| {
                repo.as_ref()
                    .is_some_and(|r| ModelComponent::load(r, c).ok().flatten().is_some())
            };
            let id = match (id.scope.is_empty(), id.name.split_once('/')) {
                (true, Some((scope, name))) if in_scope(&ComponentId::new(scope, name)) => {
                    ComponentId::new(scope, name)
                }
                (true, _) => match ws.default_scope()?.map(|s| ComponentId::new(&s, &id.name)) {
                    Some(c) if in_scope(&c) => c,
                    _ => id,
                },
                _ => id,
            };
            if id.scope.is_empty() {
                bail!("no component \"{id_str}\" in the workspace or the local scope (one on bit.cloud: {BIT} show <scope/name> --remote)");
            }
            let repo = repo.ok_or_else(|| anyhow!("no local scope here"))?;
            let m = ModelComponent::load(&repo, &id)?.ok_or_else(|| anyhow!("component \"{id}\" isn't in the workspace or the local scope ({BIT} import it, or {BIT} show --remote)"))?;
            let lane_head = bitmap
                .lane_id()
                .and_then(|l| crate::heads::LaneId::parse(&l))
                .and_then(|l| crate::heads::Lane::load(&repo, &l).ok().flatten())
                .and_then(|l| l.head_of(&id).cloned());
            let hash = match wanted_version.as_deref() {
                Some(v) => m
                    .resolve(v)
                    .ok_or_else(|| anyhow!("{id} has no version {v} in the local scope"))?,
                None => lane_head
                    .or_else(|| m.head())
                    .ok_or_else(|| anyhow!("{id} has no versions in the local scope"))?,
            };
            // a Version the local scope lost (or never fetched): from the component's remote (legacy loads it from there)
            if !repo.has(&hash) {
                let _ = crate::checkout::fetch_version(
                    &repo,
                    &crate::remote::Remote::new(),
                    &id,
                    &hash,
                );
            }
            let v = Version::load(&repo, &hash)?
                .ok_or_else(|| anyhow!("Version {hash} of {id} isn't in the local scope"))?;
            let version = m.tag_of(&hash).unwrap_or(hash.clone());
            let mut head = m
                .head()
                .and_then(|h| Version::load(&repo, &h).ok().flatten());
            // the workspace at the head is the head component (legacy getHeadComponent): its unsnapped deprecation
            // (.bitmap config) decides an older version's too
            if let (Some(h), Some(cfg)) = (
                head.as_mut(),
                entry
                    .filter(|e| {
                        m.resolve(e.version())
                            .is_some_and(|x| Some(&x) == m.head().as_ref())
                    })
                    .and_then(|e| e.config())
                    .and_then(|c| c.get("teambit.component/deprecation").cloned()),
            ) {
                if let Some(exts) = h.value["extensions"].as_array_mut() {
                    match exts.iter_mut().find(|e| ext_id(e).as_deref() == Some("teambit.component/deprecation")) {
                        Some(e) => e["config"] = cfg,
                        None => exts.push(json!({ "name": "teambit.component/deprecation", "config": cfg, "data": {} })),
                    }
                }
            }
            let mut r = report(
                &id,
                Some(&version),
                false,
                &v.value,
                head.as_ref(),
                Some(&m),
            );
            // deleted in this workspace (bitx delete), not yet snapped: shown as removed
            if let Some(cfg) = entry
                .and_then(|e| e.config())
                .and_then(|c| c.get("teambit.component/remove").cloned())
            {
                // (the aspect as the workspace has it too)
                match r.aspects.iter_mut().find(|a| a["id"] == "teambit.component/remove") {
                    Some(a) => a["config"] = cfg.clone(),
                    None => r.aspects.push(json!({ "id": "teambit.component/remove", "config": cfg.clone(), "data": {} })),
                }
                r.removed = cfg;
            }
            Ok(r)
        }
    }
}

/// `bitx show --json --legacy`: a workspace component as legacy's ConsumerComponent JSON - its id, files and
/// dependency fields as a snap would record them now, plus what its own dependency policy removed from or added
/// to the detected dependencies (manuallyRemovedDependencies / manuallyAddedDependencies).
pub fn show_legacy(ws: &Workspace, id_str: &str) -> Result<Value> {
    let bitmap = ws.bitmap()?;
    let entry = find_entry(ws, &bitmap.entries, id_str)
        .ok_or_else(|| anyhow!("component \"{id_str}\" was not found in the workspace"))?;
    let repo = Repository::open(&ws.scope_path).ok();
    let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let id = entry.id();
    let model = repo
        .as_ref()
        .and_then(|r| ModelComponent::load(r, &id).ok().flatten());
    let b = build_from_workspace(
        &ctx,
        &ignore,
        &root_dirs,
        entry,
        repo.as_ref(),
        model.as_ref(),
    )?;
    let (v, issues) = (&b.value, &b.issues);
    let mut out = serde_json::Map::new();
    out.insert("name".into(), id.name.clone().into());
    out.insert(
        "scope".into(),
        if entry.scope().is_empty() {
            Value::Null
        } else {
            entry.scope().into()
        },
    );
    out.insert(
        "version".into(),
        if entry.version().is_empty() {
            Value::Null
        } else {
            entry.version().into()
        },
    );
    out.insert("defaultScope".into(), id.scope.clone().into());
    out.insert("mainFile".into(), v["mainFile"].clone());
    out.insert(
        "files".into(),
        json!(b
            .files
            .iter()
            .map(|f| f.relative_path.clone())
            .collect::<Vec<_>>()),
    );
    for key in [
        "dependencies",
        "devDependencies",
        "packageDependencies",
        "devPackageDependencies",
        "peerPackageDependencies",
        "overrides",
        "extensions",
    ] {
        out.insert(key.into(), v[key].clone());
    }
    out.insert(
        "manuallyRemovedDependencies".into(),
        json!(issues.manually_removed),
    );
    out.insert(
        "manuallyAddedDependencies".into(),
        json!(issues.manually_added),
    );
    Ok(Value::Object(out))
}

/// A workspace component as it is on the filesystem: the Version `bitx snap` would write (not stored).
pub struct Built {
    pub value: Value,
    pub files: Vec<ComponentFile>,
    /// relativePath → the file's object hash
    pub hashes: BTreeMap<String, String>,
    /// the Version at the .bitmap version (None: new)
    pub stored: Option<Version>,
    pub modified: bool,
    /// imported packages nothing provides
    pub missing_packages: std::collections::BTreeSet<String>,
    /// what building it found (dependencies in recorded order, the merged config, manual dependency changes…)
    pub issues: crate::fs_version::FsIssues,
}

pub fn build_from_workspace(
    ctx: &WorkspaceContext,
    ignore: &WorkspaceIgnore,
    root_dirs: &[String],
    entry: &crate::workspace::BitMapEntry,
    repo: Option<&Repository>,
    model: Option<&ModelComponent>,
) -> Result<Built> {
    let id = entry.id();
    let stored = match (repo, model) {
        (Some(r), Some(m)) => m
            .resolve(entry.version())
            .and_then(|h| Version::load(r, &h).ok().flatten()),
        _ => None,
    };
    let base = match (&stored, repo) {
        (Some(v), Some(r)) => {
            let mut base = Version {
                hash: v.hash.clone(),
                value: v.value.clone(),
            };
            crate::snap::fill_env_aspects(&mut base, r, ctx, &id, entry.main_file());
            base
        }
        (None, Some(r)) => crate::snap::new_component_base(r, ctx, entry, ignore, root_dirs)?,
        (_, None) => Version {
            hash: String::new(),
            value: json!({ "extensions": [], "files": [] }),
        },
    };
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = root_dirs
        .iter()
        .filter(|d| d.starts_with(&prefix) && d.len() > prefix.len())
        .cloned()
        .collect();
    let mut files = component_files(ignore, entry.root_dir(), &nested)?;
    // legacy's order: breadth-first (root files, then each depth), each level sorted
    files.sort_by_key(|f| {
        let p = &f.relative_path;
        (
            p.matches('/').count(),
            p.rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_default(),
            p.rsplit('/').next().unwrap_or(p).to_string(),
        )
    });
    let mut hashes = BTreeMap::new();
    let mut entries = Vec::new();
    for f in &files {
        let hash =
            crate::object::RawObject::source(crate::workspace::files::contents_for_versioning(
                entry.root_dir(),
                &f.relative_path,
                crate::workspace::files::normalize_eol(std::fs::read(&f.abs)?),
            ))
            .hash;
        let name = f
            .relative_path
            .rsplit('/')
            .next()
            .unwrap_or(&f.relative_path)
            .to_string();
        entries.push(
            json!({ "file": hash, "relativePath": f.relative_path, "name": name, "test": false }),
        );
        hashes.insert(f.relative_path.clone(), hash);
    }
    let built = crate::version_builder::build(ctx, entry, &files, &hashes, &base, entries)?;
    let (value, missing_packages, issues) = (
        built.value,
        built.issues.missing_packages.clone(),
        built.issues,
    );
    let modified = match &stored {
        None => false,
        Some(v) => {
            let stored_files: BTreeMap<String, String> = v
                .files()
                .into_iter()
                .map(|f| (f.relative_path, f.hash))
                .collect();
            let (fs_c, _) = crate::fs_version::from_filesystem(ctx, entry, &files, &hashes, v)?;
            stored_files != hashes
                || !crate::fs_version::Comparable::from_version(v)
                    .diff(&fs_c)
                    .is_empty()
        }
    };
    Ok(Built {
        value,
        files,
        hashes,
        stored,
        modified,
        missing_packages,
        issues,
    })
}

pub(crate) fn report(
    id: &ComponentId,
    version: Option<&str>,
    modified: bool,
    v: &Value,
    head: Option<&Version>,
    model: Option<&ModelComponent>,
) -> ShowReport {
    let exts: Vec<&Value> = v["extensions"].as_array().into_iter().flatten().collect();
    let ext = |name: &str| {
        exts.iter()
            .find(|e| ext_id(e).as_deref() == Some(name))
            .copied()
    };
    let head_cfg = |name: &str| -> Value {
        head.and_then(|h| {
            h.value["extensions"]
                .as_array()
                .and_then(|a| a.iter().find(|e| ext_id(e).as_deref() == Some(name)))
                .map(|e| e["config"].clone())
        })
        .or_else(|| ext(name).map(|e| e["config"].clone()))
        .unwrap_or(Value::Null)
    };
    let full_id = |e: &Value| -> String {
        let base = ext_id(e).unwrap_or_default();
        match e["extensionId"]["version"]
            .as_str()
            .filter(|v| !v.is_empty())
        {
            Some(ver) => format!("{base}@{ver}"),
            None => base,
        }
    };
    let id_of = |o: &Value| -> Option<String> {
        let scope = o["scope"].as_str().unwrap_or_default();
        let name = o["name"].as_str()?;
        let base = if scope.is_empty() {
            name.to_string()
        } else {
            format!("{scope}/{name}")
        };
        Some(match o["version"].as_str().filter(|v| !v.is_empty()) {
            Some(ver) => format!("{base}@{ver}"),
            None => base,
        })
    };
    let tag = version.filter(|v| crate::semver::Semver::parse(v).is_some());
    let in_range = |range: &Value| -> bool {
        match (
            range.as_str().and_then(super::install::range::Range::parse),
            tag.and_then(crate::semver::Semver::parse),
        ) {
            (Some(r), Some(t)) => r.satisfies(&t),
            _ => false,
        }
    };

    // env: the envs aspect's id, with the version its extension entry has - the configured env first (as
    // fs_version reads it): a workspace component's data is still its version's when .bitmap set another env
    let configured_env = ext("teambit.envs/envs")
        .and_then(|e| e["config"]["env"].as_str())
        .map(String::from);
    let env = configured_env
        .or_else(|| {
            Version {
                hash: String::new(),
                value: v.clone(),
            }
            .env()
        })
        .map(|e| {
            exts.iter()
                .find(|x| ext_id(x).as_deref() == Some(e.as_str()))
                .map(|x| full_id(x))
                .unwrap_or(e)
        });

    let dep = head_cfg("teambit.component/deprecation");
    let deprecated = json!({
        "isDeprecate": dep["deprecate"].as_bool().unwrap_or(false) || model.is_some_and(|m| m.deprecated()) || in_range(&dep["range"]),
        "newId": dep["newId"].as_object().and_then(|_| id_of(&dep["newId"])),
        "range": dep["range"],
    });
    let rm = head_cfg("teambit.component/remove");
    let removed = json!({
        "removed": rm["removed"].as_bool().unwrap_or(false) || in_range(&rm["range"]) || version.is_some_and(|ver| rm["snaps"].as_array().is_some_and(|s| s.iter().any(|x| x.as_str() == Some(ver)))),
        "range": rm["range"],
        "snaps": rm["snaps"],
    });
    let internal = head_cfg("teambit.component/internalize")["internal"]
        .as_bool()
        .unwrap_or(false);
    let renamed_from =
        ext("teambit.component/renaming").and_then(|e| id_of(&e["config"]["renamedFrom"]));
    let forked_from =
        ext("teambit.component/forking").and_then(|e| id_of(&e["config"]["forkedFrom"]));

    let dev_files: Vec<(String, Vec<String>)> = ext("teambit.component/dev-files")
        .and_then(|e| e["data"]["devFiles"].as_object())
        .into_iter()
        .flatten()
        .map(|(aspect, files)| {
            (
                aspect.clone(),
                files
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f.as_str().map(String::from))
                    .collect(),
            )
        })
        .collect();
    let aspects: Vec<Value> = exts
        .iter()
        .map(|e| json!({ "id": full_id(e), "config": e["config"], "data": e["data"] }))
        .collect();
    let dependencies: Vec<Value> = ext(crate::fs_version::DEP_RESOLVER_ASPECT)
        .and_then(|e| e["data"]["dependencies"].as_array())
        .cloned()
        .unwrap_or_default();
    // the recorded package name (a pkg `packageJson.name` template, resolved), else the default
    let package_name = ext(crate::fs_version::DEP_RESOLVER_ASPECT)
        .and_then(|e| e["data"]["packageName"].as_str())
        .map(String::from)
        .unwrap_or_else(|| crate::deps::detect::component_package_name(id));

    ShowReport {
        id: match version {
            Some(ver) => format!("{id}@{ver}"),
            None => id.to_string(),
        },
        modified,
        scope: id.scope.clone(),
        name: id.name.clone(),
        env,
        removed,
        deprecated,
        package_name,
        renamed_from,
        forked_from,
        internal,
        main_file: v["mainFile"].as_str().unwrap_or_default().to_string(),
        files: v["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["relativePath"].as_str().map(String::from))
            .collect(),
        dev_files,
        aspects,
        dependencies,
    }
}

impl ShowReport {
    /// Legacy's `bit show --json`: the fragments' { title, json } entries, in its order.
    pub fn to_json(&self) -> Value {
        let mut rows = vec![json!({ "title": "id", "json": self.id })];
        if let Some(env) = &self.env {
            rows.push(json!({ "title": "env", "json": env }));
        }
        let mut dev = serde_json::Map::new();
        dev.insert("config".into(), json!([]));
        for (aspect, files) in &self.dev_files {
            dev.insert(aspect.clone(), json!(files));
        }
        rows.extend([
            json!({ "title": "removed", "json": strip_nulls(&self.removed) }),
            json!({ "title": "deprecated", "json": strip_nulls(&self.deprecated) }),
            json!({ "title": "package name", "json": self.package_name }),
            json!({ "title": "renaming", "json": self.renamed_from.as_ref().map(|r| json!({ "renamedFrom": r })) }),
            json!({ "title": "forking", "json": self.forked_from.as_ref().map(|f| json!({ "forkedFrom": f })) }),
            json!({ "title": "internal", "json": { "isInternal": self.internal } }),
            json!({ "title": "files", "json": self.files }),
            json!({ "title": "dev files", "json": dev }),
            json!({ "title": "configuration", "json": self.aspects }),
            // legacy's DependenciesFragment: getDependencies, without the hidden ones (filterHidden)
            json!({ "title": "dependencies", "json": self.dependencies.iter().filter(|d| d["hidden"] != true).collect::<Vec<_>>() }),
            json!({ "title": "workspace root" }),
        ]);
        Value::Array(rows)
    }

    /// The table's rows (title, content), legacy's order; empty rows left out.
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let mut rows: Vec<(&'static str, String)> = Vec::new();
        rows.push((
            "id",
            format!(
                "{}{}",
                self.id,
                if self.modified { " [modified]" } else { "" }
            ),
        ));
        rows.push(("scope", self.scope.clone()));
        rows.push(("name", self.name.clone()));
        if let Some(env) = &self.env {
            rows.push(("env", env.clone()));
        }
        let range = |v: &Value| {
            v.as_str()
                .map(|r| format!(" (range: {r})"))
                .unwrap_or_default()
        };
        let removed = self.removed["removed"].as_bool().unwrap_or(false);
        let snaps = self.removed["snaps"]
            .as_array()
            .filter(|s| !s.is_empty())
            .map(|s| {
                format!(
                    " (snaps: {})",
                    s.iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
            .unwrap_or_default();
        if removed || !range(&self.removed["range"]).is_empty() || !snaps.is_empty() {
            rows.push((
                "removed",
                format!("{removed}{}{snaps}", range(&self.removed["range"])),
            ));
        }
        let new_id = self.deprecated["newId"]
            .as_str()
            .map(|n| format!(" (new-id: {n})"))
            .unwrap_or_default();
        rows.push((
            "deprecated",
            format!(
                "{}{new_id}{}",
                self.deprecated["isDeprecate"].as_bool().unwrap_or(false),
                range(&self.deprecated["range"])
            ),
        ));
        rows.push(("package name", self.package_name.clone()));
        if let Some(r) = &self.renamed_from {
            rows.push(("renaming", format!("origin: {r}")));
        }
        if let Some(f) = &self.forked_from {
            rows.push(("forking", format!("origin: {f}")));
        }
        rows.push(("internal", self.internal.to_string()));
        rows.push(("main file", self.main_file.clone()));
        rows.push(("files", self.files.join("\n")));
        let dev: Vec<String> = self
            .dev_files
            .iter()
            .flat_map(|(aspect, files)| files.iter().map(move |f| format!("{f} ({aspect})")))
            .collect();
        rows.push(("dev files", dev.join("\n")));
        let mut aspect_ids: Vec<String> = self
            .aspects
            .iter()
            .filter_map(|a| a["id"].as_str().map(String::from))
            .collect();
        aspect_ids.sort();
        rows.push(("aspects", aspect_ids.join("\n")));
        for (title, lifecycle) in [
            ("dependencies", "runtime"),
            ("dev dependencies", "dev"),
            ("peer dependencies", "peer"),
        ] {
            rows.push((title, self.deps_by_lifecycle(lifecycle)));
        }
        rows.retain(|(_, c)| !c.is_empty());
        rows
    }

    /// serializeByLifecycle: sorted by id, `name@version` padded with dashes to the longest, then the type.
    fn deps_by_lifecycle(&self, lifecycle: &str) -> String {
        let mut deps: Vec<&Value> = self
            .dependencies
            .iter()
            .filter(|d| d["lifecycle"].as_str() == Some(lifecycle) && d["hidden"] != true)
            .collect();
        deps.sort_by(|a, b| {
            a["id"]
                .as_str()
                .unwrap_or_default()
                .cmp(b["id"].as_str().unwrap_or_default())
        });
        let name = |d: &Value| -> String {
            let ver = d["version"].as_str().unwrap_or_default();
            match d["packageName"].as_str() {
                Some(p) => format!("{p}@{ver}"),
                None => {
                    let id = d["id"].as_str().unwrap_or_default();
                    format!("{id}@{ver}")
                }
            }
        };
        let longest = deps
            .iter()
            .map(|d| name(d).chars().count())
            .max()
            .unwrap_or(50);
        deps.iter()
            .map(|d| {
                let n = name(d);
                let pad = "-".repeat(longest + 1 - n.chars().count());
                let ty = d["__type"].as_str().unwrap_or("package");
                format!(
                    "{n}{pad} ({ty}){}",
                    if d["optional"].as_bool() == Some(true) {
                        "(optional)"
                    } else {
                        ""
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn strip_nulls(v: &Value) -> Value {
    match v.as_object() {
        Some(o) => Value::Object(
            o.iter()
                .filter(|(_, x)| !x.is_null())
                .map(|(k, x)| (k.clone(), x.clone()))
                .collect(),
        ),
        None => v.clone(),
    }
}

/// The workspace component `s` names, the ways legacy's resolveComponentId accepts: its id (with or without
/// a version), its name (namespaced names included: `ui/button`), or its directory (relative to the
/// workspace root or the current directory).
pub fn find_entry<'a>(
    ws: &Workspace,
    entries: &'a [crate::workspace::BitMapEntry],
    s: &str,
) -> Option<&'a crate::workspace::BitMapEntry> {
    let (wanted, _) = ComponentId::parse(s);
    let bare = s.split('@').next().unwrap_or(s).trim_end_matches('/');
    let by_id = entries.iter().find(|e| {
        let id = e.id();
        id == wanted || id.to_string() == bare || id.name == bare
    });
    by_id.or_else(|| {
        let cwd = std::env::current_dir().ok()?;
        let abs = cwd.join(bare);
        let rel = abs
            .strip_prefix(&ws.root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"));
        entries
            .iter()
            .find(|e| e.root_dir() == bare || rel.as_deref() == Some(e.root_dir()))
    })
}

/// `bitx show --remote`: the component's head (or the version asked for) on its remote scope, fetched
/// into the local scope's object store only (the workspace isn't touched).
pub fn show_remote(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    id_str: &str,
) -> Result<ShowReport> {
    // a remote id always names its scope, dotted or not (legacy's default remote names have no dot)
    let (id, version) = ComponentId::parse_scoped(id_str);
    if id.scope.is_empty() {
        bail!("--remote needs the full id (scope/name)");
    }
    let repo = Repository::open(&ws.scope_path)?;
    crate::import::fetch_main_heads(&repo, remote, std::slice::from_ref(&id))?;
    let m = ModelComponent::load(&repo, &id)?
        .ok_or_else(|| anyhow!("{id} wasn't found on {}", id.scope))?;
    let hash = match version.as_deref() {
        Some(v) => m
            .resolve(v)
            .ok_or_else(|| anyhow!("{id} has no version {v} on {}", id.scope))?,
        None => m
            .head()
            .ok_or_else(|| anyhow!("{id} has no versions on main"))?,
    };
    if Version::load(&repo, &hash)?.is_none() {
        crate::checkout::fetch_version(&repo, remote, &id, &hash)?;
    }
    let v = Version::load(&repo, &hash)?
        .ok_or_else(|| anyhow!("{} didn't return {id}@{hash}", id.scope))?;
    let shown = m.tag_of(&hash).unwrap_or(hash);
    Ok(report(
        &id,
        Some(&shown),
        false,
        &v.value,
        Some(&v),
        Some(&m),
    ))
}

/// One component's rebuild check: the Version `bitx snap` would build now against the one stored at its
/// .bitmap version - differing top-level fields (log excluded), with both values.
pub struct RebuildDiff {
    pub id: ComponentId,
    pub modified: bool,
    pub fields: Vec<(String, Value, Value)>,
}

/// `bitx debug-rebuild`: for every (matching) snapped workspace component, rebuild its Version from the
/// filesystem and compare it with the stored one. An unmodified component built by legacy should come
/// back identical: what differs is where bitx's snap would write something else.
/// What differs between Bit versions without changing a Version's meaning: the order of dependencies,
/// files and extensions (and of dependency lists inside extension data), and dependencies' `packageName`
/// (newer Bit records it, older didn't).
fn normalize_for_rebuild(v: &mut Value) {
    let sort =
        |arr: &mut Vec<Value>| arr.sort_by_key(|x| serde_json::to_string(x).unwrap_or_default());
    let Some(o) = v.as_object_mut() else { return };
    for k in [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "extensionDependencies",
        "flattenedDependencies",
        "flattenedDevDependencies",
    ] {
        if let Some(Value::Array(arr)) = o.get_mut(k) {
            for d in arr.iter_mut() {
                if let Some(d) = d.as_object_mut() {
                    d.remove("packageName");
                }
            }
            sort(arr);
        }
    }
    if let Some(Value::Array(files)) = o.get_mut("files") {
        files.sort_by(|a, b| a["relativePath"].as_str().cmp(&b["relativePath"].as_str()));
    }
    if let Some(Value::Array(exts)) = o.get_mut("extensions") {
        for e in exts.iter_mut() {
            if let Some(data) = e.get_mut("data").and_then(|d| d.as_object_mut()) {
                for k in ["dependencies", "policy"] {
                    if let Some(Value::Array(arr)) = data.get_mut(k) {
                        sort(arr);
                    }
                }
            }
        }
        exts.sort_by_key(|e| {
            serde_json::to_string(&e["extensionId"])
                .ok()
                .filter(|s| s != "null")
                .unwrap_or_else(|| e["name"].as_str().unwrap_or_default().to_string())
        });
    }
}

pub fn rebuild_check(ws: &Workspace, pattern: Option<&str>) -> Result<Vec<RebuildDiff>> {
    use rayon::prelude::*;
    let bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let entries: Vec<&crate::workspace::BitMapEntry> = bitmap
        .entries
        .iter()
        .filter(|e| !e.is_new() && !e.version().is_empty())
        .filter(|e| {
            pattern.is_none_or(|p| {
                crate::models::matches_pattern(&e.id(), p) || e.id().to_string() == p
            })
        })
        .filter(|e| ws.root.join(e.root_dir()).is_dir())
        .collect();
    let out: Vec<RebuildDiff> = entries
        .par_iter()
        .filter_map(|entry| {
            let id = entry.id();
            let model = ModelComponent::load(&repo, &id).ok().flatten()?;
            let b =
                build_from_workspace(&ctx, &ignore, &root_dirs, entry, Some(&repo), Some(&model))
                    .ok()?;
            let stored = b.stored.as_ref()?;
            let (mut a, mut s) = (b.value.clone(), stored.value.clone());
            for v in [&mut a, &mut s] {
                if let Some(o) = v.as_object_mut() {
                    o.remove("log");
                }
                normalize_for_rebuild(v);
            }
            let keys: std::collections::BTreeSet<String> = a
                .as_object()
                .into_iter()
                .flatten()
                .chain(s.as_object().into_iter().flatten())
                .map(|(k, _)| k.clone())
                .collect();
            let fields: Vec<(String, Value, Value)> = keys
                .into_iter()
                .filter(|k| a[k.as_str()] != s[k.as_str()])
                .map(|k| (k.clone(), s[k.as_str()].clone(), a[k.as_str()].clone()))
                .collect();
            Some(RebuildDiff {
                id,
                modified: b.modified,
                fields,
            })
        })
        .collect();
    Ok(out)
}
