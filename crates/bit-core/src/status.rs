//! Workspace status (compat mode), mirroring scopes/component/status/status.main.runtime.ts.

use std::collections::{HashMap, HashSet};
use crate::program::BIT;

use anyhow::Result;
use rayon::prelude::*;

use crate::fs_version::{from_filesystem, Comparable, FsIssues, WorkspaceContext};
use crate::heads::{diverge, Heads, Lane, LaneId, RemoteRefs, VersionGraph};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::files::{component_files, WorkspaceIgnore};
use crate::workspace::stat_cache::StatCache;
use crate::workspace::{BitMapEntry, Workspace};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    Added(String),
    Removed(String),
    Modified(String),
}

/// Per workspace component (one per .bitmap entry).
#[derive(Debug, Clone, Default)]
pub struct ComponentStatus {
    pub id: ComponentId,
    /// version in .bitmap ("" for new)
    pub version: String,
    pub is_new: bool,
    pub file_changes: Vec<FileChange>,
    /// non-file differences from the stored version (dependencies, config, env, main file)
    pub modified_reasons: Vec<String>,
    pub issues: FsIssues,
    /// non-empty pending aspect config in .bitmap
    pub pending_config: bool,
    /// the model has a newer head than the workspace version
    pub outdated_to: Option<String>,
    /// .bitmap points at a version whose objects aren't in the local scope
    pub import_pending: bool,
    pub missing_dir: bool,
    /// the other members of a dependency cycle it's in (legacy's CircularDependencies issue)
    pub circular_with: Vec<String>,
    /// dependencies deleted in this workspace or soft-removed in their scope (legacy's RemovedDependencies issue)
    pub removed_deps: Vec<String>,
    /// workspace components it depends on at a version its config sets, not the workspace's: `package@version`
    /// (legacy's PinnedDependencies warning data)
    pub pinned_deps: Vec<String>,
    /// its env, soft-removed in its scope (legacy's RemovedEnv issue)
    pub removed_env: Option<String>,
    /// deleted (`bitx delete`: removed in .bitmap, its files gone) and not yet recorded: the next snap/tag records
    /// the deletion (legacy: a soft-removed component is snapped with `teambit.component/remove`)
    pub pending_delete: bool,
    pub soft_tagged: bool,
    pub local_only: bool,
    /// head version (tag or hash) when outdated, and the latest tag
    pub outdated_latest_tag: Option<String>,
    /// diverged: (local-only snaps, remote-only snaps)
    pub merge_pending: Option<(usize, usize)>,
    /// on main, the head is a snap (tag pending)
    pub snapped_head: Option<String>,
    pub unavailable_on_main: bool,
    pub locally_removed: bool,
    pub remotely_removed: bool,
    /// deleted on the remote (its version records the deletion) and recovered here (`bitx recover`): its next version
    /// releases it again
    pub recovered: bool,
    pub during_merge: bool,
    /// bitmap mainFile isn't among the component's files
    pub main_file_missing: bool,
    /// all files ignored
    pub ignored_dir: bool,
    /// its directory is there but holds no file at all (legacy ComponentNotFoundInPath, like a deleted directory)
    pub no_files: bool,
    /// workspace-detected component deps (runtime, dev, peer, extensions), without versions
    pub fs_component_deps: Vec<ComponentId>,
    /// a component pending import (`import_pending`, its `fs_component_deps` empty): the component deps its files
    /// import, for impact views only (`impact`, `ci` reports, the IDE's impact) - not status, tag, build or `test`
    pub pending_import_deps: Vec<ComponentId>,
    pub auto_tag_pending: bool,
    /// env not resolvable (not a workspace component, not core, not installed)
    pub env_not_loaded: Option<String>,
    /// the workspace policy (workspace.jsonc) also lists the component's own package: legacy's
    /// DuplicateComponentAndPackage, a tag/snap blocker
    pub duplicate_package: Option<String>,
    /// non-blocking issues (each one's detail: [`ComponentStatus::warning_list`])
    pub warnings: Vec<&'static str>,
    /// the deprecated components it depends on (`id@version`): DeprecatedDependencies' data
    pub deprecated_deps: Vec<String>,
    /// a crate without the import's mark whose Cargo.toml is exactly its recorded one as an import rewrites it (its own
    /// `[workspace]` out, its path dependencies pointed at the crates' folders here): the import's rewrite with its mark
    /// lost - legacy Bit writes .bitmap entries back without it - or a repository's own crate changed so (moved and its
    /// paths edited, a cargo-fuzz crate folded into the root's workspace) - never guessed which. A tag/snap blocker
    /// (`ImportedCrateRewriteUnmarked`): recorded so, an imported crate would be exported rewritten
    pub unmarked_rewrite: bool,
    /// issue types the config ignores: workspace.jsonc's and the component's `teambit.component/issues`
    /// `ignoreIssues` (legacy's removeIgnoredIssuesFromComponents)
    pub ignored_issues: Vec<String>,
    /// imports of other workspace components its manifest doesn't declare (crates, Python projects, Java modules):
    /// `file -> imported name (component)`
    pub undeclared_imports: Vec<String>,
    /// the workspace components its manifest depends on (crates, Python projects, Java modules), and whether only
    /// optionally (dev, test, an extra)
    pub manifest_deps: Vec<(ComponentId, bool)>,
    /// when the workspace version was created (epoch ms) and by whom
    pub version_date: Option<i64>,
    pub version_author: Option<String>,
    /// the env recorded in the workspace version (the current one is in `issues.env`)
    pub stored_env: Option<String>,
    pub deprecated: bool,
}

