//! A Bit workspace on disk (compat mode): `.bitmap`, `workspace.jsonc`, and the local scope.

pub mod bitmap;
pub mod files;
pub mod gone;
pub mod init;
pub mod jsonc;
pub mod manifest;
pub mod manifest_deps;
pub mod manifest_version;
pub mod stat_cache;
pub mod tag_manifests;

use std::path::{Path, PathBuf};
use crate::program::BIT;

use anyhow::{bail, Context, Result};

pub use bitmap::{BitMap, BitMapEntry};

pub const BITMAP: &str = ".bitmap";
pub const WORKSPACE_JSONC: &str = "workspace.jsonc";

pub struct Workspace {
    pub root: PathBuf,
    pub scope_path: PathBuf,
    /// The directory the caller works in when it isn't the process's current directory (a server serving this
    /// workspace, several workspaces in one process): what the remotes and the caller's relative paths resolve
    /// against. `None`: the process's current directory, as the CLI always had it. See [`Workspace::for_caller_in`].
    pub(crate) caller_dir: Option<PathBuf>,
}

/// What [`Workspace::peek`] finds.
pub struct Peek {
    pub root: PathBuf,
    /// no `.bitmap`: components from the package manifests
    pub manifest_mode: bool,
    /// `scope/name` when the workspace is on a lane (not main)
    pub lane: Option<String>,
}

impl Workspace {
    /// Walk up from `start` to the nearest directory holding `workspace.jsonc` or `.bitmap`.
    pub fn find(start: &Path) -> Result<Self> {
        let mut dir = Some(start);
        while let Some(d) = dir {
            if d.join(WORKSPACE_JSONC).is_file() || d.join(BITMAP).is_file() {
                let scope_path = scope_path_for(d);
                // a child worktree whose state or shared scope is gone isn't rebuilt as a fresh scope: it can't be
                // used without its parent's (crate::worktree)
                if crate::worktree::is_child(d) && !d.join(".bit").is_dir() {
                    let m = crate::worktree::Marker::read(d)?.context("reading the worktree marker")?;
                    let shared = crate::worktree::shared_scope(&m.state_dir);
                    if !m.state_dir.join(crate::worktree::COMMONDIR).is_file() || !shared.join("objects").is_dir() {
                        bail!(
                            "{} is a child worktree of {}, whose scope is gone ({}): it can't be used on its own. its files are as they were; copy what you need into a workspace",
                            d.display(),
                            m.parent.display(),
                            m.state_dir.display()
                        );
                    }
                    return Ok(Self { root: d.to_path_buf(), scope_path, caller_dir: None });
                }
                // a deleted local scope (.bit, .git/bit) is rebuilt by any command (legacy)
                if !scope_path.exists() {
                    init::ensure_scope(d, &scope_path)?;
                }
                // legacy's pathHasScope: a scope.json without its objects isn't a scope (`bitx init` fixes it)
                if scope_path.join("scope.json").is_file() && !scope_path.join("objects").is_dir() {
                    bail!("scope not found at {}\nplease run \"{BIT} init\" to re-initialize the local-scope", d.display());
                }
                return Ok(Self { root: d.to_path_buf(), scope_path, caller_dir: None });
            }
            dir = d.parent();
        }
        bail!("{}", not_a_workspace(start))
    }

    /// Where the local scope's objects and shared pointers (`index.json`, `refs/`, `scope.json`) are: the local scope
    /// itself, except in a child worktree (the parent's scope: crate::worktree).
    pub fn shared_scope(&self) -> PathBuf {
        crate::worktree::shared_scope(&self.scope_path)
    }

    /// Whether the local scope holds a scope yet (its objects or its `scope.json`).
    pub fn has_scope(&self) -> bool {
        let s = self.shared_scope();
        s.join("objects").is_dir() || s.join("scope.json").is_file()
    }

    /// This workspace, served for a caller working in `dir` (the capabilities' host directory): the remotes and the
    /// caller's relative paths resolve against `dir`, never the process's current directory.
    pub fn for_caller_in(mut self, dir: &Path) -> Self {
        self.caller_dir = Some(dir.to_path_buf());
        self
    }

