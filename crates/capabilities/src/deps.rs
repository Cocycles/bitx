//! `cocycles.deps`: the components' dependencies (their policy, usage, history) and the install engine.

use crate::units::Workspace;
use bit_core::remote::Remote;
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// The dependencies of the workspace's components: what they use, what sets it, and changing that policy.
pub struct Deps {
    workspace: Arc<Workspace>,
}

/// Which dependency field.
#[derive(Deserialize, JsonSchema, Default, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Lifecycle {
    #[default]
    Runtime,
    Dev,
    Peer,
}

impl From<Lifecycle> for bit_core::deps_cmd::Lifecycle {
    fn from(l: Lifecycle) -> Self {
        match l {
            Lifecycle::Runtime => bit_core::deps_cmd::Lifecycle::Runtime,
            Lifecycle::Dev => bit_core::deps_cmd::Lifecycle::Dev,
            Lifecycle::Peer => bit_core::deps_cmd::Lifecycle::Peer,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetInput {
    /// a workspace component (id, name or pattern)
    pub component: String,
    /// the dependencies its last snap recorded, instead of the workspace's current ones
    #[serde(default)]
    pub scope: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct DepGraph {
    /// the component, `scope/name@version`
    pub root: String,
    /// every component it depends on, directly or not, nearest first
    pub dependencies: Vec<ComponentDep>,
}

#[derive(Serialize, JsonSchema)]
pub struct ComponentDep {
    /// `scope/name@version`
    pub id: String,
    /// 1: a direct dependency
    pub depth: usize,
    /// the dependent it's reached through on the shortest path
    pub parent: String,
    /// `prod`, `dev` or `peer`
    pub kind: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlameInput {
    pub component: String,
    /// a package name, or a component's id or package name
    pub dependency: String,
}

/// A snap or tag where the dependency's version changed.
#[derive(Serialize, JsonSchema)]
pub struct BlameRow {
    pub snap: String,
    pub tag: Option<String>,
    pub author: String,
    /// milliseconds since the epoch
    pub date_ms: Option<u64>,
    pub message: String,
    /// the dependency's version from this snap on
    pub version: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsageInput {
    /// a package or component name (a trailing `*` matches a prefix)
    pub dependency: String,
}

#[derive(Serialize, JsonSchema)]
pub struct Usage {
    pub component: String,
    pub dependency: String,
    pub version: String,
    /// `runtime`, `dev` or `peer`
    pub lifecycle: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetInput {
    /// the components (pattern)
    pub pattern: String,
    /// `name` or `name@range` (no range: the registry's latest)
    pub packages: Vec<String>,
    #[serde(default)]
    pub lifecycle: Lifecycle,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct SetResult {
    pub components: Vec<String>,
    pub packages: Vec<Package>,
}

#[derive(Serialize, JsonSchema)]
pub struct Package {
    pub name: String,
    pub version: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveInput {
    pub pattern: String,
    /// package names
    pub packages: Vec<String>,
    #[serde(default)]
    pub lifecycle: Lifecycle,
}

#[derive(Serialize, JsonSchema)]
pub struct Removed {
    pub component: String,
    /// `name@version`
    pub removed: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatternInput {
    pub pattern: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PeerInput {
    /// a workspace component
    pub component: String,
    /// the peer range dependents get (default: its current version's)
    #[serde(default)]
    pub range: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct FixInput {
    /// the components (pattern); absent: all
    pub pattern: Option<String>,
    /// report only, write nothing
    pub dry_run: bool,
    /// also remove dependencies nothing imports
    pub prune: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Fixed {
    /// the component's root dir
    pub dir: String,
    /// each change to its package.json, signed (`+ name range`, `− name`, `~ name a → b`)
    pub changes: Vec<String>,
    /// runtime dependencies nothing imports, kept (no `prune`)
    pub unused: Vec<String>,
    /// regular dependencies its env expects as peers, kept
    pub peer_expected: Vec<String>,
    /// its env, when that isn't installed (its peer rules weren't applied)
    pub env_missing: Option<String>,
    /// no dependency fields: Bit manages them, nothing to fix
    pub bit_managed: bool,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct WriteInput {
    /// write to the root package.json instead of workspace.jsonc
    pub to_package_json: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhyInput {
    /// an installed package's name
    pub package: String,
}

#[derive(Serialize, JsonSchema)]
pub struct Why {
    pub name: String,
    pub versions: Vec<WhyVersion>,
    /// the workspace's one version, when it's a peer (or @types)
    pub peer: Option<String>,
    /// who asks for a range the workspace's version is outside of
    pub conflicts: Vec<WhyConflict>,
}

#[derive(Serialize, JsonSchema)]
pub struct WhyVersion {
    pub version: String,
    /// its installed copies (several when peers differ)
    pub ids: Vec<String>,
    pub at_root: bool,
    /// packages that depend on it directly
    pub dependents: usize,
    pub components: Vec<WhyComponent>,
}

#[derive(Serialize, JsonSchema)]
pub struct WhyComponent {
    pub component: String,
    /// the shortest chain of packages from the component to it (empty: directly)
    pub via: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct WhyConflict {
    pub who: String,
    pub range: String,
}

fn ids<T: ToString>(v: &[T]) -> Vec<String> {
    v.iter().map(ToString::to_string).collect()
}

// Each method is one bit-core call, its result as typed output; bit-core's errors pass through unchanged.
impl Deps {
    fn ws(&self) -> &bit_core::workspace::Workspace {
        self.workspace.core()
    }

    pub fn get(&self, input: GetInput, _: &Progress) -> anyhow::Result<DepGraph> {
        let g = bit_core::comp_graph::DepsGraph::build(self.ws(), &Remote::new(), &input.component, input.scope)?;
        let dependencies =
            g.dependencies_info().into_iter().map(|d| ComponentDep { id: d.id, depth: d.depth, parent: d.parent, kind: d.kind }).collect();
        Ok(DepGraph { root: g.root, dependencies })
    }

    pub fn blame(&self, input: BlameInput, _: &Progress) -> anyhow::Result<Vec<BlameRow>> {
        let rows = bit_core::deps_cmd::blame(self.ws(), &input.component, &input.dependency)?;
        Ok(rows
            .into_iter()
            .map(|r| BlameRow {
                snap: r.snap,
                tag: r.tag,
                author: r.author,
                date_ms: r.date_ms.map(|d| d as u64),
                message: r.message,
                version: r.version,
            })
            .collect())
    }

    pub fn usage(&self, input: UsageInput, _: &Progress) -> anyhow::Result<Vec<Usage>> {
        let rows = bit_core::deps_cmd::usage(self.ws(), &input.dependency)?;
        Ok(rows
            .into_iter()
            .map(|(id, dependency, version, lifecycle)| Usage { component: id.to_string(), dependency, version, lifecycle })
            .collect())
    }

    pub fn set(&self, input: SetInput, p: &Progress) -> anyhow::Result<SetResult> {
        p.step("setting dependencies")?;
        let r = bit_core::deps_cmd::set(self.ws(), &input.pattern, &input.packages, input.lifecycle.into(), input.optional)?;
        Ok(SetResult {
            components: ids(&r.components),
            packages: r.packages.into_iter().map(|(name, version)| Package { name, version }).collect(),
        })
    }

    /// The dependencies go: out of the components' config when it set them, else marked removed.
    pub fn remove(&self, input: RemoveInput, p: &Progress) -> anyhow::Result<Vec<Removed>> {
        self.remove_or_unset(input, false, p)
    }

    /// Only what the components' config set goes.
    pub fn unset(&self, input: RemoveInput, p: &Progress) -> anyhow::Result<Vec<Removed>> {
        self.remove_or_unset(input, true, p)
    }

    fn remove_or_unset(&self, input: RemoveInput, only_set: bool, p: &Progress) -> anyhow::Result<Vec<Removed>> {
        p.step("removing dependencies")?;
        let r = bit_core::deps_cmd::remove(self.ws(), &input.pattern, &input.packages, input.lifecycle.into(), only_set)?;
        Ok(r.into_iter().map(|(id, removed)| Removed { component: id.to_string(), removed }).collect())
    }

    /// The components' dependency policy back to the defaults; returns the components.
    pub fn reset(&self, input: PatternInput, p: &Progress) -> anyhow::Result<Vec<String>> {
        p.step("resetting dependencies")?;
        Ok(ids(&bit_core::deps_cmd::reset(self.ws(), &input.pattern)?))
    }

    /// The components' dependency policy written into .bitmap; returns the components.
    pub fn eject(&self, input: PatternInput, p: &Progress) -> anyhow::Result<Vec<String>> {
        p.step("ejecting dependencies")?;
        Ok(ids(&bit_core::deps_cmd::eject(self.ws(), &input.pattern)?))
    }

    /// The component is always installed as a peer by its dependents; returns its id.
    pub fn set_peer(&self, input: PeerInput, p: &Progress) -> anyhow::Result<String> {
        p.step("setting peer")?;
        Ok(bit_core::deps_cmd::set_peer(self.ws(), &input.component, input.range.as_deref())?.to_string())
    }

    pub fn unset_peer(&self, input: PeerInput, p: &Progress) -> anyhow::Result<String> {
        p.step("unsetting peer")?;
        Ok(bit_core::deps_cmd::unset_peer(self.ws(), &input.component)?.to_string())
    }

    /// The components' package.json dependencies made to match their imports and envs.
    pub fn fix(&self, input: FixInput, p: &Progress) -> anyhow::Result<Vec<Fixed>> {
        p.step("fixing dependencies")?;
        let r = bit_core::deps_cmd::fix(self.ws(), input.pattern.as_deref(), input.dry_run, input.prune)?;
        Ok(r.into_iter()
            .map(|f| Fixed {
                changes: f.changes.iter().map(bit_core::workspace::manifest_deps::describe).collect(),
                dir: f.dir,
                unused: f.unused,
                peer_expected: f.peer_expected,
                env_missing: f.env_missing,
                bit_managed: f.bit_managed,
            })
            .collect())
    }

    /// Every component's dependencies written to the workspace policy (or the root package.json).
    pub fn write(&self, input: WriteInput, p: &Progress) -> anyhow::Result<Vec<Package>> {
        p.step("writing dependencies")?;
        let r = bit_core::deps_cmd::write_deps(self.ws(), input.to_package_json)?;
        Ok(r.into_iter().map(|(name, version)| Package { name, version }).collect())
    }

    /// Why a package is installed: each installed version, which components bring it and through what.
    pub fn why(&self, input: WhyInput, _: &Progress) -> anyhow::Result<Why> {
        let w = bit_core::why::why(self.ws(), &input.package)?;
        Ok(Why {
            name: w.name,
            versions: w
                .versions
                .into_iter()
                .map(|v| WhyVersion {
                    version: v.version,
                    ids: v.ids,
                    at_root: v.at_root,
                    dependents: v.dependents,
                    components: v.components.into_iter().map(|(component, via)| WhyComponent { component, via }).collect(),
                })
                .collect(),
            peer: w.peer,
            conflicts: w.conflicts.into_iter().map(|(who, range)| WhyConflict { who, range }).collect(),
        })
    }

    /// `install --allow-scripts / --disallow-scripts` (internal: a flag of the install, not an action of its own):
    /// the packages' lifecycle scripts allowed or blocked in workspace.jsonc. Returns how many entries changed.
    pub fn set_allow_scripts(&self, allow: &[String], disallow: &[String]) -> anyhow::Result<usize> {
        bit_core::deps_cmd::set_allow_scripts(self.ws(), allow, disallow)
    }
}

impl Capability for Deps {
    const ID: &'static str = "cocycles.deps/deps";
    const ALIASES: &'static [&'static str] = &["teambit.dependencies/dependency-resolver", "teambit.dependencies/dependencies"];
    type Deps = (Workspace,);
    type Config = serde_json::Value;
    fn new((workspace,): (Arc<Workspace>,), _: serde_json::Value) -> Result<Self> {
        Ok(Deps { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("deps.get", Self::get);
        api.read("deps.blame", Self::blame);
        api.read("deps.usage", Self::usage);
        api.read("deps.why", Self::why);
        api.write("deps.set", Self::set);
        api.write("deps.remove", Self::remove);
        api.write("deps.unset", Self::unset);
        api.write("deps.reset", Self::reset);
        api.write("deps.eject", Self::eject);
        api.write("deps.peer.set", Self::set_peer);
        api.write("deps.peer.unset", Self::unset_peer);
        api.write("deps.fix", Self::fix);
        api.write("deps.write", Self::write);
    }
}

/// The install engine: packages into node_modules, components linked, the policy's ranges updated.
pub struct Install {
    workspace: Arc<Workspace>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct InstallInput {
    /// packages to add to the workspace policy first (`name`, `name@range`)
    pub packages: Vec<String>,
    /// the packages go to the policy's peerDependencies
    pub peer: bool,
    /// an added package's version prefix (default `^`)
    pub save_prefix: Option<String>,
    /// plan and link everything again, even when up to date
    pub force: bool,
    /// fail instead of resolving anything bit.lock doesn't have (CI)
    pub frozen: bool,
    /// resolve and write bit.lock only, leaving node_modules as it is
    pub lockfile_only: bool,
    /// don't compile the components afterwards
    pub skip_compile: bool,
}

#[derive(Serialize, JsonSchema, Default)]
pub struct Installed {
    /// packages added to the workspace policy
    pub added: Vec<Added>,
    /// nothing needed installing
    pub up_to_date: bool,
    pub packages: usize,
    pub components_linked: usize,
    pub packages_downloaded: usize,
    /// packages that failed (fetch, build), with why
    pub failures: Vec<String>,
    /// packages the registry doesn't have
    pub unresolved: Vec<String>,
    /// bit.lock was written (lockfile_only)
    pub lock_written: bool,
    /// components compiled afterwards
    pub compiled: usize,
    /// components that failed to compile, with the error
    pub compile_errors: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Added {
    pub name: String,
    pub range: String,
    /// the policy field it went to
    pub field: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UninstallInput {
    /// package names to remove from the workspace policy
    pub packages: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Uninstalled {
    /// the packages removed from the policy
    pub removed: Vec<String>,
    pub install: Installed,
}

/// Which versions count as an update.
#[derive(Deserialize, JsonSchema, Default, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Bump {
    /// npm's `latest`, whatever the current range
    #[default]
    Latest,
    /// the newest version the current range allows
    Semver,
    Minor,
    Patch,
}

impl From<Bump> for bit_core::update::Bump {
    fn from(b: Bump) -> Self {
        match b {
            Bump::Latest => bit_core::update::Bump::Latest,
            Bump::Semver => bit_core::update::Bump::Semver,
            Bump::Minor => bit_core::update::Bump::Minor,
            Bump::Patch => bit_core::update::Bump::Patch,
        }
    }
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct OutdatedInput {
    /// package name patterns (default: all)
    pub patterns: Vec<String>,
    pub bump: Bump,
}

#[derive(Serialize, JsonSchema)]
pub struct Outdated {
    pub name: String,
    /// the current range (the lowest when components differ)
    pub current: String,
    pub latest: String,
    /// `dependencies`, `devDependencies` or `peerDependencies`
    pub field: String,
    /// where the range is set (workspace.jsonc, a variant, an env.jsonc)
    pub source: String,
    /// the components depending on it, when no policy sets it
    pub dependents: Vec<String>,
    /// the update stays within the same major (minor below 1.0)
    pub safe: bool,
}

impl From<&bit_core::update::Outdated> for Outdated {
    fn from(o: &bit_core::update::Outdated) -> Self {
        Outdated {
            name: o.name.clone(),
            current: o.current.clone(),
            latest: o.latest.clone(),
            field: o.field.to_string(),
            source: o.context(),
            dependents: ids(&o.dependents),
            safe: o.safe(),
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub struct Updated {
    pub updated: Vec<Outdated>,
    /// ranges written in workspace.jsonc
    pub workspace_jsonc: usize,
    /// ranges written in env.jsonc files
    pub env_jsonc: usize,
    /// components whose config changed
    pub components: usize,
}

impl Install {
    fn ws(&self) -> &bit_core::workspace::Workspace {
        self.workspace.core()
    }

    /// Packages into the workspace policy, each at the registry's matching version: (name, range, field).
    pub fn add_to_policy(&self, packages: &[String], peer: bool, prefix: &str) -> anyhow::Result<Vec<Added>> {
        let added = bit_core::install::add_to_policy(self.ws(), packages, peer, prefix)?;
        Ok(added.into_iter().map(|(name, range, field)| Added { name, range, field: field.to_string() }).collect())
    }

    /// bit-core's install itself, its full report (internal: the CLI renders all of it).
    pub fn install_report(&self, force: bool, legacy_roots: bool, frozen: bool, accept_registry_integrity: bool) -> anyhow::Result<bit_core::install::InstallReport> {
        bit_core::install::install(self.ws(), &Remote::new(), force, legacy_roots, frozen, accept_registry_integrity)
    }

    /// Resolve and write bit.lock only (internal: `install --lockfile-only`).
    pub fn lockfile_only(&self) -> anyhow::Result<bit_core::install::InstallReport> {
        bit_core::install::install_lockfile_only(self.ws(), &Remote::new())
    }

    /// Install the workspace's packages and link its components, then compile them.
    pub fn install(&self, input: InstallInput, p: &Progress) -> anyhow::Result<Installed> {
        let mut out = Installed::default();
        if !input.packages.is_empty() {
            p.step("adding packages")?;
            out.added = self.add_to_policy(&input.packages, input.peer, input.save_prefix.as_deref().unwrap_or("^"))?;
        }
        if input.lockfile_only {
            p.step("resolving")?;
            let r = self.lockfile_only()?;
            out.packages = r.packages;
            out.lock_written = r.lock_written;
            return Ok(out);
        }
        p.step("installing")?;
        let r = self.install_report(input.force, false, input.frozen, false)?;
        out.up_to_date = r.up_to_date;
        out.packages = r.packages;
        out.components_linked = r.components_linked;
        out.packages_downloaded = r.packages_downloaded;
        out.failures = r.failures;
        out.unresolved = r.unresolved;
        out.lock_written = r.lock_written;
        if !input.skip_compile {
            p.step("compiling")?;
            let c = bit_core::compile::compile(self.ws(), &[], false)?;
            out.compiled = c.compiled;
            out.compile_errors = c.errors.into_iter().map(|(id, e)| format!("{id}: {e}")).collect();
        }
        Ok(out)
    }

    /// Packages out of the workspace policy (internal: the CLI installs afterwards its own way). Returns the
    /// packages that were in it.
    pub fn remove_from_policy(&self, packages: &[String]) -> anyhow::Result<Vec<String>> {
        bit_core::deps_cmd::remove_from_root_policy(self.ws(), packages)
    }

    /// Packages out of the workspace policy, then an install (without compiling).
    pub fn uninstall(&self, input: UninstallInput, p: &Progress) -> anyhow::Result<Uninstalled> {
        p.step("removing packages")?;
        let removed = self.remove_from_policy(&input.packages)?;
        let install = self.install(InstallInput { skip_compile: true, ..Default::default() }, p)?;
        Ok(Uninstalled { removed, install })
    }

    /// The outdated dependencies, as bit-core has them (internal: the CLI's picker renders and applies these).
    pub fn outdated_report(&self, patterns: &[String], bump: bit_core::update::Bump) -> anyhow::Result<Vec<bit_core::update::Outdated>> {
        bit_core::update::outdated(self.ws(), patterns, bump)
    }

    /// The picked updates' ranges written where each is set (internal: after the CLI's picker).
    pub fn apply_updates(&self, picked: &[bit_core::update::Outdated]) -> anyhow::Result<bit_core::update::Applied> {
        bit_core::update::apply(self.ws(), picked)
    }

    /// The dependencies with newer versions than their ranges allow.
    pub fn outdated(&self, input: OutdatedInput, _: &Progress) -> anyhow::Result<Vec<Outdated>> {
        Ok(self.outdated_report(&input.patterns, input.bump.into())?.iter().map(Outdated::from).collect())
    }

    /// Every outdated dependency matching the patterns moved to its new version, in the policy it's set in. Doesn't
    /// install: `deps.install` does.
    pub fn update(&self, input: OutdatedInput, p: &Progress) -> anyhow::Result<Updated> {
        p.step("finding outdated dependencies")?;
        let found = self.outdated_report(&input.patterns, input.bump.into())?;
        let applied = if found.is_empty() {
            bit_core::update::Applied { workspace_jsonc: 0, env_jsonc: 0, components: 0 }
        } else {
            p.step("writing the new ranges")?;
            self.apply_updates(&found)?
        };
        Ok(Updated {
            updated: found.iter().map(Outdated::from).collect(),
            workspace_jsonc: applied.workspace_jsonc,
            env_jsonc: applied.env_jsonc,
            components: applied.components,
        })
    }

    /// The workspace components' packages linked into node_modules again (or into `target`'s), without installing.
    pub fn link(&self, input: LinkInput, p: &Progress) -> anyhow::Result<Linked> {
        p.step("linking")?;
        let ws = self.ws();
        let r = bit_core::install::link(ws, &input.patterns, input.target.as_deref())?;
        // the peers go with a link into another project only
        let peers = match (&input.target, input.peers) {
            (Some(t), true) => bit_core::install::link_peers(ws, &input.patterns, t)?,
            _ => Vec::new(),
        };
        Ok(Linked {
            components: r.components.into_iter().map(|(id, package, path)| ComponentLink { id, package, path }).collect(),
            core_aspects: r.core_aspects.into_iter().map(|(package, from)| PackageLink { package, from }).collect(),
            peers: peers.into_iter().map(|(package, from)| PackageLink { package, from }).collect(),
        })
    }
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LinkInput {
    /// component patterns (default: all)
    pub patterns: Vec<String>,
    /// link into this project's node_modules instead of the workspace's (an existing directory)
    pub target: Option<PathBuf>,
    /// with `target`: the components' peer dependencies linked there too
    pub peers: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Linked {
    pub components: Vec<ComponentLink>,
    /// Bit's core aspects, linked from Bit's runtime
    pub core_aspects: Vec<PackageLink>,
    pub peers: Vec<PackageLink>,
}

#[derive(Serialize, JsonSchema)]
pub struct ComponentLink {
    /// `scope/name@version`
    pub id: String,
    pub package: String,
    /// the link's directory
    pub path: PathBuf,
}

#[derive(Serialize, JsonSchema)]
pub struct PackageLink {
    pub package: String,
    /// the directory it points to
    pub from: PathBuf,
}

impl Capability for Install {
    const ID: &'static str = "cocycles.deps/install";
    const ALIASES: &'static [&'static str] = &["teambit.workspace/install"];
    type Deps = (Workspace, Deps);
    type Config = serde_json::Value;
    fn new((workspace, _): (Arc<Workspace>, Arc<Deps>), _: serde_json::Value) -> Result<Self> {
        Ok(Install { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.write("deps.install", Self::install);
        api.write("deps.uninstall", Self::uninstall);
        api.read("deps.outdated", Self::outdated);
        api.write("deps.update", Self::update);
        api.write("deps.link", Self::link);
    }
}