impl ComponentStatus {
    pub fn files_modified(&self) -> bool {
        !self.file_changes.is_empty()
    }
    pub fn is_modified(&self) -> bool {
        self.files_modified() || !self.modified_reasons.is_empty()
    }
    /// Modified by the user's own edits: files, main file, extension config, or a different env/aspect.
    pub fn has_own_changes(&self) -> bool {
        if self.files_modified() {
            return true;
        }
        let mut ext_added = std::collections::BTreeSet::new();
        let mut ext_removed = std::collections::BTreeSet::new();
        for r in &self.modified_reasons {
            if r.starts_with("main file") || r.starts_with("config:") {
                return true;
            }
            if let Some(x) = r.strip_prefix("extensionDependencies: + ") {
                ext_added.insert(ComponentId::parse(x).0);
            } else if let Some(x) = r.strip_prefix("extensionDependencies: - ") {
                ext_removed.insert(ComponentId::parse(x).0);
            }
        }
        // the same aspect at another version is a dependency update; a different aspect is a change
        ext_added != ext_removed
    }
    /// Modified only because resolved dependencies/policies differ from the stored version.
    pub fn is_dependency_update_only(&self) -> bool {
        self.is_modified() && !self.has_own_changes()
    }
    pub fn is_invalid(&self) -> bool {
        self.missing_dir || self.main_file_missing || self.ignored_dir || self.import_pending
    }
    /// The class name of legacy's error for an invalid component (`invalidComponents[].error.name`).
    pub fn invalid_error_name(&self) -> &'static str {
        if self.missing_dir || self.no_files {
            "ComponentNotFoundInPath"
        } else if self.import_pending {
            "ComponentsPendingImport"
        } else if self.ignored_dir {
            "IgnoredDirectory"
        } else {
            "MainFileRemoved"
        }
    }
    /// Blocking issues, as (type, details).
    pub fn issue_list(&self) -> Vec<(&'static str, Vec<String>)> {
        let mut out = Vec::new();
        let missing_on_fs = self.issues.missing_on_fs();
        // (manifest mode: an unpublished package's missing packages are a warning - see missing_packages_soft)
        if !missing_on_fs.is_empty() && !self.issues.missing_packages_soft {
            out.push(("MissingPackagesDependenciesOnFs", missing_on_fs.into_iter().collect()));
        }
        if !self.issues.relative_to_components.is_empty() {
            // `file -> "import" (component)`, as legacy prints them
            let detailed: Vec<String> =
                self.issues.relative_imports.iter().flat_map(|(f, list)| list.iter().map(move |(spec, c)| format!("{f} -> \"{spec}\" ({c})"))).collect();
            out.push(("RelativeComponentsAuthored", if detailed.is_empty() { self.issues.relative_to_components.iter().cloned().collect() } else { detailed }));
        }
        if self.issues.self_reference {
            out.push(("SelfReference", vec![]));
        }
        if self.issues.merge_config_conflict {
            out.push(("MergeConfigHasConflict", vec![]));
        }
        if !self.issues.parse_errors.is_empty() {
            out.push(("ParseErrors", self.issues.parse_errors.iter().map(|(f, e)| format!("{f} -> {e}")).collect()));
        }
        if let Some(env) = &self.issues.env_without_version {
            out.push(("ExternalEnvWithoutVersion", vec![env.clone()]));
        }
        if let Some(env) = &self.env_not_loaded {
            out.push(("NonLoadedEnv", vec![env.clone()]));
        }
        if !self.issues.import_non_main.is_empty() {
            out.push(("ImportNonMainFiles", self.issues.import_non_main.iter().map(|(f, v)| format!("{f} -> {}", v.join(", "))).collect()));
        }
        if let Some(pkg) = &self.duplicate_package {
            out.push(("DuplicateComponentAndPackage", vec![pkg.clone()]));
        }
        if !self.issues.missing_files.is_empty() {
            out.push(("MissingDependenciesOnFs", self.issues.missing_files.iter().map(|(f, v)| format!("{f} -> {}", v.join(", "))).collect()));
        }
        if let Some(main) = &self.issues.main_file_removed {
            out.push(("MainFileRemoved", vec![main.clone()]));
        }
        if !self.issues.missing_manual.is_empty() {
            out.push(("MissingManuallyConfiguredPackages", self.issues.missing_manual.iter().cloned().collect()));
        }
        if !self.circular_with.is_empty() {
            out.push(("CircularDependencies", self.circular_with.clone()));
        }
        if !self.removed_deps.is_empty() {
            out.push(("RemovedDependencies", self.removed_deps.clone()));
        }
        if !self.undeclared_imports.is_empty() {
            out.push(("UndeclaredDependencies", self.undeclared_imports.clone()));
        }
        if let Some(env) = &self.removed_env {
            out.push(("RemovedEnv", vec![env.clone()]));
        }
        if self.unmarked_rewrite {
            out.push(("ImportedCrateRewriteUnmarked", vec!["Cargo.toml".into()]));
        }
        if !self.issues.untracked.is_empty() {
            out.push(("UntrackedDependencies", self.issues.untracked.iter().map(|(f, v)| format!("{f} -> {}", v.join(", "))).collect()));
        }
        // the issues the workspace or the component's config ignores (teambit.component/issues `ignoreIssues`)
        out.retain(|(t, _)| !self.ignored_issues.iter().any(|i| i == t));
        out
    }

    /// The non-blocking issues (`warnings`), each with its detail as status lists it under the component (legacy's
    /// dataToString): the files and imports, packages or components it's about - empty for the ones that are about
    /// the component as a whole (not linked, not compiled).
    pub fn warning_list(&self) -> Vec<(&'static str, Vec<String>)> {
        self.warnings
            .iter()
            .map(|&t| {
                let detail = match t {
                    "ImportFromDirectory" => self.issues.import_from_directory.iter().map(|(f, v)| format!("{f} -> {}", v.join(", "))).collect(),
                    "PinnedDependencies" => self.pinned_deps.clone(),
                    "DeprecatedDependencies" => self.deprecated_deps.clone(),
                    "MissingPackagesDependenciesOnFs" => self.issues.missing_on_fs().into_iter().collect(),
                    "NewerCoreEnv" => self.stored_env.iter().cloned().collect(),
                    _ => Vec::new(),
                };
                (t, detail)
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct Staged {
    pub id: ComponentId,
    /// tags or hashes, oldest first
    pub versions: Vec<String>,
}

pub struct StatusReport {
    pub components: Vec<ComponentStatus>,
    /// unmerged.json entries
    pub during_merge: Vec<ComponentId>,
    /// a lane merge can be undone (`<scope>/last-merged`, kept until export)
    pub lane_merge: bool,
    /// dependency cycles among workspace components
    pub circular: Vec<Vec<ComponentId>>,
    /// dependency cycles Python allows (every member a Python project: pip and uv install them), shown, not blocking;
    /// their members are tagged together
    pub allowed_cycles: Vec<Vec<ComponentId>>,
    /// local versions not exported yet (workspace-tracked or on the lane)
    pub staged: Vec<Staged>,
    /// hidden lane updateDependents pending export
    pub pending_update_dependents: Vec<ComponentId>,
    pub lane: Option<LaneId>,
    /// `--updates`: main's snaps the lane doesn't have (None: not asked, it fetches main)
    pub updates_from_main: Option<Vec<crate::models::PendingUpdate>>,
    /// the API changes of the components with changes of their own, by id (None: not asked)
    pub api: Option<std::collections::BTreeMap<ComponentId, Vec<crate::api::ApiChange>>>,
    /// why the API changes couldn't be worked out, when asked for and they couldn't (`api` stays None)
    pub api_error: Option<String>,
}

impl StatusReport {
    /// The API changes of each component with changes of its own (new ones have no API to compare): what
    /// `bitx status` shows on each changed row. Syntax only, from the cache for the version side: cheap.
    pub fn with_api(mut self, ws: &Workspace) -> Self {
        let ids: Vec<ComponentId> = self.components.iter().filter(|c| c.has_own_changes() && !c.is_new).map(|c| c.id.clone()).collect();
        if ids.is_empty() {
            self.api = Some(Default::default());
            return self;
        }
        match crate::api::workspace_changes(ws, &ids) {
            Ok(v) => self.api = Some(v.into_iter().filter_map(|(id, c)| c.map(|c| (id, c))).collect()),
            // said, not swallowed: no verdict on a row isn't "no API change"
            Err(e) => {
                self.api = None;
                self.api_error = Some(format!("{e:#}"));
            }
        }
        self
    }

    /// `with_api`, with the changes syntax left to review judged by the workspace's TypeScript as `bitx api --diff`
    /// judges them - so `bitx status` shows the verdict `api --diff` gives. Only the components with a change to
    /// review go to TypeScript, and an unchanged workspace's verdicts come from the cache.
    pub fn with_judged_api(self, ws: &Workspace) -> Self {
        self.with_judged_api_live(ws, &mut |_, _| {})
    }

    /// `with_api`, with the verdicts TypeScript gave an earlier run where nothing that decides them changed since (the
    /// cache `with_judged_api` and `refine_reviews_for_cache` write), and syntax's for the rest - never running
    /// TypeScript. Returns the components whose verdicts are syntax's pending TypeScript (`refine_reviews_cached`):
    /// what `bitx status` judges behind itself, for the next run.
    pub fn with_cached_api(self, ws: &Workspace) -> (Self, std::collections::BTreeSet<ComponentId>) {
        let mut me = self.with_api(ws);
        let mut pending = std::collections::BTreeSet::new();
        if let Some(api) = me.api.take() {
            let mut list: Vec<(ComponentId, Option<Vec<crate::api::ApiChange>>)> = api.into_iter().map(|(id, c)| (id, Some(c))).collect();
            let pass = crate::api::refine_reviews_cached(ws, &mut list);
            pending = list.iter().filter(|(id, _)| pass.pending.contains(&id.to_string())).map(|(id, _)| id.clone()).collect();
            me.api = Some(list.into_iter().filter_map(|(id, c)| c.map(|c| (id, c))).collect());
        }
        (me, pending)
    }

    /// `with_judged_api`, showing the report to `before_judging` once the verdicts that are ready are in (the cached
    /// ones, and syntax's where it settles them) and before TypeScript judges the rest - with the components it's
    /// about to judge, whose verdicts are syntax's until then. Not called when there's nothing to judge. The report
    /// it returns is `with_judged_api`'s.
    pub fn with_judged_api_live(self, ws: &Workspace, before_judging: &mut dyn FnMut(&StatusReport, &std::collections::BTreeSet<ComponentId>)) -> Self {
        let mut me = self.with_api(ws);
        if let Some(api) = me.api.take() {
            let mut list: Vec<(ComponentId, Option<Vec<crate::api::ApiChange>>)> = api.into_iter().map(|(id, c)| (id, Some(c))).collect();
            let mut standing = |api: &std::collections::BTreeMap<ComponentId, Vec<crate::api::ApiChange>>, judging: &std::collections::BTreeSet<ComponentId>| {
                me.api = Some(api.clone());
                before_judging(&me, judging);
                me.api = None;
            };
            crate::api::refine_reviews_live(ws, &mut list, &mut standing);
            me.api = Some(list.into_iter().filter_map(|(id, c)| c.map(|c| (id, c))).collect());
        }
        me
    }
}

pub fn status(ws: &Workspace) -> Result<StatusReport> {
    status_with(ws, false, false)
}

/// Status as install plans from it: package versions come from bit.lock first, node_modules only for what
/// it doesn't record, so the plan depends on the sources and the lock, not on what a previous install left.
pub fn status_for_install(ws: &Workspace) -> Result<StatusReport> {
    status_with(ws, true, false)
}

/// Manifest mode: the components' dependencies as their imports and envs say, their package.json dependency fields
/// left out (see `WorkspaceContext::derive_manifest_deps`) - what `bitx deps fix` compares them with
pub fn status_derived_deps(ws: &Workspace) -> Result<StatusReport> {
    status_with(ws, true, true)
}

/// `.bitmap` out of sync with the scope (legacy syncs it): an entry without a version whose component the scope
/// already has versions of (re-added after export, an edited .bitmap) is at the scope's latest - else the next tag
/// would write a second history from 0.0.1 - and an exported component's entry carries its scope. Writes .bitmap
/// when it changed; returns whether it did. Not on a lane.
pub fn sync_bitmap_with_scope(ws: &Workspace, bitmap: &mut crate::workspace::BitMap, r: &Repository) -> Result<bool> {
    // manifest mode: a release pull request's soft tags already released, and its deletions (bit.lock isn't committed
    // back after the release): the released versions are the current ones - else every later change would read the
    // released ones as changes and snap them again
    let released = if ws.is_manifest_mode() {
        let (settled, dropped, cleared) = crate::snap::settle_in(&ws.root, bitmap, r);
        !settled.is_empty() || !dropped.is_empty() || cleared
    } else {
        false
    };
    if bitmap.lane_id().is_some() {
        if released {
            ws.write_bitmap(bitmap)?;
        }
        return Ok(released);
    }
    {
        let mut synced = released;
        // (manifest mode: a new package with a soft tag is the settle's - adopted only when the version is its own)
        let manifest = ws.is_manifest_mode();
        for e in bitmap.entries.iter_mut().filter(|e| e.is_new() || e.scope().is_empty()).filter(|e| !(manifest && e.is_new() && e.next_version().is_some())) {
            let id = e.id();
            let model = match ModelComponent::load(r, &id) {
                Ok(Some(m)) => m,
                Ok(None) => continue,
                // unreadable isn't missing: .bitmap isn't synced from it, and that's said
                Err(err) => {
                    eprintln!(" ⚠ {id}: its component object in the local scope couldn't be read ({err:#}): .bitmap left as it is");
                    continue;
                }
            };
            let Some(head) = model.head().or_else(|| model.latest_tag().map(|(_, h)| h)) else { continue };
            let exported = model.value["remotes"].as_array().is_some_and(|a| !a.is_empty());
            let new = e.is_new();
            // manifest mode: a package added back after its deletion was released - its scope's head records the
            // deletion: recovered by the next tag (legacy `bit recover`), not left deleted with unchanged files
            let recovering = new && ws.is_manifest_mode() && crate::models::head_is_deleted(r, &head);
            if let Some(o) = e.value.as_object_mut() {
                if new {
                    o.insert("version".into(), model.display_version(&head).into());
                    synced = true;
                }
                if recovering {
                    let config = o.entry("config").or_insert_with(|| serde_json::json!({}));
                    if let Some(c) = config.as_object_mut() {
                        c.insert("teambit.component/remove".into(), serde_json::json!({ "removed": false }));
                    }
                }
                // exported: the entry carries its scope (export writes it; an older .bitmap may not)
                if exported && o.get("scope").and_then(|s| s.as_str()).is_none_or(str::is_empty) {
                    o.insert("scope".into(), id.scope.clone().into());
                    synced = true;
                }
            }
        }
        // a version the scope doesn't have (a reset dropped it, .bitmap kept): back to the scope's head (legacy) - the
        // models read in parallel, the entries checked in order
        let models: Vec<Option<_>> = bitmap.entries.par_iter().map(|e| (!e.is_new() && !e.version().is_empty()).then(|| ModelComponent::load(r, &e.id()))).collect();
        for (e, model) in bitmap.entries.iter_mut().zip(models) {
            let Some(model) = model else { continue };
            let model = match model {
                Ok(Some(m)) => m,
                Ok(None) => {
                    // tagged here, never exported, and the scope lost it (re-initialized): new again (legacy)
                    if e.scope().is_empty() {
                        if let Some(o) = e.value.as_object_mut() {
                            o.insert("version".into(), "".into());
                            synced = true;
                        }
                    }
                    continue;
                }
                // unreadable isn't missing: the entry isn't reset to new, and that's said
                Err(err) => {
                    eprintln!(" ⚠ {}: its component object in the local scope couldn't be read ({err:#}): .bitmap left as it is", e.id());
                    continue;
                }
            };
            if model.resolve(e.version()).is_some() {
                continue;
            }
            // the remote has that version: the objects are outdated, not .bitmap - left as it is, and the component
            // status says it's pending import (legacy ComponentsPendingImport: listed, not an error)
            if !e.scope().is_empty() {
                match remote_has_tag(ws, &e.id(), e.version()) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    // the remote couldn't say (offline, auth): .bitmap is left as it is - a version pulled from git
                    // isn't reverted to the local head because the remote couldn't be asked
                    Err(err) => {
                        eprintln!(" ⚠ {}@{} isn't in the local scope and its remote couldn't be asked ({err:#}): .bitmap left as it is ({BIT} import fetches it)", e.id(), e.version());
                        continue;
                    }
                }
            }
            let Some(head) = model.head().or_else(|| model.latest_tag().map(|(_, h)| h)) else { continue };
            if let Some(o) = e.value.as_object_mut() {
                o.insert("version".into(), model.display_version(&head).into());
                synced = true;
            }
        }
        if synced {
            ws.write_bitmap(bitmap)?;
        }
        Ok(synced)
    }
}

/// Whether a directory holds any file, ignored or not (none: the component's files were deleted).
fn dir_has_any_file(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| e.file_type().is_ok_and(|t| if t.is_dir() { dir_has_any_file(&e.path()) } else { true }))
}

/// A .bitmap version the local scope lacks that the component's remote has: the objects are outdated (legacy
/// ComponentsPendingImport, which asks the remote too). Unreachable, or the remote lacks it too: fine.
pub(crate) fn ensure_not_pending_import(ws: &Workspace, id: &ComponentId, version: &str) -> Result<()> {
    if remote_has_tag(ws, id, version).unwrap_or(false) {
        anyhow::bail!("your workspace has outdated objects. please use \"{BIT} import\" to pull the latest objects from the remote scope\n(specifically: {id}@{version})");
    }
    Ok(())
}

/// Whether the component's remote scope has the tag `version`: a remote answering that it doesn't have the component
/// (or the scope) is `false`; one that couldn't be asked (unreachable, refused) is the error.
fn remote_has_tag(ws: &Workspace, id: &ComponentId, version: &str) -> Result<bool> {
    let opts = serde_json::json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true });
    let fetched = match ws.remote().fetch(&id.scope, &[id.object_hash()], opts) {
        Ok(f) => f,
        Err(e) if !crate::remote::is_unreachable(&e) && format!("{e:#}").to_lowercase().contains("not found") => return Ok(false),
        Err(e) => return Err(e),
    };
    Ok(fetched.iter().filter(|f| f.object.kind == crate::object::ObjectType::Component).filter_map(|f| f.object.json_value().ok()).any(|c| c["versions"][version].is_string()))
}