    /// The directory the caller works in: the one [`Workspace::for_caller_in`] set, else the process's current
    /// directory (the CLI).
    pub fn caller_dir(&self) -> Option<PathBuf> {
        self.caller_dir.clone().or_else(|| std::env::current_dir().ok())
    }

    /// The remotes as they apply to this workspace's caller: [`crate::remote::Remote::new_at`] the caller's directory
    /// (else the process's current directory, as [`crate::remote::Remote::new`]).
    pub fn remote(&self) -> crate::remote::Remote {
        match &self.caller_dir {
            Some(d) => crate::remote::Remote::new_at(d),
            None => crate::remote::Remote::new(),
        }
    }

    /// The workspace around `start`, found as [`Workspace::find`] does but read-only and cheap (for `bitx --help`):
    /// nothing is created or repaired, no config is parsed, and the lane comes from `.bitmap`'s `_bit_lane` alone
    /// (manifest mode: the scope's local lane state). `None` outside a workspace.
    pub fn peek(start: &Path) -> Option<Peek> {
        let root = start.ancestors().find(|d| d.join(WORKSPACE_JSONC).is_file() || d.join(BITMAP).is_file())?;
        let manifest_mode = !root.join(BITMAP).exists();
        let lane = if manifest_mode {
            manifest::current_lane(&scope_path_for(root))
        } else {
            std::fs::read_to_string(root.join(BITMAP)).ok().and_then(|s| BitMap::peek_lane(&s))
        };
        Some(Peek { root: root.to_path_buf(), manifest_mode, lane })
    }

    /// A repository that isn't a Bit workspace yet but declares packages (what `bitx init` would discover): the
    /// manifest-mode workspace `init` would make of it, read-only - its local scope at `scope_dir` (outside the
    /// repository, created), so nothing is written into the repository. Its root is the git repository's top when
    /// that declares a monorepo, else the nearest directory up from `start` with packages. `None` without packages.
    pub fn unmanaged(start: &Path, scope_dir: &Path) -> Result<Option<Self>> {
        let Some(root) = Self::unmanaged_root(start) else { return Ok(None) };
        init::ensure_scope(&root, scope_dir)?;
        Ok(Some(Self { root, scope_path: scope_dir.to_path_buf(), caller_dir: None }))
    }

    /// Where [`Workspace::unmanaged`] roots: see there. `None` outside a repository with packages.
    pub fn unmanaged_root(start: &Path) -> Option<PathBuf> {
        let top = start.ancestors().position(|d| d.join(".git").exists());
        let dirs: Vec<&Path> = start.ancestors().take(top.map_or(1, |t| t + 1)).collect();
        if let Some(git_top) = top.map(|_| *dirs.last().unwrap()).filter(|d| manifest::declares_workspace(d)) {
            return manifest::discover(git_top, None).ok().filter(|d| !d.is_empty()).map(|_| git_top.to_path_buf());
        }
        dirs.into_iter().find(|d| manifest::discover(d, None).is_ok_and(|v| !v.is_empty())).map(Path::to_path_buf)
    }

    /// (see `reads_component_package_json`)
    pub fn component_package_json_setting(config: Option<&serde_json::Value>) -> bool {
        component_package_json_enabled(config)
    }

    /// No `.bitmap`: components come from the manifests, versions from `bit.lock` (see `manifest`).
    pub fn is_manifest_mode(&self) -> bool {
        !self.root.join(BITMAP).exists()
    }

    /// Components' own package.json files say their dependencies: always in manifest mode; in a .bitmap workspace
    /// when `teambit.workspace/workspace.componentPackageJson` is true (off by default: a package.json legacy ignored
    /// keeps being ignored)
    pub fn reads_component_package_json(&self) -> bool {
        self.is_manifest_mode() || self.config().ok().flatten().is_some_and(|c| component_package_json_enabled(Some(&c)))
    }

