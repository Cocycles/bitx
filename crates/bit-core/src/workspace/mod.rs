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

use std::path::{Path, PathBuf};
use crate::program::BIT;

use anyhow::{bail, Context, Result};

pub use bitmap::{BitMap, BitMapEntry};

pub const BITMAP: &str = ".bitmap";
pub const WORKSPACE_JSONC: &str = "workspace.jsonc";

pub struct Workspace {
    pub root: PathBuf,
    pub scope_path: PathBuf,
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
                // a deleted local scope (.bit, .git/bit) is rebuilt by any command (legacy)
                if !scope_path.exists() {
                    init::ensure_scope(d, &scope_path)?;
                }
                // legacy's pathHasScope: a scope.json without its objects isn't a scope (`bitx init` fixes it)
                if scope_path.join("scope.json").is_file() && !scope_path.join("objects").is_dir() {
                    bail!("scope not found at {}\nplease run \"{BIT} init\" to re-initialize the local-scope", d.display());
                }
                return Ok(Self { root: d.to_path_buf(), scope_path });
            }
            dir = d.parent();
        }
        bail!("{}", not_a_workspace(start))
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
        Ok(Some(Self { root, scope_path: scope_dir.to_path_buf() }))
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
            manifest::synthesize(&self.root, &self.scope_path, &default_scope, config.as_ref())?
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
                if crate::core_envs::env_configured_elsewhere(&self.root, ws_config.as_ref(), &e.id(), e.root_dir()) {
                    continue;
                }
                let implied = crate::core_envs::implied_env_config(&self.root, &self.root.join(e.root_dir()), true);
                if implied.is_empty() {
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
        // the core envs bitmap() implied: not written (what a component configures itself is)
        let mut bitmap = bitmap.clone();
        for e in bitmap.entries.iter_mut() {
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
        for (path, content) in self.bitmap_files(bitmap)? {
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
/// real directory, else `.bit`.
pub fn scope_path_for(root: &Path) -> PathBuf {
    let dot_bit = root.join(".bit");
    if dot_bit.is_dir() {
        return dot_bit;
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