fn status_with(ws: &Workspace, lock_first: bool, derive_manifest_deps: bool) -> Result<StatusReport> {
    // external package manager mode leaves the root component to the other package manager (legacy refuses both)
    if let Some(cfg) = ws.config()? {
        let dr = &cfg["teambit.dependencies/dependency-resolver"];
        if dr["externalPackageManager"] == true && dr["rootComponent"] == true {
            anyhow::bail!("workspace.jsonc: \"rootComponent\" can't be true with \"externalPackageManager\" - the external package manager owns the root. set rootComponent to false, or remove externalPackageManager to install with Bit");
        }
    }
    let t0 = std::time::Instant::now();
    // (a quick status's laps are debug lines in the file - an IDE runs it every few seconds; a slow one's are always
    // logged, and `--log` shows them all on the console as it always did)
    let lap = |what: &str| {
        let ms = t0.elapsed().as_millis();
        let line = format!("status: {what} at {ms} ms");
        if ms >= 1000 || crate::progress::logs_to_console() { crate::progress::log(&line) } else { crate::progress::debug(&line) }
    };
    let mut bitmap = ws.bitmap()?;
    // no scope yet is no scope; one that can't be opened (an interrupted commit that can't be recovered) is an error,
    // not every component pending import
    let repo = if ws.scope_path.join("objects").is_dir() || ws.scope_path.join("scope.json").is_file() { Some(Repository::open(&ws.scope_path)?) } else { None };
    if let Some(r) = &repo {
        // (read-only: the synced .bitmap isn't written, so it's the one in memory)
        if sync_bitmap_with_scope(ws, &mut bitmap, r)? && !crate::read_only::on() {
            bitmap = ws.bitmap()?;
        }
    }
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let lane_id = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let lane = match (&repo, &lane_id) {
        (Some(r), Some(id)) => Lane::load(r, id)?,
        _ => None,
    };

    // (the derived run's results aren't status's: not from, nor into, its cache)
    let cache = if ws.scope_path.is_dir() && !derive_manifest_deps {
        StatCache::load(ws.scope_path.join("cache").join("nbit").join("stat-cache"))
    } else {
        StatCache::disabled()
    };
    let refs = repo.as_ref().map(RemoteRefs::new);
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let mut ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
    ctx.lock_first = lock_first;
    if ws.scope_path.is_dir() {
        ctx.scan_cache = crate::deps::ScanCache::load(ws.scope_path.join("cache").join("nbit").join("scan-cache.json"));
    }
    ctx.derive_manifest_deps = derive_manifest_deps;
    let unmerged: HashSet<ComponentId> = repo.as_ref().map(read_unmerged).transpose()?.unwrap_or_default();
    lap("setup");

    // on a lane, an entry not available on it (main's component, kept in the bitmap by lane switch) isn't a
    // workspace component (legacy's bitmap.getAllIdsAvailableOnLane); on main it's reported as unavailable
    let mut components: Vec<ComponentStatus> = bitmap
        .entries
        .par_iter()
        .filter(|e| lane_id.is_none() || e.is_available_on_current_lane())
        .map(|entry| component_status(ws, &ctx, repo.as_ref(), refs.as_ref(), lane.as_ref(), &unmerged, &ignore, &cache, entry, &root_dirs))
        .collect::<Result<_>>()?;
    components.sort_by(|a, b| a.id.cmp(&b.id));
    lap(&format!("{} components", components.len()));
    // crates, Python projects and Java modules: the workspace components their manifests depend on (npm packages'
    // come from their imports, above)
    let dirs: Vec<(ComponentId, String)> = bitmap.entries.iter().map(|e| (e.id(), e.root_dir().to_string())).collect();
    // (and what they import of each other without declaring it)
    let crate::toolchain::ManifestGraph { deps: manifest_deps, dev_only, mut undeclared, .. } = crate::toolchain::manifest_graph(&ws.root, &dirs);
    for c in components.iter_mut() {
        for d in manifest_deps.get(&c.id).into_iter().flatten() {
            if !c.fs_component_deps.contains(d) {
                c.fs_component_deps.push(d.clone());
            }
            c.manifest_deps.push((d.clone(), dev_only.contains(&(c.id.clone(), d.clone()))));
        }
        if let Some(u) = undeclared.remove(&c.id) {
            c.undeclared_imports = u;
        }
    }
    if !manifest_deps.is_empty() {
        lap("manifest dependencies");
    }
    // a tracked component whose package the workspace policy also lists (install.main.runtime's
    // addDuplicateComponentAndPackageIssue); removed components and the workspace root don't count
    let policy: std::collections::BTreeSet<String> = {
        let cfg = ws.config()?.unwrap_or(serde_json::Value::Null);
        let p = &cfg["teambit.dependencies/dependency-resolver"]["policy"];
        ["dependencies", "peerDependencies"].iter().flat_map(|k| p[*k].as_object().into_iter().flat_map(|o| o.keys().cloned())).collect()
    };
    if !policy.is_empty() {
        let root = bitmap.entries.iter().find(|e| e.is_workspace_root()).map(|e| e.id());
        for c in components.iter_mut().filter(|c| !c.locally_removed && !c.unavailable_on_main && root.as_ref() != Some(&c.id)) {
            let pkg = crate::deps::detect::component_package_name(&c.id);
            if policy.contains(&pkg) {
                c.duplicate_package = Some(pkg);
            }
        }
    }
    // the caches are an optimization; failing to persist them must not fail status
    let _ = cache.save();
    if let Some(scans) = &ctx.scan_cache {
        scans.save();
    }
    lap("stat cache saved");

    // auto-tag pending: components (not modified themselves) with a modified transitive dependency
    // (workspace.ts listAutoTagPendingComponentIds); new and local-only are excluded from the output
    let graph: HashMap<ComponentId, Vec<ComponentId>> =
        components.iter().map(|c| (c.id.clone(), c.fs_component_deps.clone())).collect();
    let seeds: HashSet<ComponentId> = components.iter().filter(|c| c.is_modified()).map(|c| c.id.clone()).collect();
    if !seeds.is_empty() {
        for c in components.iter_mut() {
            if seeds.contains(&c.id) || c.is_new || c.local_only {
                continue;
            }
            let mut stack = c.fs_component_deps.clone();
            let mut seen = HashSet::new();
            while let Some(d) = stack.pop() {
                if !seen.insert(d.clone()) {
                    continue;
                }
                if seeds.contains(&d) {
                    c.auto_tag_pending = true;
                    break;
                }
                if let Some(next) = graph.get(&d) {
                    stack.extend(next.iter().cloned());
                }
            }
        }
    }
    // (a cycle through a dev-only edge - a test depending on its dependent, Cargo's dev-dependencies, Gradle's
    // testImplementation - is one the build tools allow)
    let circular = if dev_only.is_empty() {
        find_cycles(&graph)
    } else {
        let runtime: HashMap<ComponentId, Vec<ComponentId>> =
            graph.iter().map(|(c, ds)| (c.clone(), ds.iter().filter(|d| !dev_only.contains(&(c.clone(), (*d).clone()))).cloned().collect())).collect();
        find_cycles(&runtime)
    };
    // a dependency deleted in this workspace (bitx delete): its dependents have the RemovedDependencies issue
    let deleted: HashSet<ComponentId> = components.iter().filter(|c| c.locally_removed).map(|c| c.id.clone()).collect();
    if !deleted.is_empty() {
        // (a deleted dependency installed as its package - from its scope, not the workspace's link - is that package)
        let installed_as_package = |d: &ComponentId| {
            let pj = ws.root.join("node_modules").join(crate::deps::detect::component_package_name(d)).join("package.json");
            std::fs::read(&pj).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).is_some_and(|v| v["_bit_local"] != true)
        };
        for c in components.iter_mut().filter(|c| !c.locally_removed) {
            c.removed_deps = c.fs_component_deps.iter().filter(|d| deleted.contains(*d) && !installed_as_package(d)).map(|d| d.to_string()).collect();
            // its package left node_modules with it: missing on the filesystem too (legacy reports both)
            for d in c.fs_component_deps.iter().filter(|d| deleted.contains(*d)) {
                let pkg = crate::deps::detect::component_package_name(d);
                if !ws.root.join("node_modules").join(&pkg).exists() {
                    c.issues.missing_packages.insert(pkg);
                }
            }
        }
    }
    // a dependency soft-removed in its scope (`bitx delete` exported; its head records teambit.component/remove): its
    // dependents have the RemovedDependencies issue - RemovedEnv when it's their env (legacy's addRemovedDepIssue, for
    // every component dependency at the version depended on, extensions included). A workspace component counts by
    // its own .bitmap entry (deleted here: above; recovered: not removed), else by its model.
    if let Some(r) = &repo {
        let in_ws: HashMap<ComponentId, bool> = components.iter().map(|c| (c.id.clone(), c.locally_removed || c.remotely_removed)).collect();
        let mut memo: HashMap<(ComponentId, String), bool> = HashMap::new();
        let mut removed_at = |d: &ComponentId, version: &str| -> bool {
            if version.is_empty() {
                return false;
            }
            if let Some(removed) = in_ws.get(d) {
                return *removed && !deleted.contains(d);
            }
            *memo.entry((d.clone(), version.to_string())).or_insert_with(|| ModelComponent::load(r, d).ok().flatten().is_some_and(|m| removed_in_scope(r, &m, version)))
        };
        for c in components.iter_mut().filter(|c| !c.locally_removed) {
            let mut removed: Vec<String> = Vec::new();
            for d in &c.issues.ordered.components {
                let id = format!("{}@{}", d.id, d.version);
                if removed_at(&d.id, &d.version) && !c.removed_deps.iter().any(|r| r.split('@').next() == Some(&d.id.to_string())) && !removed.contains(&id) {
                    removed.push(id);
                }
            }
            for (name, _, version) in &c.issues.extensions {
                let Some(version) = version.as_deref().filter(|_| name.contains('/') && !crate::deps::core_aspects::is_core_aspect_id(name)) else { continue };
                let cid = ctx.parse_id(name).0;
                if !removed_at(&cid, version) {
                    continue;
                }
                let is_env = c.issues.env.as_deref().is_some_and(|e| e.split('@').next() == Some(name.as_str()));
                if is_env {
                    c.removed_env = Some(format!("{cid}@{version}"));
                } else if !removed.iter().any(|x| x.split('@').next() == Some(&cid.to_string())) {
                    removed.push(format!("{cid}@{version}"));
                }
            }
            c.removed_deps.extend(removed);
        }
    }
    // (a cycle of Python projects: Python's packaging allows it - airflow's apache-airflow, core and providers -
    // shown, not an issue)
    let dir_of: HashMap<ComponentId, String> = bitmap.entries.iter().map(|e| (e.id(), e.root_dir().to_string())).collect();
    let python = |id: &ComponentId| dir_of.get(id).is_some_and(|d| crate::toolchain::Toolchain::of(&ws.root, &ws.root.join(d)) == Some(crate::toolchain::Toolchain::Python));
    let (allowed_cycles, circular): (Vec<Vec<ComponentId>>, Vec<Vec<ComponentId>>) = circular.into_iter().partition(|cy| cy.iter().all(python));
    // a component in a cycle has the CircularDependencies issue (legacy: a tag blocker, --ignore-issues lifts it)
    for cycle in &circular {
        for c in components.iter_mut().filter(|c| cycle.contains(&c.id)) {
            c.circular_with = cycle.iter().filter(|m| **m != c.id).map(|m| m.to_string()).collect();
        }
    }

    let (mut staged, mut pending_update_dependents) = (Vec::new(), Vec::new());
    if let (Some(repo), Some(refs)) = (&repo, &refs) {
        let ws_versions: HashMap<ComponentId, String> = bitmap
            .entries
            .iter()
            .filter(|e| e.is_available_on_current_lane())
            .map(|e| (e.id(), e.version().to_string()))
            .collect();
        let index = repo.read_index()?;
        lap(&format!("index read ({} components)", index.components.len()));
        let found: Vec<Option<Staged>> = index
            .components
            .par_iter()
            .filter(|c| !c.is_symlink)
            .map(|item| -> Result<Option<Staged>> {
                let Some(obj) = repo.load(&item.hash)? else { return Ok(None) };
                let model = ModelComponent::from_raw(&obj)?;
                export_pending(repo, refs, lane.as_ref(), &model, ws_versions.get(&model.id()).map(|s| s.as_str()))
            })
            .collect::<Result<_>>()?;
        for s in found.into_iter().flatten() {
            if lane.as_ref().is_some_and(|l| l.update_dependents.contains_key(&s.id)) {
                pending_update_dependents.push(s.id);
            } else {
                staged.push(s);
            }
        }
        // a hidden updateDependent cascaded here and not exported yet is pending too
        if let Some(l) = lane.as_ref() {
            for (id, h) in &l.update_dependents {
                if crate::cascade::is_local(repo, h) && !pending_update_dependents.contains(id) {
                    pending_update_dependents.push(id.clone());
                }
            }
        }
        staged.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
        pending_update_dependents.sort();
    }

    // components using a deprecated component (legacy's non-blocking DeprecatedDependencies), unless deprecated
    // themselves: a workspace component by its .bitmap config or its version, another by its model
    {
        let configured = |id: &ComponentId| {
            bitmap.entries.iter().find(|e| e.id() == *id).and_then(|e| e.config()).and_then(|c| c.get("teambit.component/deprecation").cloned()).map(|d| d["deprecate"] == true || d["range"].is_string())
        };
        let deprecated: HashSet<ComponentId> = components.iter().filter(|c| configured(&c.id).unwrap_or(c.deprecated)).map(|c| c.id.clone()).collect();
        let in_ws: HashSet<ComponentId> = components.iter().map(|c| c.id.clone()).collect();
        // a component outside the workspace, at the version depended on (legacy's ModelComponent.isDeprecated): its head's
        // deprecation config (`deprecate`, or a `range` that version's tag falls in), else the model's old flag
        let mut outside: HashSet<(ComponentId, String)> = HashSet::new();
        if let Some(r) = &repo {
            let wanted: HashSet<(ComponentId, String)> =
                components.iter().flat_map(|c| c.issues.ordered.components.iter().map(|d| (d.id.clone(), d.version.clone()))).filter(|(d, _)| !in_ws.contains(d)).collect();
            for (d, version) in wanted {
                if ModelComponent::load(r, &d).ok().flatten().is_some_and(|m| deprecated_at(r, &m, &version)) {
                    outside.insert((d, version));
                }
            }
        }
        if !deprecated.is_empty() || !outside.is_empty() {
            for c in components.iter_mut().filter(|c| !deprecated.contains(&c.id)) {
                let used: Vec<String> = c
                    .issues
                    .ordered
                    .components
                    .iter()
                    .filter(|d| deprecated.contains(&d.id) || outside.contains(&(d.id.clone(), d.version.clone())))
                    .map(|d| if d.version.is_empty() { d.id.to_string() } else { format!("{}@{}", d.id, d.version) })
                    .collect();
                if !used.is_empty() {
                    c.warnings.push("DeprecatedDependencies");
                    c.deprecated_deps = used;
                }
            }
        }
    }
    // legacy's removeIgnoredIssuesFromComponents: issues workspace.jsonc or the component's config ignores
    {
        let list = |v: &serde_json::Value| v["ignoreIssues"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<_>>();
        let global = ws.config().ok().flatten().map(|c| list(&c["teambit.component/issues"])).unwrap_or_default();
        for c in components.iter_mut() {
            let own = c.issues.extensions.iter().find(|(id, _, _)| id == "teambit.component/issues").map(|(_, cfg, _)| list(cfg)).unwrap_or_default();
            c.ignored_issues = global.iter().chain(own.iter()).cloned().collect();
            if !c.ignored_issues.is_empty() {
                let ignored = c.ignored_issues.clone();
                c.warnings.retain(|w| !ignored.iter().any(|i| i == w));
            }
        }
    }
    lap("staged");
    let mut during_merge: Vec<ComponentId> = unmerged.into_iter().collect();
    during_merge.sort();
    let lane_merge = ws.scope_path.join("last-merged").is_dir();
    Ok(StatusReport { components, during_merge, lane_merge, circular, allowed_cycles, staged, pending_update_dependents, lane: lane_id, updates_from_main: None, api: None, api_error: None })
}