    pub fn bitmap(&self) -> Result<BitMap> {
        let bitmap = if self.is_manifest_mode() {
            let config = self.config()?;
            let default_scope = self.default_scope()?.unwrap_or_else(|| "my-scope".into());
            let mut bitmap = manifest::synthesize(&self.root, &self.scope_path, &default_scope, config.as_ref())?;
            // a command that only reads bit.lock: its released soft tags are the current versions here, in memory -
            // bit.lock isn't rewritten for them (crate::read_only::settle_in_memory)
            if crate::read_only::settles_in_memory() && self.has_scope() {
                if let Ok(repo) = crate::repo::Repository::open(&self.scope_path) {
                    crate::snap::settle_in(&self.root, &mut bitmap, &repo);
                }
            }
            bitmap
        } else {
            let mut bitmap = BitMap::load(&self.root.join(BITMAP))?;
            // a crate's, a Python project's, a Java module's component never versioned, configuring no env (nor its
            // component.json, nor a variant aimed at it): its core env (as manifest discovery implies it; left out
            // again when written: bitmap_files)
            let ws_config = self.config().ok().flatten();
            for e in bitmap.entries.iter_mut() {
                let new = e.version().is_empty() && e.scope().is_empty() && !crate::core_envs::is_env_component(&e.id());
                if !new || e.config().is_some_and(|c| c.contains_key(crate::fs_version::ENVS_ASPECT)) {
                    continue;
                }
                // (an npm package has no core env: known before reading its component.json and the variants)
                let implied = crate::core_envs::implied_env_config(&self.root, &self.root.join(e.root_dir()), true);
                if implied.is_empty() || crate::core_envs::env_configured_elsewhere(&self.root, ws_config.as_ref(), &e.id(), e.root_dir()) {
                    continue;
                }
                let Some(v) = e.value.as_object_mut() else { continue };
                let Some(c) = v.entry("config").or_insert_with(|| serde_json::json!({})).as_object_mut() else { continue };
                for (k, mut val) in implied {
                    if let Some(m) = val.as_object_mut() {
                        m.shift_remove("__env");
                    }
                    c.entry(k).or_insert(val);
                }
            }
            bitmap
        };
        // package names the components configure (their own config, else the workspace variants), for
        // everything that names their packages
        let ws_config = self.config().ok().flatten();
        // legacy fails to load a workspace whose defaultScope isn't a valid scope name (InvalidScopeName)
        if let Some(ds) = ws_config.as_ref().and_then(|c| c["teambit.workspace/workspace"]["defaultScope"].as_str()) {
            if !ds.is_empty() {
                crate::models::ensure_valid_scope_name(ds)?;
            }
        }
        let names = bitmap
            .entries
            .iter()
            .filter_map(|e| {
                let id = e.id();
                let own = e.config().and_then(|c| c.iter().find(|(k, _)| k.split('@').next() == Some("teambit.pkg/pkg")).map(|(_, v)| v.clone()));
                let cfg = own.or_else(|| crate::fs_version::variant_aspect_config(ws_config.as_ref()?, &id, e.root_dir(), "teambit.pkg/pkg"))?;
                Some((id.clone(), crate::deps::detect::configured_package_name(&id, &cfg)?))
            })
            .collect();
        crate::deps::detect::set_configured_package_names(names);
        Ok(bitmap)
    }

    /// The files that persist `bitmap`: `.bitmap` in compat mode, `bit.lock` (+ local lane state) in
    /// manifest mode.
    pub fn bitmap_files(&self, bitmap: &BitMap) -> Result<Vec<(PathBuf, String)>> {
        if self.is_manifest_mode() {
            return manifest::persist(&self.root, &self.scope_path, bitmap, self.config()?.as_ref());
        }
        // the core envs bitmap() implied: not written (what a component configures itself is). Only a component never
        // versioned has one implied: a versioned one configuring its core env (`bitx env set`, back from another env)
        // configures it itself, and keeps it - else it would read its recorded env again
        let mut bitmap = bitmap.clone();
        for e in bitmap.entries.iter_mut() {
            let new = e.version().is_empty() && e.scope().is_empty() && !crate::core_envs::is_env_component(&e.id());
            if !new {
                continue;
            }
            let implied = crate::core_envs::implied_env_config(&self.root, &self.root.join(e.root_dir()), true);
            let Some(v) = e.value.as_object_mut() else { continue };
            let Some(c) = v.get_mut("config").and_then(|c| c.as_object_mut()) else { continue };
            let is_implied = implied.iter().all(|(k, val)| {
                let mut val = val.clone();
                if let Some(m) = val.as_object_mut() {
                    m.shift_remove("__env");
                }
                c.get(k) == Some(&val)
            });
            if implied.is_empty() || !is_implied {
                continue;
            }
            for (k, _) in &implied {
                c.shift_remove(k);
            }
            if c.is_empty() {
                v.shift_remove("config");
            }
        }
        Ok(vec![(self.root.join(BITMAP), bitmap.to_string()?)])
    }