/// Whether `version` of a component is soft-removed in its scope, as legacy's ModelComponent.isRemoved decides it:
/// its head Version's teambit.component/remove config - `removed`, or a `range` the version's tag satisfies, or `snaps`
/// listing it. Not removed when the head isn't in the local scope (legacy: unknown).
fn removed_in_scope(repo: &Repository, model: &ModelComponent, version: &str) -> bool {
    let Some(head) = model.head() else { return false };
    let Some(v) = Version::load(repo, &head).ok().flatten() else { return false };
    let Some(cfg) = v.value["extensions"].as_array().into_iter().flatten().find(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove")).map(|e| e["config"].clone()) else {
        return false;
    };
    if cfg["removed"] == true {
        return true;
    }
    if let Some(range) = cfg["range"].as_str() {
        if model.tags().iter().any(|(t, _)| t == version) {
            return crate::semver::Semver::parse(version).is_some_and(|tag| crate::install::range::Range::parse(range).is_some_and(|r| r.satisfies(&tag)));
        }
    }
    cfg["snaps"].as_array().is_some_and(|s| s.iter().any(|x| x.as_str() == Some(version)))
}

/// Whether `version` of a component is deprecated, as legacy's ModelComponent.isDeprecated decides it: the model's old
/// `deprecated` flag, else its head's teambit.component/deprecation config - `deprecate`, or a `range` the version's tag
/// satisfies (a range never covers a snap).
fn deprecated_at(repo: &Repository, model: &ModelComponent, version: &str) -> bool {
    if model.deprecated() {
        return true;
    }
    let Some(head) = model.head() else { return false };
    let Some(v) = Version::load(repo, &head).ok().flatten() else { return false };
    let Some(cfg) = v.value["extensions"].as_array().into_iter().flatten().find(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/deprecation")).map(|e| e["config"].clone()) else {
        return false;
    };
    if cfg["deprecate"] == true {
        return true;
    }
    let (Some(range), Some(tag)) = (cfg["range"].as_str(), crate::semver::Semver::parse(version)) else { return false };
    model.tags().iter().any(|(t, _)| t == version) && crate::install::range::Range::parse(range).is_some_and(|r| r.satisfies(&tag))
}

/// NonLoadedEnv approximation: the component's current env isn't a workspace component, isn't core,
/// and isn't installed in node_modules.
fn env_not_loaded(ctx: &WorkspaceContext, env: &str, comp_dir: &std::path::Path) -> Option<String> {
    let bare = env.split('@').next().unwrap_or(env);
    let cid = ctx.parse_id(bare).0;
    if ctx.components.contains_key(&cid) || crate::deps::core_aspects::is_core_env(bare) || crate::deps::core_aspects::is_core_aspect_id(bare) {
        return None;
    }
    let pkg = crate::deps::detect::component_package_name(&cid);
    if ctx.package_dir(comp_dir, &pkg).is_some() {
        return None;
    }
    Some(env.to_string())
}

/// The component's package name: the recorded `packageName`, else the default.
fn package_name_of(version: &Version, id: &ComponentId) -> String {
    version.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| crate::models::ext_id(e).as_deref() == Some(crate::deps::core_aspects::DEP_RESOLVER_ASPECT))
        .and_then(|e| e["data"]["packageName"].as_str().map(String::from))
        .unwrap_or_else(|| crate::deps::detect::component_package_name(id))
}

/// `<scope>/unmerged.json` ids.
fn read_unmerged(repo: &Repository) -> Result<HashSet<ComponentId>> {
    let v = crate::repo::read_json_opt(&repo.path.join("unmerged.json"))?;
    Ok(v.and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|e| ComponentId::new(e["id"]["scope"].as_str().unwrap_or_default(), e["id"]["name"].as_str().unwrap_or_default()))
        .collect())
}

/// Strongly connected components with more than one node (Tarjan), each sorted.
fn find_cycles(graph: &HashMap<ComponentId, Vec<ComponentId>>) -> Vec<Vec<ComponentId>> {
    struct T<'a> {
        g: &'a HashMap<ComponentId, Vec<ComponentId>>,
        index: HashMap<&'a ComponentId, usize>,
        low: HashMap<&'a ComponentId, usize>,
        on: HashSet<&'a ComponentId>,
        stack: Vec<&'a ComponentId>,
        next: usize,
        out: Vec<Vec<ComponentId>>,
    }
    fn visit<'a>(t: &mut T<'a>, v: &'a ComponentId) {
        t.index.insert(v, t.next);
        t.low.insert(v, t.next);
        t.next += 1;
        t.stack.push(v);
        t.on.insert(v);
        for w in t.g.get(v).into_iter().flatten() {
            let Some((w, _)) = t.g.get_key_value(w) else { continue };
            if !t.index.contains_key(w) {
                visit(t, w);
                let lw = t.low[w];
                let lv = t.low.get_mut(v).unwrap();
                *lv = (*lv).min(lw);
            } else if t.on.contains(w) {
                let iw = t.index[w];
                let lv = t.low.get_mut(v).unwrap();
                *lv = (*lv).min(iw);
            }
        }
        if t.low[v] == t.index[v] {
            let mut scc = Vec::new();
            while let Some(w) = t.stack.pop() {
                t.on.remove(w);
                scc.push(w.clone());
                if w == v {
                    break;
                }
            }
            if scc.len() > 1 {
                scc.sort();
                t.out.push(scc);
            }
        }
    }
    let mut t = T { g: graph, index: HashMap::new(), low: HashMap::new(), on: HashSet::new(), stack: vec![], next: 0, out: vec![] };
    let mut keys: Vec<&ComponentId> = graph.keys().collect();
    keys.sort();
    for k in keys {
        if !t.index.contains_key(k) {
            visit(&mut t, k);
        }
    }
    t.out
}

/// `listExportPendingComponentsIds` for one model component, plus `getLocalTagsOrHashes`.
fn export_pending(
    repo: &Repository,
    refs: &RemoteRefs,
    lane: Option<&Lane>,
    model: &ModelComponent,
    workspace_version: Option<&str>,
) -> Result<Option<Staged>> {
    let id = model.id();
    let Some(ws_version) = workspace_version else {
        // not in .bitmap: lane-aware check only when the component is on the lane
        if lane.is_some_and(|l| l.contains(&id)) {
            return staged_from_divergence(repo, refs, lane, model, None);
        }
        let local = local_state_versions(model);
        return Ok((!local.is_empty()).then(|| Staged { id, versions: local }));
    };
    staged_from_divergence(repo, refs, lane, model, Some(ws_version))
}

fn staged_from_divergence(
    repo: &Repository,
    refs: &RemoteRefs,
    lane: Option<&Lane>,
    model: &ModelComponent,
    workspace_version: Option<&str>,
) -> Result<Option<Staged>> {
    let id = model.id();
    let heads = Heads::populate(model, lane, refs)?;
    let graph = VersionGraph::load(repo, &id)?;
    // detached-head: on main, compare from the .bitmap version rather than the head
    let source = match workspace_version.filter(|v| !v.is_empty() && !heads.on_lane) {
        Some(v) => model.resolve(v),
        None => heads.local().map(String::from),
    };
    let d = if lane.is_none() { crate::heads::diverge_unexported(repo, &graph, model, source.as_deref(), heads.target())? } else { diverge(&graph, source.as_deref(), heads.target())? };
    if !d.is_source_ahead() {
        return Ok(None);
    }
    let mut hashes = d.source_only;
    if let Some(lane) = lane {
        // lean-lane filter: main-origin versions merged into the lane aren't re-exported
        let lane_head = lane.head_of(&id).cloned();
        let mut kept = Vec::new();
        for h in hashes {
            if lane_head.as_deref() == Some(h.as_str()) {
                kept.push(h);
                continue;
            }
            let Some(v) = Version::load(repo, &h)? else { continue };
            let lane_origin = !v.value["origin"]["lane"].is_null();
            let mutated = !v.value["squashed"].is_null() || !v.value["unrelated"].is_null();
            if lane_origin || mutated {
                kept.push(h);
            }
        }
        hashes = kept;
    }
    // the component is staged regardless of the filter; versions show what export would push
    let versions: Vec<String> = hashes.iter().rev().map(|h| model.display_version(h)).collect();
    Ok(Some(Staged { id, versions }))
}

/// `isLocallyChangedRegardlessOfLanes`: versions marked local in the model's `state`.
fn local_state_versions(model: &ModelComponent) -> Vec<String> {
    model.value["state"]["versions"]
        .as_object()
        .map(|m| m.iter().filter(|(_, s)| s["local"].as_bool().unwrap_or(false)).map(|(v, _)| v.clone()).collect())
        .unwrap_or_default()
}