    /// Write `bitmap` outside a transaction (not in read-only mode: crate::read_only).
    pub fn write_bitmap(&self, bitmap: &BitMap) -> Result<()> {
        if crate::read_only::on() {
            return Ok(());
        }
        // (under the scope's write lock, merged with what another bitx command wrote since this one read it, as a
        // transaction's commit does: crate::scope_write. The files are worked out before the lock is taken: nothing
        // that may run in parallel happens under it)
        let files = self.bitmap_files(bitmap)?;
        crate::scope_write::test_barrier();
        let _writing = crate::scope_write::lock(&self.scope_path)?;
        let bitmap_path = self.root.join(BITMAP);
        for (path, content) in files {
            if crate::scope_write::enabled() {
                // (`.bitmap`'s base: the text this bitmap was loaded from, not whatever this process read first)
                let read = bitmap.loaded_from.as_deref().filter(|_| path == bitmap_path).map(str::as_bytes);
                crate::scope_write::write_pointer_file(&self.scope_path, &path, content.as_bytes(), read)?;
                continue;
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, content)?;
        }
        Ok(())
    }

    pub fn config(&self) -> Result<Option<serde_json::Value>> {
        let path = self.root.join(WORKSPACE_JSONC);
        match std::fs::read_to_string(&path) {
            Ok(s) => {
                if s.lines().any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> ")) {
                    bail!("{} has conflict markers (left by a merge): resolve them, then rerun", path.display());
                }
                let v = jsonc::parse(&s).with_context(|| format!("parsing {}", path.display()))?;
                if !self.is_manifest_mode() {
                    check_aspect_keys(&v)?;
                }
                Ok(Some(v))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// `teambit.workspace/workspace.defaultScope`
    pub fn default_scope(&self) -> Result<Option<String>> {
        Ok(self
            .config()?
            .and_then(|c| c["teambit.workspace/workspace"]["defaultScope"].as_str().map(String::from)))
    }

    /// The scope a command that isn't given one works in (the lane a CI run names after its branch, the scopes its
    /// token needs): the workspace's defaultScope when the user set one; when it's missing or `bitx init`'s
    /// placeholder, the one scope every component in `.bitmap` is in. None when neither says (no defaultScope and no
    /// component with a scope); an error when the components are in several scopes and no defaultScope picks one.
    /// (The remotes that name a scope are the caller's directory's: see [`Workspace::for_caller_in`].)
    pub fn work_scope(&self) -> Result<Option<WorkScope>> {
        if let Some(d) = &self.caller_dir {
            return self.work_scope_at(d);
        }
        let remotes = (crate::file_remote::remotes(), crate::file_remote::http_remotes());
        self.work_scope_with(&remotes)
    }

    /// [`Workspace::work_scope`], with the remotes that apply at `dir` (the directory the caller works in).
    pub fn work_scope_at(&self, dir: &Path) -> Result<Option<WorkScope>> {
        let remotes = (crate::file_remote::remotes_at(dir), crate::file_remote::http_remotes_at(dir));
        self.work_scope_with(&remotes)
    }

    fn work_scope_with(&self, (files, servers): &(std::collections::HashMap<String, PathBuf>, std::collections::HashMap<String, String>)) -> Result<Option<WorkScope>> {
        let configured = self.default_scope()?;
        let remote = |s: &str| files.contains_key(s) || servers.contains_key(s);
        let bitmap = self.bitmap()?;
        let scopes = bitmap.entries.iter().filter(|e| !e.is_workspace_root()).map(|e| if e.scope().is_empty() { e.default_scope() } else { e.scope() });
        resolve_work_scope(configured.as_deref(), scopes, &remote)
    }
}

/// The scope [`Workspace::work_scope`] picked, and where from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkScope {
    /// workspace.jsonc's defaultScope
    Configured(String),
    /// the scope of every component in `.bitmap`; `configured` is the defaultScope workspace.jsonc has instead (bitx
    /// init's placeholder), None when it has none
    FromBitmap { scope: String, configured: Option<String> },
}

impl WorkScope {
    pub fn scope(&self) -> &str {
        match self {
            WorkScope::Configured(s) | WorkScope::FromBitmap { scope: s, .. } => s,
        }
    }