/// A component's workspace dependencies as its files import them, without its Version (none when they can't be
/// detected).
fn fs_deps_without_version(ctx: &WorkspaceContext, ignore: &WorkspaceIgnore, entry: &BitMapEntry, root_dirs: &[String]) -> Vec<ComponentId> {
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
    let Ok(files) = component_files(ignore, entry.root_dir(), &nested) else { return Vec::new() };
    if files.is_empty() {
        return Vec::new();
    }
    let hashes: std::collections::BTreeMap<String, String> = files.iter().map(|f| (f.relative_path.clone(), String::new())).collect();
    let empty = Version { hash: String::new(), value: serde_json::json!({ "extensions": [], "files": [] }) };
    match from_filesystem(ctx, entry, &files, &hashes, &empty) {
        Ok((fs_c, _)) => fs_c.dependencies.iter().chain(fs_c.dev_dependencies.iter()).map(|d| ctx.parse_id(d).0).collect(),
        Err(_) => Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn component_status(
    ws: &Workspace,
    ctx: &WorkspaceContext,
    repo: Option<&Repository>,
    refs: Option<&RemoteRefs>,
    lane: Option<&Lane>,
    unmerged: &HashSet<ComponentId>,
    ignore: &WorkspaceIgnore,
    cache: &StatCache,
    entry: &BitMapEntry,
    root_dirs: &[String],
) -> Result<ComponentStatus> {
    let mut st = ComponentStatus {
        id: entry.id(),
        version: entry.version().to_string(),
        is_new: entry.is_new(),
        pending_config: entry.config().is_some(),
        soft_tagged: entry.next_version().is_some(),
        local_only: entry.local_only(),
        locally_removed: entry.is_soft_removed(),
        during_merge: unmerged.contains(&entry.id()),
        ..Default::default()
    };
    let on_main = lane.is_none();
    // unavailable on main: an entry that only exists on lanes, whose model has a main head
    if on_main && !entry.is_available_on_current_lane() {
        if let Some(repo) = repo {
            st.unavailable_on_main = ModelComponent::load(repo, &st.id)?.is_some_and(|m| m.head().is_some());
        }
        return Ok(st);
    }
    let dir = ws.root.join(entry.root_dir());
    // marked deleted with its files still there (lane merge --no-snap of the other side's deletion): pending as
    // well - the snap records it and removes the files
    if dir.is_dir() && st.locally_removed && !st.is_new {
        let recorded = repo
            .and_then(|r| ModelComponent::load(r, &st.id).ok().flatten().and_then(|m| m.resolve(entry.version())).and_then(|h| crate::models::Version::load(r, &h).ok().flatten()))
            .is_some_and(|v| v.value["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove") && e["config"]["removed"] == true));
        if !recorded {
            st.pending_delete = true;
            return Ok(st);
        }
    }
    if !dir.is_dir() {
        if st.locally_removed && !st.is_new {
            // recorded already when the version it's on carries the removal
            let recorded = repo
                .and_then(|r| ModelComponent::load(r, &st.id).ok().flatten().and_then(|m| m.resolve(entry.version())).and_then(|h| crate::models::Version::load(r, &h).ok().flatten()))
                .is_some_and(|v| {
                    v.value["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove") && e["config"]["removed"] == true)
                });
            st.pending_delete = !recorded;
            // deleted here and diverged from the remote: merge-pending all the same (legacy lists it in both)
            if let (Some(r), Some(refs), false) = (repo, refs, st.during_merge) {
                if let Some(model) = ModelComponent::load(r, &st.id)? {
                    let heads = Heads::populate(&model, lane, refs)?;
                    let target = if heads.on_lane { heads.lane_head_remote.as_deref() } else { heads.remote_head.as_deref() };
                    let graph = VersionGraph::load(r, &st.id)?;
                    let d = if heads.on_lane { diverge(&graph, heads.local(), target)? } else { crate::heads::diverge_unexported(r, &graph, &model, heads.local(), target)? };
                    if d.is_diverged() {
                        st.merge_pending = Some((d.source_only.len(), d.target_only.len()));
                    }
                }
            }
            return Ok(st);
        }
        st.missing_dir = true;
        return Ok(st);
    }
    if st.is_new {
        // never snapped: dependencies are still detected (missing packages are issues, as in legacy, and
        // install resolves them), against an empty Version
        let prefix = format!("{}/", entry.root_dir());
        let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
        let files = component_files(ignore, entry.root_dir(), &nested)?;
        // its directory has no files left: not a component to snap (legacy: invalid)
        if files.is_empty() {
            st.main_file_missing = true;
            st.no_files = !dir_has_any_file(&dir);
            st.ignored_dir = !st.no_files;
            return Ok(st);
        }
        let hashes: std::collections::BTreeMap<String, String> = files.iter().map(|f| (f.relative_path.clone(), String::new())).collect();
        let empty = Version { hash: String::new(), value: serde_json::json!({ "extensions": [], "files": [] }) };
        // (an error detecting them is the status's, as for a snapped component: no dependencies would drop it from
        // its dependencies' dependents, and no issues would let it be snapped)
        let (fs_c, issues) = from_filesystem(ctx, entry, &files, &hashes, &empty).map_err(|e| anyhow::anyhow!("{}: detecting its dependencies: {e:#}", st.id))?;
        st.issues = issues;
        if st.issues.missing_packages_soft && !st.issues.missing_packages.is_empty() {
            st.warnings.push("MissingPackagesDependenciesOnFs");
        }
        st.fs_component_deps = fs_c.dependencies.iter().chain(fs_c.dev_dependencies.iter()).map(|d| ctx.parse_id(d).0).collect();
        // the same link/dist warnings as a snapped component (legacy reports them for new ones too); never for
        // the workspace root, it isn't linked or compiled
        if crate::toolchain::Toolchain::of(&ws.root, &dir).is_none() && entry.root_dir() != crate::workspace::files::WORKSPACE_ROOT_DIR {
            // manifest mode: the repo's package manager links the workspace packages, and not into the root
            // node_modules - pnpm links each one only into the node_modules of the packages depending on it (an
            // app nothing depends on is linked nowhere, nor needs to be). A dependent that can't resolve one has
            // the missing-packages issue; a root link Bit's layout would make isn't one.
            let linked_by_package_manager = ws.is_manifest_mode();
            let pkg_dir = ws.root.join("node_modules").join(crate::deps::detect::component_package_name(&st.id));
            if !pkg_dir.exists() && !linked_by_package_manager {
                st.warnings.push("MissingLinksFromNodeModulesToSrc");
            }
            if missing_dists(ws, &st.issues.env, &pkg_dir, &files, linked_by_package_manager) {
                st.warnings.push("MissingDists");
            }
        }
        if !st.issues.import_from_directory.is_empty() {
            st.warnings.push("ImportFromDirectory");
        }
        return Ok(st);
    }
    // its objects aren't in the local scope (a fresh clone not imported yet): still, the dependencies its files import
    // are kept aside for `impact`, which counts its dependents rather than silently none
    let pending = |mut st: ComponentStatus| -> Result<ComponentStatus> {
        st.import_pending = true;
        st.pending_import_deps = fs_deps_without_version(ctx, ignore, entry, root_dirs);
        // the install's status (lock first): its dependencies as its files and manifest declare them, as a new
        // component's - an install that couldn't fetch its version would otherwise plan without it, and drop its
        // packages and its env's from bit.lock
        if ctx.lock_first {
            let prefix = format!("{}/", entry.root_dir());
            let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
            let files = component_files(ignore, entry.root_dir(), &nested)?;
            if !files.is_empty() {
                let hashes: std::collections::BTreeMap<String, String> = files.iter().map(|f| (f.relative_path.clone(), String::new())).collect();
                let empty = Version { hash: String::new(), value: serde_json::json!({ "extensions": [], "files": [] }) };
                if let Ok((_, issues)) = from_filesystem(ctx, entry, &files, &hashes, &empty) {
                    st.issues = issues;
                }
            }
        }
        Ok(st)
    };
    let (Some(repo), Some(refs)) = (repo, refs) else {
        return pending(st);
    };
    let Some(model) = ModelComponent::load(repo, &st.id)? else {
        return pending(st);
    };
    let Some(version_hash) = model.resolve(entry.version()) else {
        return pending(st);
    };
    let Some(version) = Version::load(repo, &version_hash)? else {
        return pending(st);
    };

    st.version_date = version.date_ms();
    st.version_author = version.value["log"]["username"].as_str().map(String::from);
    st.stored_env = version.env();
    // deprecation is recorded on the version (teambit.component/deprecation); older components on the model
    st.deprecated = model.deprecated()
        || version.value["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/deprecation") && e["config"]["deprecate"] == true);

    let (on_disk, hashes, file_changes, unmarked) = compare_files(repo, ignore, cache, entry, root_dirs, &version)?;
    st.file_changes = file_changes;
    st.unmarked_rewrite = unmarked;
    if on_disk.is_empty() {
        st.ignored_dir = true;
        st.no_files = !dir_has_any_file(&ws.root.join(entry.root_dir()));
    }
    if !entry.main_file().is_empty() && !on_disk.iter().any(|f| f.relative_path == entry.main_file()) {
        st.main_file_missing = true;
    }

    // everything else Version.id() hashes: deps, packages, env/extensions, main file (components that
    // exist only on a lane have no main head, and need it as much)
    // its extension dependencies with their version (`id@version`), for the pinned ones below
    let extension_deps: Vec<String>;
    {
        let (fs_c, issues) = from_filesystem(ctx, entry, &on_disk, &hashes, &version)?;
        extension_deps = fs_c.extension_dependencies.iter().cloned().collect();
        st.modified_reasons = Comparable::from_version(&version).diff_with(&version, &fs_c, &ctx.root, &ctx.root.join(entry.root_dir())).into_iter().filter(|r| r != "files").collect();
        st.issues = issues;
        if st.issues.missing_packages_soft && !st.issues.missing_packages.is_empty() {
            st.warnings.push("MissingPackagesDependenciesOnFs");
        }
        st.fs_component_deps = fs_c
            .dependencies
            .iter()
            .chain(fs_c.dev_dependencies.iter())
            .chain(fs_c.extension_dependencies.iter())
            .map(|d| ctx.parse_id(d).0)
            .collect();
        // (manifest mode, a package building with its own script: the env isn't what builds it - not an issue)
        let own_build = crate::package_script::builds_itself(&ctx.root, entry.root_dir());
        // (an env without a version is that issue, not a failed load - legacy reports ExternalEnvWithoutVersion alone)
        st.env_not_loaded = st.issues.env.clone().filter(|_| !own_build && st.issues.env_without_version.is_none()).and_then(|env| env_not_loaded(ctx, &env, &dir));
    }
    // warnings: the component's package link in node_modules, and its compiled dist (JS components only:
    // a crate or a Python project is never linked into node_modules)
    let pkg_dir = ws.root.join("node_modules").join(package_name_of(&version, &st.id));
    let own_toolchain = crate::toolchain::Toolchain::of(&ws.root, &dir).is_some();
    if own_toolchain || entry.root_dir() == crate::workspace::files::WORKSPACE_ROOT_DIR {
        // a version recorded with a core env newer than this bitx's: built with this one's (sign says so too)
        if crate::models::env_of(&version.value).is_some_and(|e| crate::core_envs::newer_than_this_bitx(&e).is_some()) {
            st.warnings.push("NewerCoreEnv");
        }
    } else {
        // (manifest mode: see the new component's case)
        if !pkg_dir.exists() && !ws.is_manifest_mode() {
            st.warnings.push("MissingLinksFromNodeModulesToSrc");
        }
        if missing_dists(ws, &st.issues.env, &pkg_dir, &on_disk, ws.is_manifest_mode()) {
            st.warnings.push("MissingDists");
        }
    }
    if !st.issues.import_from_directory.is_empty() {
        st.warnings.push("ImportFromDirectory");
    }
    // a workspace component it depends on at a version its config sets (deps set, variants, env): not the
    // workspace's version - legacy's PinnedDependencies (not a blocker)
    // (legacy filters by workspace.hasId: an external component pinned by the config isn't one)
    // (not bitx's env crates: their contract's pin is the policy bitx writes at its workspace version on every tag)
    if !crate::core_envs::is_env_component(&entry.id()) {
        st.pinned_deps = pinned_dependencies(ctx, &extension_deps, &st.issues);
        if !st.pinned_deps.is_empty() {
            st.warnings.push("PinnedDependencies");
        }
    }
    // remotely soft-removed: the stored version carries `teambit.component/remove` config removed:true
    let stored_removed = !st.during_merge
        && version.value["extensions"].as_array().into_iter().flatten().any(|e| {
            crate::models::ext_id(e).as_deref() == Some("teambit.component/remove") && e["config"]["removed"].as_bool() == Some(true)
        });
    // (recovered here: `removed: false`, or the aspect unset with "-")
    let recovered_here = entry.config().and_then(|c| c.get("teambit.component/remove")).is_some_and(|v| v.as_str() == Some("-") || v["removed"] == false);
    st.remotely_removed = stored_removed && !recovered_here;
    st.recovered = stored_removed && recovered_here;
    // snapped on main (tag pending): main head is a snap
    if on_main && !st.during_merge && !st.local_only {
        if let Some(head) = model.head() {
            if model.tag_of(&head).is_none() {
                st.snapped_head = Some(head);
            }
        }
    }

    let heads = Heads::populate(&model, lane, refs)?;
    let graph = VersionGraph::load(repo, &st.id)?;
    if !heads.on_lane {
        crate::heads::ensure_local_head(repo, &graph, &model, &st.id)?;
    }

    // merge pending (getDivergeDataForMergePending): local vs remote heads, no detached-head handling
    if !st.during_merge {
        let target = if heads.on_lane { heads.lane_head_remote.as_deref() } else { heads.remote_head.as_deref() };
        let d = if heads.on_lane { diverge(&graph, heads.local(), target)? } else { crate::heads::diverge_unexported(repo, &graph, &model, heads.local(), target)? };
        if d.is_diverged() {
            st.merge_pending = Some((d.source_only.len(), d.target_only.len()));
        }
    }

    // outdated (components-list.ts listOutdatedComponents)
    let on_lane_but_missing = lane.is_some_and(|l| !l.components.contains_key(&st.id));
    if st.merge_pending.is_none() && !st.during_merge && !on_lane_but_missing {
        let latest_locally = heads.head_regardless_of_lane().map(|h| model.display_version(h));
        let remote = heads.lane_head_remote.as_deref().or(heads.remote_head.as_deref());
        let head_include_remote = match (remote, heads.head_regardless_of_lane()) {
            (None, _) => latest_locally.clone(),
            (Some(r), None) => Some(r.to_string()),
            (Some(_), Some(_)) if heads.on_lane && heads.lane_head_remote.is_none() => latest_locally.clone(),
            (Some(r), Some(_)) => {
                let source = if heads.on_lane { heads.local().map(String::from) } else { Some(version_hash.clone()) };
                let d = diverge(&graph, source.as_deref(), heads.target())?;
                if d.is_target_ahead() { Some(model.display_version(r)) } else { latest_locally.clone() }
            }
        };
        let latest_greater = match &latest_locally {
            None => false,
            Some(latest) => {
                match (crate::semver::Semver::parse(latest), crate::semver::Semver::parse(entry.version())) {
                    (Some(a), Some(b)) => a > b,
                    _ if latest == entry.version() => false,
                    _ => model.resolve(latest) != Some(version_hash.clone()),
                }
            }
        };
        if head_include_remote != latest_locally || latest_greater {
            st.outdated_to = head_include_remote;
            st.outdated_latest_tag = model.latest_tag().map(|(t, _)| t);
        }
    }
    Ok(st)
}