    /// What to tell the user when the scope didn't come from workspace.jsonc.
    pub fn note(&self) -> Option<String> {
        let what = match self {
            WorkScope::Configured(_) => return None,
            WorkScope::FromBitmap { configured: Some(c), .. } => format!("workspace.jsonc's defaultScope \"{c}\" is a placeholder"),
            WorkScope::FromBitmap { configured: None, .. } => "workspace.jsonc has no defaultScope".to_string(),
        };
        Some(format!("{what}: using {}, the scope of every component in .bitmap (set defaultScope to choose another)", self.scope()))
    }
}

/// [`Workspace::work_scope`]'s choice from the configured defaultScope, the components' scopes (`""` for a new
/// component with no scope of its own) and which scopes the workspace has as its own remotes. The placeholder counts
/// as set when it's one of those remotes (a local scope really named so).
fn resolve_work_scope<'a>(configured: Option<&str>, scopes: impl Iterator<Item = &'a str>, remote: &dyn Fn(&str) -> bool) -> Result<Option<WorkScope>> {
    let configured = configured.filter(|s| !s.is_empty());
    let placeholder = crate::package_naming::IMPLICIT_DEFAULT_SCOPE;
    if let Some(s) = configured.filter(|s| *s != placeholder || remote(s)) {
        return Ok(Some(WorkScope::Configured(s.to_string())));
    }
    // (a component whose own defaultScope is the placeholder is in no real scope either)
    let found: std::collections::BTreeSet<&str> = scopes.filter(|s| !s.is_empty() && *s != placeholder).collect();
    let mut it = found.iter();
    match (it.next(), it.next()) {
        (None, _) => Ok(configured.map(|s| WorkScope::Configured(s.to_string()))),
        (Some(s), None) => Ok(Some(WorkScope::FromBitmap { scope: s.to_string(), configured: configured.map(String::from) })),
        (Some(_), Some(_)) => {
            let list = found.iter().copied().collect::<Vec<_>>().join(", ");
            let what = match configured {
                Some(c) => format!("workspace.jsonc's defaultScope \"{c}\" is a placeholder"),
                None => "workspace.jsonc has no defaultScope".to_string(),
            };
            bail!("{what}, and the components in .bitmap are in several scopes ({list}): set defaultScope in workspace.jsonc to the scope to use")
        }
    }
}

/// legacy's load-bit (getVersionFromBitMapIds): every root key of a .bitmap workspace's workspace.jsonc is an aspect's
/// component id (`scope/name`, `$schema` aside) - any other key fails every command, as it does in legacy.
fn check_aspect_keys(config: &serde_json::Value) -> Result<()> {
    for key in config.as_object().into_iter().flatten().map(|(k, _)| k) {
        if !key.starts_with('$') && !key.split('@').next().unwrap_or(key).contains('/') {
            bail!("unable to parse the component-id \"{key}\" from the workspace.jsonc file, make sure this is a component id");
        }
    }
    Ok(())
}

/// Why a command that needs a workspace can't run from `start`, and what to do - the same detection as `bitx --help`'s
/// flows: a repository with packages gets `init` (and `impact`, which needs no init), anywhere else `init` or `clone`.
pub fn not_a_workspace(start: &Path) -> String {
    match Workspace::unmanaged_root(start) {
        Some(root) => {
            let manifest = crate::toolchain::root_manifest(&root);
            format!("This repo isn't a Bit workspace yet: run `{BIT} init` (keeps your {manifest}). To see what your changes break first: `{BIT} impact`.")
        }
        None => crate::cmds!("No Bit workspace here: `{BIT} init` to start one, or `{BIT} clone <workspace|component|scope|org>`.").to_string(),
    }
}