/// Whether a component's package has its compiled output: `dist`, or the directory of its package.json `main` when
/// none of the component's own files are there - an env compiler with a dist dir of its own (a VS Code extension's
/// esbuild compiler writes `out`, its `main` is `out/extension.js`).
fn has_compiled_output(pkg_dir: &std::path::Path, files: &[crate::workspace::files::ComponentFile]) -> bool {
    if pkg_dir.join("dist").exists() {
        return true;
    }
    let Some(main) = std::fs::read_to_string(pkg_dir.join("package.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v["main"].as_str().map(|m| m.trim_start_matches("./").to_string()))
    else {
        return false;
    };
    let Some((dir, _)) = main.split_once('/') else { return false };
    let is_source_dir = files.iter().any(|f| f.relative_path.split_once('/').is_some_and(|(top, _)| top == dir));
    !is_source_dir && pkg_dir.join(&main).is_file()
}

/// A component's files on disk against its version's: the files, each one's hash (relativePath → sha1 of its
/// content, as versioned), and what was added, modified or removed since the version.
/// (and whether it's a crate without the import's mark whose Cargo.toml is exactly as an import rewrites its recorded
/// one: modified, and a tag/snap blocker until imported again or the issue ignored)
type ComparedFiles = (Vec<crate::workspace::files::ComponentFile>, std::collections::BTreeMap<String, String>, Vec<FileChange>, bool);
fn compare_files(repo: &Repository, ignore: &WorkspaceIgnore, cache: &StatCache, entry: &BitMapEntry, root_dirs: &[String], version: &Version) -> Result<ComparedFiles> {
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
    let on_disk = component_files(ignore, entry.root_dir(), &nested)?;
    let mut hashes = std::collections::BTreeMap::new();
    let mut changes = Vec::new();
    let mut unmarked = false;
    for f in &on_disk {
        // (the workspace-root component's .bitmap: compared as versioned, never from the stat cache)
        let h = if entry.root_dir() == crate::workspace::files::WORKSPACE_ROOT_DIR && f.relative_path == ".bitmap" {
            crate::object::RawObject::source(crate::workspace::files::contents_for_versioning(".", ".bitmap", crate::workspace::files::normalize_eol(std::fs::read(&f.abs)?))).hash
        } else {
            cache.hash(&format!("{prefix}{}", f.relative_path), &f.abs)?
        };
        hashes.insert(f.relative_path.clone(), h);
    }
    // (not its build members' files, which a version an older bitx tagged recorded too: never written here)
    let mut stored: HashMap<String, String> =
        crate::workspace::files::without_members_files(repo, version.files()).into_iter().map(|f| (f.relative_path, f.hash)).collect();
    // an emptied file object (a corrupted scope; one stat each - its content isn't read) fails like legacy's inflate
    if let Some(h) = stored.values().find(|h| std::fs::metadata(repo.object_path(h)).is_ok_and(|m| m.len() == 0)) {
        anyhow::bail!("fatal: zlib.inflate of \"{}\" has failed with an error: \"unexpected end of file\"\ntry running {BIT} import --all-history to fix the corrupted objects", repo.object_path(h).display());
    }
    // what its version has under a folder its manifests declare a module, project or member crate (a Maven parent's
    // `<module>`, a Gradle include, a Cargo workspace member) that another component holds inside its own - a module
    // placed under its parent's folder, over the copy of it an older parent version recorded - is that component's:
    // never read there as the parent's (its files never are). Any other stored file stays the component's: one under
    // a component moved inside it reads as gone from it, as `diff` shows and a tag records. (Manifest mode's
    // workspace-root component: every other component's folder.)
    {
        let manifest_mode = !ignore.root().join(crate::workspace::BITMAP).is_file();
        let inner: Vec<String> = if entry.root_dir() == crate::workspace::files::WORKSPACE_ROOT_DIR {
            if manifest_mode {
                root_dirs.iter().filter(|d| !d.is_empty() && d.as_str() != crate::workspace::files::WORKSPACE_ROOT_DIR).map(|d| format!("{d}/")).collect()
            } else {
                Vec::new()
            }
        } else {
            let inside: Vec<&str> = nested.iter().filter_map(|d| d.strip_prefix(&prefix)).collect();
            if inside.is_empty() {
                Vec::new()
            } else {
                let declared = crate::workspace::files::declared_module_dirs(repo, &version.files());
                inside.into_iter().filter(|r| declared.iter().any(|d| d == r)).map(|r| format!("{r}/")).collect()
            }
        };
        if !inner.is_empty() {
            stored.retain(|p, _| !inner.iter().any(|d| p.starts_with(d.as_str())));
        }
    }
    // a workspace-root component written into a directory of its own: its versioned .bitmap is never written there
    // (a nested map makes a broken nested workspace), so its absence isn't a change
    if entry.root_dir() != crate::workspace::files::WORKSPACE_ROOT_DIR && !hashes.contains_key(".bitmap") {
        stored.remove(".bitmap");
    }
    // (a crate an import wrote - cargo::may_be_built_here - its Cargo.toml exactly as its version's built here: as its
    // version's)
    if let (Some(h), Some(stored_h)) = (hashes.get("Cargo.toml").cloned(), stored.get("Cargo.toml").cloned()) {
        if h != stored_h {
            let dir = ignore.root().join(entry.root_dir());
            if let (Ok(Some(rec)), Ok(fs_src)) = (repo.load(&stored_h), std::fs::read(dir.join("Cargo.toml"))) {
                let crate_dirs: Vec<(String, String)> = root_dirs.iter().filter_map(|d| crate::cargo::crate_name(&ignore.root().join(d)).map(|n| (n, d.clone()))).collect();
                if crate::cargo::may_be_built_here(&entry.value, &rec.body, entry.root_dir()) && crate::cargo::is_built_here(&rec.body, &fs_src, entry.root_dir(), &crate_dirs) {
                    hashes.insert("Cargo.toml".into(), stored_h);
                } else if !crate::cargo::may_be_built_here(&entry.value, &rec.body, entry.root_dir()) && crate::cargo::is_built_here(&rec.body, &fs_src, entry.root_dir(), &crate_dirs) {
                    // (exactly as an import rewrites it, without the mark: never recorded so unasked - an imported
                    // crate would be exported rewritten)
                    unmarked = true;
                }
            }
        }
    }
    for (path, hash) in &hashes {
        match stored.remove(path) {
            None => changes.push(FileChange::Added(path.clone())),
            // (a manifest-mode package's package.json differing only where bitx writes - its version, the ranges on
            // the workspace's packages, as a release rewrites them - isn't changed: the release is the version's)
            Some(h) if &h != hash && path == "package.json" && only_release_fields_differ(repo, ignore.root(), root_dirs, &h, on_disk.iter().find(|f| f.relative_path == *path).map(|f| f.abs.as_path()).unwrap_or(std::path::Path::new(""))) => {}
            Some(h) if &h != hash => changes.push(FileChange::Modified(path.clone())),
            Some(_) => {}
        }
    }
    let mut removed: Vec<String> = stored.into_keys().collect();
    removed.sort();
    changes.extend(removed.into_iter().map(FileChange::Removed));
    Ok((on_disk, hashes, changes, unmarked))
}

/// A manifest-mode package's package.json (on disk at `disk`) and the one its version records (`stored`, an object)
/// differ only in what bitx writes on a release: its own `version`, and the ranges it declares on the workspace's
/// packages. Not in a .bitmap workspace (Bit generates a component's package.json there).
fn only_release_fields_differ(repo: &Repository, root: &std::path::Path, root_dirs: &[String], stored: &str, disk: &std::path::Path) -> bool {
    if root.join(crate::workspace::BITMAP).is_file() {
        return false;
    }
    let parse = |b: &[u8]| serde_json::from_slice::<serde_json::Value>(b).ok().filter(|v| v.is_object());
    let Some(mut ours) = std::fs::read(disk).ok().and_then(|b| parse(&b)) else { return false };
    let Some(mut theirs) = repo.load(stored).ok().flatten().and_then(|o| parse(&o.body)) else { return false };
    let workspace_packages: std::collections::HashSet<String> = root_dirs
        .iter()
        .filter_map(|d| std::fs::read(root.join(d).join("package.json")).ok().and_then(|b| parse(&b)).and_then(|v| v["name"].as_str().map(String::from)))
        .collect();
    for pj in [&mut ours, &mut theirs] {
        let o = pj.as_object_mut().unwrap();
        o.shift_remove("version");
        for section in ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"] {
            if let Some(deps) = o.get_mut(section).and_then(|d| d.as_object_mut()) {
                for (name, range) in deps.iter_mut() {
                    if workspace_packages.contains(name) {
                        *range = serde_json::Value::Null;
                    }
                }
            }
        }
    }
    // (in order: the order of `exports` / `imports` conditions is how Node and TypeScript resolve, and a reordered
    // file is a changed one - only the release's values are blanked)
    serde_json::to_string(&ours).ok() == serde_json::to_string(&theirs).ok()
}

/// `status --quick` (legacy's `statusMini`): the components whose files differ from their versions, and the new ones
/// (not versioned yet), by file contents only - no dependency, config, scope or API check. A component's files are
/// compared as `status` compares them, so one `status --quick` lists as modified is one `status` lists with file
/// changes. Writes nothing but the file-hash cache.
pub fn quick_status(ws: &Workspace) -> Result<(Vec<ComponentId>, Vec<ComponentId>)> {
    let bitmap = ws.bitmap()?;
    // (as `status`: no scope yet is no scope, one that can't be opened is an error - not every component unmodified)
    let repo = if ws.scope_path.join("objects").is_dir() || ws.scope_path.join("scope.json").is_file() { Some(Repository::open(&ws.scope_path)?) } else { None };
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let cache = if ws.scope_path.is_dir() { StatCache::load(ws.scope_path.join("cache").join("nbit").join("stat-cache")) } else { StatCache::disabled() };
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    // (legacy's workspace.listIds: the entries available on the current lane)
    let found: Vec<(ComponentId, bool, bool)> = bitmap
        .entries
        .par_iter()
        .filter(|e| e.is_available_on_current_lane())
        .map(|e| -> Result<(ComponentId, bool, bool)> {
            let id = e.id();
            if e.version().is_empty() {
                return Ok((id, true, false));
            }
            // (legacy: no version in the scope - nothing to compare with - isn't modified; an object that can't be read
            // is an error, not "unmodified")
            let Some(r) = repo.as_ref() else { return Ok((id, false, false)) };
            let unreadable = |err: anyhow::Error| anyhow::anyhow!("{id}: its objects in the local scope couldn't be read: {err:#}");
            let Some(model) = ModelComponent::load(r, &id).map_err(unreadable)? else { return Ok((id, false, false)) };
            let Some(hash) = model.resolve(e.version()) else { return Ok((id, false, false)) };
            let Some(version) = Version::load(r, &hash).map_err(unreadable)? else { return Ok((id, false, false)) };
            if !ws.root.join(e.root_dir()).is_dir() {
                return Ok((id, false, false));
            }
            let (_, _, changes, _) = compare_files(r, &ignore, &cache, e, &root_dirs, &version)?;
            Ok((id, false, !changes.is_empty()))
        })
        .collect::<Result<_>>()?;
    let _ = cache.save();
    let mut modified: Vec<ComponentId> = found.iter().filter(|(_, _, m)| *m).map(|(id, _, _)| id.clone()).collect();
    let mut new: Vec<ComponentId> = found.iter().filter(|(_, n, _)| *n).map(|(id, _, _)| id.clone()).collect();
    let by_name = |a: &ComponentId, b: &ComponentId| crate::collate::locale_compare(&a.to_string(), &b.to_string());
    modified.sort_by(by_name);
    new.sort_by(by_name);
    Ok((modified, new))
}

/// Legacy's MissingDists (compiler's addMissingDistsIssue, not a blocker): the component's env has a compiler and its
/// package in node_modules has no dist - also when the package isn't linked at all (legacy checks
/// `node_modules/<pkg>/<distDir>` either way). Manifest mode (no legacy counterpart): the repo's package manager links
/// the packages and their own scripts may build them, so only a dist bitx compiled before and that went missing counts.
fn missing_dists(ws: &Workspace, env: &Option<String>, pkg_dir: &std::path::Path, files: &[crate::workspace::files::ComponentFile], manifest: bool) -> bool {
    if pkg_dir.exists() && has_compiled_output(pkg_dir, files) {
        return false;
    }
    if manifest {
        let pkg = pkg_dir.strip_prefix(ws.root.join("node_modules")).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        return pkg_dir.exists() && compiled_before(ws, &pkg);
    }
    // (no env configured: legacy's default, teambit.harmony/node, compiles)
    env.as_deref().is_none_or(|e| crate::compile::env_has_compiler(ws, e))
}

/// Whether bitx's compile record has the package: compiled before, so a missing dist went missing.
fn compiled_before(ws: &Workspace, pkg: &str) -> bool {
    // (read per call: a long-running server's status sees compiles as they happen)
    std::fs::read_to_string(ws.root.join("node_modules").join(".bitx-compile.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .is_some_and(|v| v.get(pkg).is_some())
}

/// The workspace components a component depends on at the version its merged config sets (`deps set`, variants,
/// env - `issues.version_from_config`), as `package@version` (legacy's getDependenciesWithVersionFromConfig with
/// workspace.hasId). In legacy's order (getAllDependencies): dependencies, devDependencies, peers - a `deps set
/// --peer`, an env's or the workspace policy's, which live in the dependency-resolver data, not in the hashed
/// fields - then extension dependencies (`extension_deps`, `id@version`). Each component once.
fn pinned_dependencies(ctx: &WorkspaceContext, extension_deps: &[String], issues: &FsIssues) -> Vec<String> {
    if issues.version_from_config.is_empty() {
        return Vec::new();
    }
    let ordered = &issues.ordered.components;
    // (id, package, version)
    let runtime = ordered.iter().filter(|d| !d.dev && d.peer_range.is_none()).map(|d| (d.id.clone(), d.package_name.clone(), d.version.clone()));
    let dev = ordered.iter().filter(|d| d.dev && d.peer_range.is_none()).map(|d| (d.id.clone(), d.package_name.clone(), d.version.clone()));
    let policy_peers = ordered.iter().filter(|d| d.peer_range.is_some()).map(|d| (d.id.clone(), d.package_name.clone(), d.version.clone()));
    let peers = issues.env_peer_components.iter().map(|e| (e.0.clone(), e.3.clone(), e.1.clone()));
    let extensions = extension_deps.iter().map(|d| {
        let (id, v) = ctx.parse_id(d);
        let pkg = crate::deps::detect::component_package_name(&id);
        (id, pkg, v.unwrap_or_default())
    });
    let mut seen: Vec<ComponentId> = Vec::new();
    let mut out = Vec::new();
    for (id, pkg, v) in runtime.chain(dev).chain(policy_peers).chain(peers).chain(extensions) {
        if seen.contains(&id) {
            continue;
        }
        seen.push(id.clone());
        if ctx.components.contains_key(&id) && issues.version_from_config.contains(&pkg) {
            out.push(if v.is_empty() { pkg } else { format!("{pkg}@{v}") });
        }
    }
    out
}

/// Legacy's description and solution of its issue classes (@teambit/component-issues), as its status --json prints
/// them; None for the issues bitx alone reports.
pub fn legacy_issue_text(t: &str) -> Option<(&'static str, &'static str)> {
    Some(match t {
        "MissingPackagesDependenciesOnFs" => ("missing packages or links from node_modules to the source", "run \"bit install --add-missing-deps\" to fix both issues"),
        "MissingManuallyConfiguredPackages" => ("missing packages that were manually set", "run \"bit install\""),
        "UntrackedDependencies" => ("untracked file dependencies", "use \"bit add <file>\" to track untracked files as components"),
        "ResolveErrors" => ("error found while resolving the file dependencies", "see the log for the full error"),
        "RelativeComponentsAuthored" => ("components with relative import statements found", "replace to module paths or use \"bit link --rewire\" to replace"),
        "ParseErrors" => ("error found while parsing the file", "edit the file and fix the parsing error"),
        "MissingDists" => ("missing dists", "run \"bit compile\""),
        "MissingDependenciesOnFs" => ("non-existing dependency files", "make sure all files exists on your workspace"),
        "ImportNonMainFiles" => ("importing non-main files", "the dependency should expose its API from the main file"),
        "MultipleEnvs" => ("multiple envs", "set the desired env by running \"bit env set <component> <env>\", if it doesn't work, run \"bit aspect unset <component> <unwanted-env-id>\". to keep troubleshooting run \"bit aspect list <component-id>\""),
        "MissingLinksFromNodeModulesToSrc" => ("missing links from node_modules to source", "run \"bit link\""),
        "CircularDependencies" => ("circular dependencies", "run `bit deps circular` to get the component-ids participating in the circular"),
        "DuplicateComponentAndPackage" => ("tracked component added as a package", "either remove the package from the workspace.jsonc (bit uninstall) or remove the component (bit remove)"),
        "MergeConfigHasConflict" => ("merge-conflict file has unresolved conflicts", "edit the merge-conflict file in the workspace root and resolve the conflicts"),
        "NonLoadedEnv" => ("failed loading env", "run \"bit install\""),
        "ExternalEnvWithoutVersion" => ("failed loading env - external env without a version", "run \"bit env set <component> <env>\": it pins the env at its latest version (or name one: <env>@<version>)"),
        "RemovedDependencies" | "RemovedEnv" | "DeprecatedDependencies" | "PinnedDependencies" | "SelfReference" => issue_text(t),
        "ImportFromDirectory" => ("relative import from a directory", "change the import statement to a specific file"),
        _ => return None,
    })
}

/// bitx's description and solution of an issue (status's text); legacy's own text is [`legacy_issue_text`].
pub fn issue_text(t: &str) -> (&'static str, &'static str) {
    match t {
        "MissingPackagesDependenciesOnFs" => ("missing packages or links from node_modules to the source", "run \"bit install\" to fix both issues. if it's an external package, make sure it's added as a package dependency"),
        "ImportedCrateRewriteUnmarked" => ("a crate without bitx's import mark (a legacy command wrote .bitmap back) has its Cargo.toml exactly as an import rewrites its version's: tagged or snapped so, the rewritten Cargo.toml would be exported", "import it again with bitx (bitx import <id> --override) to restore the mark; if the change is your own (a crate moved in its repository), go on with --ignore-issues ImportedCrateRewriteUnmarked"),
        "MissingManuallyConfiguredPackages" => ("missing packages that were manually set", "run \"bit install\""),
        "RelativeComponentsAuthored" => ("components with relative import statements found", "replace to module paths or use \"bit link --rewire\" to replace"),
        "UndeclaredDependencies" => ("imports of workspace components the manifest doesn't declare", "add them to the component's manifest (pyproject.toml dependencies, a pom.xml <dependency>, Gradle's project(...)): it works in the workspace and breaks wherever the component is installed on its own"),
        "SelfReference" => ("a component has an import statement that points to itself", "edit the file and change the import statement to a relative path"),
        "PinnedDependencies" => ("dependencies on workspace components with a version set by config (\"bit deps set\", variants or env), not the workspace version", crate::cmds!("to use the workspace version, remove the version from the config, e.g. \"{BIT} deps unset <component> <package>\"")),
        "DeprecatedDependencies" => ("dependencies used in the code were deprecated", "replace them with alternative dependencies. or remove them if not needed anymore"),
        "MergeConfigHasConflict" => ("components with conflicts in the merged config", "resolve the conflicts in the merge-conflict file at the workspace root, then snap"),
        "NonLoadedEnv" => ("failed loading env", "run \"bit install\""),
        "MissingDists" => ("missing dists", "run \"bit compile\""),
        "NewerCoreEnv" => ("recorded with a newer core env than this bitx's - built with this bitx's own", "upgrade bitx to build it with the env it recorded"),
        "MissingLinksFromNodeModulesToSrc" => ("missing links from node_modules to the source", "run \"bit link\" to build missing links"),
        "CircularDependencies" => ("circular dependencies", "run `bit deps circular` to get the component-ids participating in the circular"),
        "RemovedDependencies" => ("dependencies used in the code were deleted", "if the dependencies are no longer needed, remove them from the code. otherwise, to get it installed from main run \"bit install <missing dep>\". to undo the delete, run \"bit recover\""),
        "RemovedEnv" => ("the env of this component is deleted", "use \"bit env set/replace\" to set a new env or a different version of this env. to undo the delete, run \"bit recover\""),
        "MultipleEnvs" => ("multiple envs", "set the desired env by running \"bit env set <component> <env>\", if it doesn't work, run \"bit aspect unset <component> <unwanted-env-id>\""),
        "MainFileRemoved" => ("the main file was removed", "restore the file, or set another main file in .bitmap"),
        // the rest as legacy describes them (an issue printed as just "issue" says nothing)
        _ => legacy_issue_text(t).unwrap_or(("issue", "")),
    }
}