/// Same rule as Bit's `Consumer._getScopePath`: `.bit` if it exists, else `.git/bit` when `.git` is a
/// real directory, else `.bit`. A child worktree's folder (a `.bitx-worktree` marker, no `.bit`): the state dir the
/// marker names (crate::worktree).
pub fn scope_path_for(root: &Path) -> PathBuf {
    let dot_bit = root.join(".bit");
    if dot_bit.is_dir() {
        return dot_bit;
    }
    if let Some(state) = crate::worktree::marked_state_dir(root) {
        return state;
    }
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return dot_git.join("bit");
    }
    dot_bit
}

/// `teambit.workspace/workspace.componentPackageJson`: a .bitmap workspace reading its components' package.json files
pub fn component_package_json_enabled(config: Option<&serde_json::Value>) -> bool {
    config.is_some_and(|c| c["teambit.workspace/workspace"]["componentPackageJson"] == true)
}

/// A .bitmap workspace's root package.json as legacy's workspace policy has it (the workspace aspect's root policy,
/// `getWorkspacePolicyFromPackageJson`): (dependencies, peerDependencies) - devDependencies, then dependencies over
/// them, as runtime ones. Legacy merges it over workspace.jsonc's policy (`mergeWorkspacePolices`: the later policy
/// wins, per package and lifecycle), so a package both name gets the package.json's range. Ranges only: `workspace:`,
/// `link:` and `file:` specs aren't packages to install. Empty in manifest mode (no .bitmap), whose root package.json is
/// the repo's own.
pub fn root_package_json_policy(root: &Path) -> (std::collections::BTreeMap<String, String>, std::collections::BTreeMap<String, String>) {
    let (mut deps, mut peers) = (std::collections::BTreeMap::new(), std::collections::BTreeMap::new());
    if !root.join(BITMAP).exists() {
        return (deps, peers);
    }
    let Some(pj) = std::fs::read_to_string(root.join("package.json")).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) else { return (deps, peers) };
    for key in ["devDependencies", "dependencies", "peerDependencies"] {
        for (name, range) in pj[key].as_object().into_iter().flatten() {
            let Some(r) = range.as_str().map(str::trim).filter(|r| !r.is_empty()) else { continue };
            if ["workspace:", "link:", "file:"].iter().any(|p| r.starts_with(p)) {
                continue;
            }
            let out = if key == "peerDependencies" { &mut peers } else { &mut deps };
            out.insert(name.clone(), r.to_string());
        }
    }
    (deps, peers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(configured: Option<&str>, scopes: &[&str], remotes: &[&str]) -> Result<Option<WorkScope>> {
        resolve_work_scope(configured, scopes.iter().copied(), &|s| remotes.contains(&s))
    }

    #[test]
    fn work_scope_is_the_configured_default_scope() {
        assert_eq!(pick(Some("org.a"), &["org.b"], &[]).unwrap(), Some(WorkScope::Configured("org.a".into())));
    }

    #[test]
    fn work_scope_from_bitmap_when_the_default_scope_is_the_placeholder_or_missing() {
        let got = pick(Some("my-scope"), &["org.a", "org.a", ""], &[]).unwrap().unwrap();
        assert_eq!(got, WorkScope::FromBitmap { scope: "org.a".into(), configured: Some("my-scope".into()) });
        assert!(got.note().unwrap().contains("\"my-scope\" is a placeholder: using org.a"), "{:?}", got.note());
        let got = pick(None, &["org.a", "my-scope"], &[]).unwrap().unwrap();
        assert_eq!(got, WorkScope::FromBitmap { scope: "org.a".into(), configured: None });
        assert!(got.note().unwrap().starts_with("workspace.jsonc has no defaultScope: using org.a"));
    }

    #[test]
    fn work_scope_keeps_the_placeholder_when_it_is_a_remote_or_nothing_else_says() {
        assert_eq!(pick(Some("my-scope"), &["org.a"], &["my-scope"]).unwrap(), Some(WorkScope::Configured("my-scope".into())));
        assert_eq!(pick(Some("my-scope"), &["", "my-scope"], &[]).unwrap(), Some(WorkScope::Configured("my-scope".into())));
        assert_eq!(pick(None, &[], &[]).unwrap(), None);
    }

    #[test]
    fn work_scope_refuses_several_scopes() {
        let e = pick(Some("my-scope"), &["org.a", "org.b"], &[]).unwrap_err().to_string();
        assert!(e.contains("several scopes (org.a, org.b)") && e.contains("set defaultScope"), "{e}");
    }
}
