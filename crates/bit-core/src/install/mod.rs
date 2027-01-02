//! `bitx install`: link workspace components and install packages from the components' stored
//! dependency graphs (no resolution), into a pnpm-style `node_modules`.

pub mod aspects;
mod foreign_overrides;
pub mod hoisted;
pub mod legacy_manifests;
pub mod host_libc;
pub mod lifecycle;
pub mod network;
pub mod npm_config;
pub mod optional_peers;
pub mod osv;
mod repo_locks;
pub mod remote;
pub mod overrides;
pub mod peers;
pub mod pnpm_lock;
pub mod range;
pub mod resolve;
pub mod roots;
pub mod scripts;
pub mod registry;
pub mod prune;
mod public_hoist;
pub mod scope_registry;
pub mod semver_intersect;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use crate::program::BIT;
use crate::platform::Canonical;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Set by `bitx sign`: install leaves core env components (crates, Python projects, Java modules) alone - sign
/// installs them from each version's recorded dependency graph, so the build gets exactly what the snap recorded.
pub static SKIP_CORE_ENV_INSTALLS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
use std::time::Instant;

use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use serde_json::{json, Value};

use crate::deps::detect::component_package_name;
use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::remote::Remote;
use crate::repo::Repository;
use crate::workspace::files::{component_files, WorkspaceIgnore};
use crate::workspace::Workspace;
use registry::{Downloader, Registries, Store};

/// What a language toolchain installed for its components.
#[derive(Debug, Clone)]
pub struct ToolchainInstall {
    pub toolchain: crate::toolchain::Toolchain,
    pub components: usize,
    pub ok: bool,
    /// nothing changed since its last install: nothing ran
    pub up_to_date: bool,
    /// why it failed, when it did
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct InstallReport {
    /// nodeLinker "hoisted": a component's own version not placed where something bitx didn't place is (a package by
    /// hand, a symlinked node_modules): the path and why
    pub own_copies_kept: Vec<String>,
    /// the workspace's own lifecycle scripts that ran after the install (manifest mode: `postinstall`, `prepare` …)
    pub lifecycle: Vec<lifecycle::LifecycleRun>,
    /// versions overrides replaced (`react@19.1.0` → `react@18.3.1`; removed: None)
    pub overridden: Vec<(String, Option<String>)>,
    /// overrides that couldn't be used, and why
    pub override_warnings: Vec<String>,
    /// package manager settings that couldn't be read, and what the install took instead (a pnpm-workspace.yaml that
    /// doesn't parse: its shamefullyHoist taken as off)
    pub config_warnings: Vec<String>,
    pub components_linked: usize,
    /// the packages laid out (`name@version` with its peers: a version linked for two sets of peers is two)
    pub packages: usize,
    /// of `packages`, the copies of a version laid out again for another set of its peers (`packages` less the
    /// distinct versions)
    pub peer_variants: usize,
    /// distinct versions already in the store
    pub packages_cached: usize,
    /// distinct versions downloaded into the store
    pub packages_downloaded: usize,
    /// distinct versions without a recorded integrity whose copy an earlier install laid out: kept as they are
    pub packages_kept: usize,
    pub bytes_downloaded: usize,
    pub roots: usize,
    pub components_without_graph: Vec<ComponentId>,
    /// workspace components (`id@version`) whose version .bitmap names isn't in the local scope: what it records
    /// can't be installed (`bitx import` fetches it)
    pub components_without_version: Vec<String>,
    pub failures: Vec<String>,
    /// who asks for each failed or unresolved package (`name@version` → the packages depending on it, the workspace
    /// components declaring it, the stored dependency graphs recording it)
    pub requested_by: BTreeMap<String, Vec<String>>,
    /// packages the registry couldn't resolve (not published, a component package of a scope with no registry):
    /// reported; the rest is installed
    pub unresolved: Vec<String>,
    /// dependencies whose install scripts ran (allowScripts), those with scripts not allowed, and the `warn` ones
    pub scripts_built: Vec<String>,
    pub scripts_ignored: Vec<String>,
    pub scripts_warned: Vec<String>,
    pub plan_ms: u128,
    pub fetch_ms: u128,
    pub link_ms: u128,
    pub up_to_date: bool,
    /// packages couldn't be fetched (or described by the registry): nothing was laid out or recorded (`failures`)
    pub fetch_failed: bool,
    pub skipped_other_platforms: usize,
    pub env_roots: usize,
    pub core_aspects: usize,
    /// Bit's core aspects weren't linked: the workspace's envs and aspects need them, and Bit's runtime isn't on this
    /// machine - an install never downloads it. They're linked once it is (the first build, test or lint, or `bitx link`).
    pub core_aspects_pending: bool,
    /// what the language toolchains installed for their components (Cargo crates: `cargo fetch`; Python
    /// projects: into the workspace's .venv)
    pub toolchains: Vec<ToolchainInstall>,
    /// packages resolved from the registry (not in any stored graph)
    pub resolved: usize,
    pub resolve_ms: u128,
    pub resolve_skipped: Vec<String>,
    /// versions written for unversioned imports
    pub added: Vec<String>,
    /// unversioned imports left undeclared: a pnpm workspace (pnpm-workspace.yaml) keeps its package.json files as
    /// they are - installed, reported as `name@^version → dir`
    pub undeclared: Vec<String>,
    /// component-specific versions linked in the component's own node_modules
    pub nested_links: usize,
    /// links into a global Bit install (from older installs) removed
    pub stale_global_links: usize,
    /// bit.lock's packages section was updated (pnpm mode: pnpm-lock.yaml)
    pub lock_written: bool,
    /// pnpm mode (workspace.jsonc `"installer": "pnpm"`): pnpm's engine installed, from pnpm-lock.yaml
    pub pnpm: bool,
    /// the first install took its versions from the workspace's pnpm-lock.yaml
    pub seeded_from: Option<&'static str>,
    /// an env a component uses wasn't installed when this install was planned: its peers couldn't go to the root
    /// (they come with the next planning, once the env is here)
    pub envs_unplanned: bool,
    /// a package with several versions wasn't in the store when this install was planned: whether it's an aspect (one
    /// copy per workspace) is known with the next planning, once it's fetched
    pub aspects_unplanned: bool,
    /// versions the packages ask for in place of ones another workspace's overrides had recorded weren't resolved: no
    /// registry to ask. The next install plans again
    pub overrides_pending: bool,
    /// planned and installed twice (an env or aspect arrived with the first pass, or a pnpm-lock.yaml was adopted):
    /// `lock_written` and `pruned` are the net effect of both
    pub two_passes: bool,
    /// aspect versions that went to the workspace's one copy (`name@version`)
    pub aspects_deduped: Vec<String>,
    /// `"lockfile": "pnpm"`: pnpm-lock.yaml was written (bit.lock's resolution, in pnpm's format)
    pub pnpm_lock_written: bool,
    /// `"lockfile": "pnpm"`: bit.lock took the versions of a pnpm-lock.yaml edited since bitx wrote it
    pub adopted_pnpm_edits: bool,
    /// the workspace has a pnpm-lock.yaml bitx doesn't keep in sync (no `"lockfile": "pnpm"`)
    pub pnpm_lock_unsynced: bool,
    /// a version 1 bit.lock was resolved again (npm aliases), keeping its versions where ranges allow
    pub migrated_lock: bool,
    /// Component objects rewritten without tags that were both versions and orphaned versions
    pub repaired_components: usize,
    /// links the last install made (the root's, components' own versions) that were missing or pointed elsewhere,
    /// linked again by an install with nothing else to do
    pub links_restored: usize,
    /// peers (and @types) resolved to one workspace version
    pub peers: usize,
    pub peer_variants_collapsed: usize,
    pub peer_conflicts: Vec<peers::Conflict>,
    /// packages removed from node_modules/.pnpm (no longer in the plan)
    pub pruned: usize,
    /// packages no longer needed but kept because an app of the workspace is running (removed by a later install)
    pub prune_deferred: usize,
    /// newly resolved versions with advisories (package@version, ids)
    pub vulnerable: Vec<(String, Vec<String>)>,
    pub osv_unavailable: Option<String>,
    /// (package, newest, picked) held back by the release-age policy
    pub held_back: Vec<(String, String, String)>,
    pub min_release_age_hours: u64,
    /// packages whose recorded integrity matched no tarball; the registry's published one was accepted
    /// (--accept-registry-integrity) and recorded in bit.lock
    pub integrity_replaced: Vec<String>,
    /// tarball pins (bit.lock's, or a dependency graph's) replaced with the registry's tarball - their host couldn't
    /// be reached or no longer has it, or no integrity was recorded with them: `name@version: <pin> (<why>)`
    pub pins_dropped: Vec<String>,
    /// entries another machine's stored dependency graph recorded (nothing of the workspace's own lock) whose recorded
    /// tarball couldn't be fetched, and that the registry serves other bytes for: resolved again from the registry, as
    /// a fresh install resolves them - `name@version (<why>)`
    pub reresolved: Vec<String>,
    /// (a pass that stopped on such entries only: `name@version` → why, for the pass that resolves them again)
    reresolve: BTreeMap<String, String>,
    /// the version bitx chose for each peer, for the whole workspace (pnpm mode passes them on as overrides)
    pub peers_chosen: BTreeMap<String, String>,
    /// roots are off, and two apps would get different versions of a peer through components they share: the hint
    /// to install with roots
    pub roots_hint: Option<String>,
}

struct WsComponent {
    id: ComponentId,
    root_dir: String,
    package_name: String,
    version: Option<Version>,
    bitmap_version: String,
    main_file: String,
    /// the component's teambit.pkg/pkg config (`packageJson` props)
    pkg_config: Value,
    /// its dependency-resolver config: `peer` / `defaultPeerRange` (`bitx set-peer`), .bitmap's over the version's
    dep_resolver_config: Value,
}

/// The node the root links for a package: the one most components ask for, then the smallest id - one choice for
/// every step that asks (planning, peers, layout), so a tie never links the root to a node another step dropped
fn top_vote(votes: &BTreeMap<String, usize>) -> Option<(&String, &usize)> {
    votes.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
}

/// The first few of `list`, for a message.
fn some_of(list: &[String]) -> String {
    let more = list.len().saturating_sub(5);
    format!("{}{}", list[..list.len() - more].join(", "), if more > 0 { format!(" and {more} more") } else { String::new() })
}

/// `id` and every package resolved for it.
fn resolved_tree(packages: &BTreeMap<String, resolve::ResolvedPkg>, id: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![id.to_string()];
    while let Some(id) = stack.pop() {
        let Some(p) = packages.get(&id) else { continue };
        if seen.insert(id) {
            stack.extend(p.deps.iter().cloned());
        }
    }
    seen
}

/// `name@version(peer@x)(…)` → (`name`, `version`)
/// The `name@version` a package fetch failure (`name@version: why`) is about.
fn failure_id(f: &str) -> &str {
    f.split(": ").next().unwrap_or(f)
}

/// Who asks for package `id` (`name@version`): the planned packages depending on it, the workspace components
/// declaring its package, the stored dependency graphs recording it. What `install --verbose` names for a package that
/// couldn't be fetched.
fn requesters(id: &str, edges: &BTreeMap<String, BTreeSet<String>>, graphs: &[(ComponentId, Value)], components: &[crate::status::ComponentStatus]) -> Vec<String> {
    let Some((name, _)) = parse_node_id(id) else { return Vec::new() };
    let mut packages: BTreeSet<String> = BTreeSet::new();
    for (k, deps) in edges {
        if deps.iter().any(|d| peers::split_node_id(d).0 == id) {
            let base = peers::split_node_id(k).0;
            if base != id {
                packages.insert(base.to_string());
            }
        }
    }
    let components = components.iter().filter(|st| st.issues.ordered.packages.iter().any(|p| p.name == name) || st.issues.ordered.components.iter().any(|d| d.package_name == name)).map(|st| format!("component {}", st.id));
    let graphs = graphs
        .iter()
        .filter(|(_, g)| g["packages"].as_object().is_some_and(|p| p.keys().any(|k| k == id || k.starts_with(&format!("{id}(")))))
        .map(|(cid, _)| format!("{cid}'s stored dependency graph"));
    components.chain(graphs).chain(packages).collect()
}

/// Drops the given `name@version`s from the plan: their nodes and the edges to them (a root vote for one links
/// nothing: the root links take planned nodes only).
fn prune_unfetchable(gone: &HashSet<(String, String)>, nodes: &mut BTreeSet<String>, edges: &mut BTreeMap<String, BTreeSet<String>>, versions: &mut BTreeMap<(String, String), String>) {
    let is_gone = |n: &str| parse_node_id(n).is_some_and(|k| gone.contains(&k));
    nodes.retain(|n| !is_gone(n));
    edges.retain(|n, _| !is_gone(n));
    for deps in edges.values_mut() {
        deps.retain(|d| !is_gone(d));
    }
    versions.retain(|k, _| !gone.contains(k));
}

pub fn parse_node_id(id: &str) -> Option<(String, String)> {
    let base = id.split('(').next()?;
    let at = if let Some(rest) = base.strip_prefix('@') { rest.find('@').map(|i| i + 1)? } else { base.find('@')? };
    let (name, ver) = (&base[..at], &base[at + 1..]);
    if name.is_empty() || ver.is_empty() {
        return None;
    }
    Some((name.to_string(), ver.to_string()))
}

/// A version that names a directory, not a published package (`file:<dir>`, `link:<dir>`, `workspace:…`): a
/// workspace component as pnpm links or injects it. Never a version to ask a registry for.
pub fn is_local_version(version: &str) -> bool {
    ["file:", "link:", "workspace:"].iter().any(|p| version.starts_with(p))
}

/// A component version as its package's version (legacy's snapToSemver): a snap's hash is `0.0.0-<hash>`, a tag (or
/// anything else) stays as it is. What a registry is asked for - it never has a raw hash.
pub fn package_version(version: &str) -> std::borrow::Cow<'_, str> {
    if crate::hash::is_hash(version) {
        std::borrow::Cow::Owned(format!("0.0.0-{version}"))
    } else {
        std::borrow::Cow::Borrowed(version)
    }
}

/// Whether a node id (`name@version(peers)`) is a [local version](is_local_version)'s.
fn is_local_node(id: &str) -> bool {
    parse_node_id(id).is_some_and(|(_, v)| is_local_version(&v))
}

/// A stored dependency graph without its local entries (`pkg@file:<dir>(…)`): a component dependency an older Bit
/// saved as the directory it was linked from instead of its version (legacy's `dropOrphanFilePkgs`). A workspace
/// component is linked whatever its graph says, and one that left the workspace (a lane without it, its directory gone)
/// is resolved from the version its dependent records - the entry itself is unusable either way. Its packages entry,
/// its edge and the edges to it go; how many references went.
pub(crate) fn drop_local_entries(g: &mut Value) -> usize {
    drop_graph_entries(g, &is_local_node, true)
}

/// A stored graph without the nodes `gone` says (a node id: `name@version(peers)`): their packages entries and their
/// edges, and with `references` the edges' neighbours naming them too; how many references went.
pub(crate) fn drop_graph_entries(g: &mut Value, gone: &dyn Fn(&str) -> bool, references: bool) -> usize {
    let mut dropped = 0;
    if let Some(packages) = g["packages"].as_object_mut() {
        let before = packages.len();
        packages.retain(|k, _| !gone(k));
        dropped += before - packages.len();
    }
    if let Some(edges) = g["edges"].as_array_mut() {
        let before = edges.len();
        edges.retain(|e| !e["id"].as_str().is_some_and(gone) && !e["attr"]["pkgId"].as_str().is_some_and(gone));
        dropped += before - edges.len();
        for nbs in edges.iter_mut().filter_map(|e| e["neighbours"].as_array_mut()).filter(|_| references) {
            let before = nbs.len();
            nbs.retain(|n| !n["id"].as_str().is_some_and(gone));
            dropped += before - nbs.len();
        }
    }
    dropped
}

/// Directory name of a node in `node_modules/.pnpm`: pnpm's `depPathToFilename` (@pnpm/dependency-path) at Bit's
/// virtual store limit (120, 60 on Windows: @teambit/dependencies.pnpm.dep-path), so a node's directory is the one a
/// legacy install of the same lockfile key creates. Peers become `_`-joined (`a@1(b@2(c@3))(d@4)` → `a@1_b@2_c@3__d@4`),
/// path characters `+`; a longer name, or one with capitals, is cut and suffixed with a hash of the whole.
pub fn node_dir(id: &str) -> String {
    node_dir_at(id, if cfg!(windows) { 60 } else { 120 })
}

/// `node_dir` at a limit of `max` characters.
fn node_dir_at(id: &str, max: usize) -> String {
    let unescaped = match id.strip_prefix("file:") {
        Some(rest) => format!("file+{rest}"),
        None => id.strip_prefix('/').unwrap_or(id).to_string(),
    };
    let mut f: String = unescaped.chars().map(|c| if "\\/:*?\"<>|#".contains(c) { '+' } else { c }).collect();
    if f.contains('(') {
        if f.ends_with(')') {
            f.pop();
        }
        f = f.replace(")(", "_").replace(['(', ')'], "_");
    }
    if f.chars().count() > max || (f != f.to_lowercase() && !f.starts_with("file+")) {
        use sha2::Digest;
        let hash: String = sha2::Sha256::digest(f.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let head: String = f.chars().take(max - 33).collect();
        return format!("{head}_{}", &hash[..32]);
    }
    f
}

/// `legacy_roots`: also write legacy's root components (`node_modules/.bit_roots`, see `roots`); dependency-resolver
/// `"legacyRoots": true` turns them on too.
/// `frozen`: fail instead of resolving or recording anything new (CI: the lockfile must be complete).
/// `accept_registry_integrity`: a package whose recorded integrity matches no tarball the registry serves
/// is verified against the registry's published integrity, which is then recorded in bit.lock.
pub fn install(ws: &Workspace, remote: &Remote, force: bool, legacy_roots: bool, frozen: bool, accept_registry_integrity: bool) -> Result<InstallReport> {
    if let Some(file) = tracked_node_modules(&ws.root) {
        bail!(
            "node_modules is committed to git here ({file}, …): an install replaces it, and git would see those files deleted.\n\
             this repo ships its own dependencies - install with the tool it uses, or untrack node_modules first (git rm -r --cached node_modules)"
        );
    }
    // (~/.bitx is kept small by the CLI's install, inline, once it's done: prune::prune_if_due)
    let mut report = install_settled(ws, remote, force, legacy_roots, frozen, accept_registry_integrity)?;
    // the repo's own setup (`prisma generate`, `nuxt prepare`), as pnpm runs a project's lifecycle scripts
    if report.failures.is_empty() && !report.fetch_failed {
        report.lifecycle = lifecycle::run(ws, !report.up_to_date);
    }
    // what else watches this workspace (bitx watch, an IDE) reloads what the install replaced (legacy's onPostInstall)
    crate::watch::publish_event(&ws.scope_path, "onPostInstall");
    Ok(report)
}

/// The highest version the workspace's own lockfiles (yarn.lock, package-lock.json, pnpm-lock.yaml) resolve per package
pub fn repo_locked_versions(root: &Path) -> HashMap<String, String> {
    repo_locks::versions(root)
}

/// A file under the workspace's node_modules that git tracks (a repo that commits its dependencies: npm's own CLI)
fn tracked_node_modules(root: &Path) -> Option<String> {
    let nm = root.join("node_modules");
    if !nm.is_dir() {
        return None;
    }
    let out = std::process::Command::new("git").arg("-C").arg(root).args(["ls-files", "-z", "--", "node_modules"]).stderr(std::process::Stdio::null()).output().ok()?;
    out.status.success().then_some(())?;
    out.stdout.split(|b| *b == 0).find(|f| !f.is_empty()).map(|f| String::from_utf8_lossy(f).into_owned())
}

fn install_settled(ws: &Workspace, remote: &Remote, force: bool, legacy_roots: bool, frozen: bool, accept_registry_integrity: bool) -> Result<InstallReport> {
    let before = Settled::capture(&ws.root);
    let r = install_passes(ws, remote, force, legacy_roots, frozen, accept_registry_integrity)?;
    Ok(before.net(&ws.root, r))
}

/// What an install with a second pass reports as changed: the net effect, not each pass's. A first install on a fresh
/// checkout (a CI runner) plans once without the envs' peers - the envs aren't installed yet - and writes a bit.lock
/// without them, then plans again with them and writes it back: the committed bit.lock, unchanged, isn't "updated";
/// the `.pnpm` nodes only the first pass laid out aren't "removed".
struct Settled {
    locks: [Option<Vec<u8>>; 2],
    nodes: HashSet<std::ffi::OsString>,
}

impl Settled {
    fn locks(root: &Path) -> [Option<Vec<u8>>; 2] {
        [fs::read(root.join(crate::workspace::manifest::LOCK)).ok(), fs::read(root.join(pnpm_lock::PNPM_LOCK)).ok()]
    }

    fn nodes(root: &Path) -> HashSet<std::ffi::OsString> {
        let pnpm = root.join("node_modules").join(".pnpm");
        fs::read_dir(pnpm).into_iter().flatten().flatten().map(|e| e.file_name()).filter(|n| n != "node_modules" && !n.to_string_lossy().starts_with('.')).collect()
    }

    fn capture(root: &Path) -> Self {
        Self { locks: Self::locks(root), nodes: Self::nodes(root) }
    }

    fn net(self, root: &Path, mut r: InstallReport) -> InstallReport {
        if !r.two_passes {
            return r;
        }
        if r.lock_written && Self::locks(root) == self.locks {
            r.lock_written = false;
        }
        if r.pruned > 0 {
            let after = Self::nodes(root);
            r.pruned = self.nodes.iter().filter(|n| !after.contains(*n)).count();
        }
        r
    }
}

fn install_passes(ws: &Workspace, remote: &Remote, force: bool, legacy_roots: bool, frozen: bool, accept_registry_integrity: bool) -> Result<InstallReport> {
    // (each package's tarball fetched once by the whole install - its passes and their steps - see `FetchedTarballs`)
    let _fetches = registry::install_fetches();
    let first_force = if force { Force::Repair } else { Force::No };
    let mut first = install_once(ws, remote, first_force, legacy_roots, frozen, accept_registry_integrity, false, &BTreeMap::new())?;
    // entries only another machine's stored graph recorded, whose recorded tarball couldn't be fetched (its host
    // unreachable, or gone) and that the registry serves other bytes for - a private registry mirror's copy recorded
    // where the component was snapped: planned again with each resolved from the registry, as a fresh install resolves
    // it, the rest of the stored graphs as they are. That pass changed nothing (it stopped at the fetch, as any failed
    // fetch does); the workspace's own lock is never relaxed so (its entries never get here). Every later pass of this
    // install resolves them again too
    let mut reresolve = BTreeMap::new();
    if first.fetch_failed && !first.reresolve.is_empty() && !frozen {
        reresolve = std::mem::take(&mut first.reresolve);
        crate::progress::log(&format!("install: resolving again from the registry: {}", reresolve.keys().cloned().collect::<Vec<_>>().join(", ")));
        first = install_once(ws, remote, first_force, legacy_roots, frozen, accept_registry_integrity, false, &reresolve)?;
        first.reresolved = reresolve.iter().map(|(k, why)| format!("{k} ({why})")).collect();
    }
    // (an env installed by this install: its peers, unread when it planned, go to the root with one more planning)
    // (and an aspect fetched by it: whether it's an aspect, one copy per workspace, is read from its files)
    // (not after a pass that couldn't fetch: the envs it didn't get are still missing, and planning everything again
    // only asks the failing registry for all of it once more - a failed install took twice as long to say so. Any
    // other failure - a core env's install, an allowed dependency script - still gets the second pass)
    let failed = first.fetch_failed;
    if failed && !frozen && (first.envs_unplanned || first.aspects_unplanned || first.seeded_from.is_some()) {
        crate::progress::log("install: the first pass couldn't fetch everything: no second planning pass");
    }
    if (first.envs_unplanned || first.aspects_unplanned) && first.seeded_from.is_none() && !frozen && !failed {
        crate::progress::log(&format!("install: planning again (envs unplanned: {}, aspects unplanned: {})", first.envs_unplanned, first.aspects_unplanned));
        // (planned for real: the fast path's fingerprint covers manifests and locks, not an env that just arrived;
        // the packages the first pass linked stay - relinking all of them again cost minutes on Windows)
        // (its downloads count the whole install's already - the first pass's too, see `Registries::downloaded`)
        let mut second = install_once(ws, remote, Force::Replan, legacy_roots, frozen, accept_registry_integrity, false, &reresolve)?;
        second.resolved += first.resolved;
        second.lock_written |= first.lock_written;
        second.pruned += first.pruned;
        second.two_passes = true;
        second.up_to_date = false;
        // (the toolchains installed in the first pass; the second found them up to date)
        second.toolchains = first.toolchains;
        for (all, mine) in [(&mut second.added, first.added), (&mut second.undeclared, first.undeclared), (&mut second.pins_dropped, first.pins_dropped), (&mut second.reresolved, first.reresolved)] {
            let later = std::mem::replace(all, mine);
            all.extend(later.into_iter().filter(|a| !all.contains(a)).collect::<Vec<_>>());
        }
        return Ok(second);
    }
    if first.seeded_from.is_none() || frozen || failed {
        return Ok(first);
    }
    // adopted from pnpm-lock.yaml: its peer choices are pnpm's, which bit.lock's own resolution then
    // revisits - plan once more from the bit.lock just written, so one install lands where every next
    // one stays (else the second install would change node_modules again)
    // (planned for real: the first pass's fingerprint can match already, and the fast path then skips what only this
    // plan does - a component's own version where the root's doesn't fit it: a package pinning next@15 beside the
    // root's 16)
    let mut second = install_once(ws, remote, Force::Replan, legacy_roots, frozen, accept_registry_integrity, false, &reresolve)?;
    second.seeded_from = first.seeded_from;
    second.adopted_pnpm_edits = first.adopted_pnpm_edits;
    second.pnpm_lock_written |= first.pnpm_lock_written;
    for (all, mine) in [(&mut second.added, first.added), (&mut second.undeclared, first.undeclared), (&mut second.pins_dropped, first.pins_dropped), (&mut second.reresolved, first.reresolved)] {
        let later = std::mem::replace(all, mine);
        all.extend(later.into_iter().filter(|a| !all.contains(a)).collect::<Vec<_>>());
    }
    second.up_to_date = false;
    second.toolchains = first.toolchains;
    second.lock_written |= first.lock_written;
    second.resolved += first.resolved;
    second.resolve_ms += first.resolve_ms;
    second.pruned += first.pruned;
    second.prune_deferred += first.prune_deferred;
    second.two_passes = true;
    second.plan_ms += first.plan_ms;
    second.fetch_ms += first.fetch_ms;
    second.link_ms += first.link_ms;
    second.stale_global_links += first.stale_global_links;
    Ok(second)
}

/// bitx's install decisions without installing: planned like `install`, stopped once the versions and peers are
/// chosen - before node_modules, the store or bit.lock is touched (pnpm mode installs with them).
pub fn plan(ws: &Workspace, remote: &Remote) -> Result<InstallReport> {
    install_once(ws, remote, Force::Replan, false, false, false, true, &BTreeMap::new())
}

/// What an install pass redoes though node_modules looks current.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Force {
    /// nothing: an up-to-date workspace is left as it is
    No,
    /// planned and laid out again (the up-to-date shortcuts skipped); packages already linked stay
    Replan,
    /// `--force`: planned again and every package's files linked again from the store (a copy something wrote
    /// into is repaired)
    Repair,
}

impl Force {
    fn replan(self) -> bool {
        self != Force::No
    }
}

/// `reresolve`: stored graphs' entries resolved again from the registry, not installed as recorded (`name@version` →
/// why: see `install_passes`)
#[allow(clippy::too_many_arguments)]
fn install_once(ws: &Workspace, remote: &Remote, force: Force, legacy_roots: bool, frozen: bool, accept_registry_integrity: bool, plan_only: bool, reresolve: &BTreeMap<String, String>) -> Result<InstallReport> {
    install_once_with(ws, remote, force, legacy_roots, frozen, accept_registry_integrity, plan_only, false, reresolve)
}

/// `install --lockfile-only`: resolved and bit.lock written, node_modules untouched.
pub fn install_lockfile_only(ws: &Workspace, remote: &Remote) -> Result<InstallReport> {
    install_once_with(ws, remote, Force::Replan, false, false, false, false, true, &BTreeMap::new())
}

#[allow(clippy::too_many_arguments)]
fn install_once_with(ws: &Workspace, remote: &Remote, force: Force, legacy_roots: bool, frozen: bool, accept_registry_integrity: bool, plan_only: bool, lockfile_only: bool, reresolve: &BTreeMap<String, String>) -> Result<InstallReport> {
    // one install at a time per workspace (an editor and a terminal, two terminals)
    let mut lock = InstallLock::acquire(&ws.root.join("node_modules"))?;
    let legacy_roots = legacy_roots || roots::configured(ws.config()?.as_ref());
    let t0 = Instant::now();
    let mut report = InstallReport::default();
    let repo = Repository::open(&ws.scope_path)?;
    // Component objects an older bitx wrote with a tag in both versions and orphanedVersions: repaired before anything
    // (legacy's runtime, which `bitx run` loads, refuses them)
    if !plan_only {
        report.repaired_components = crate::import::repair_orphaned_version_overlaps(&repo)?;
    }
    let bitmap = ws.bitmap()?;
    let lane = bitmap.lane_id();

    // 1. workspace components and their stored versions
    crate::progress::phase("reading components", 0);
    let comps: Vec<WsComponent> = workspace_components(ws, &repo, &bitmap);
    let ws_packages: HashMap<String, &WsComponent> = comps.iter().map(|c| (c.package_name.clone(), c)).collect();
    // (a .bitmap workspace: a manifest-mode one installs from its package.json files, not from recorded versions)
    report.components_without_version = if ws.is_manifest_mode() { Vec::new() } else { comps.iter().filter(|c| c.version.is_none() && !c.bitmap_version.is_empty()).map(|c| format!("{}@{}", c.id, c.bitmap_version)).collect() };
    let pnpm_mode = pnpm_lock::enabled(ws.config()?.as_ref());
    if pnpm_mode && !cfg!(feature = "pnpm") {
        bail!("this workspace installs with pnpm (workspace.jsonc \"installer\": \"pnpm\"), and this bitx build doesn't include pnpm's engine: remove the setting to install with bitx (pnpm-lock.yaml's versions are kept), or build bitx with --features pnpm");
    }
    report.pnpm = pnpm_mode;
    // "lockfile": "pnpm": bitx's installer writes pnpm-lock.yaml too; without it, one in the workspace goes stale
    let pnpm_lockfile = !pnpm_mode && pnpm_lock::configured(ws.config()?.as_ref());
    report.pnpm_lock_unsynced = !pnpm_mode && !pnpm_lockfile && ws.root.join(pnpm_lock::PNPM_LOCK).is_file();
    // legacy's publicHoistPattern (ESLint/Prettier plugins, or every package with pnpm's shamefullyHoist)
    let (public_patterns, hoist_warning) = public_hoist::checked(&ws.root);
    report.config_warnings.extend(hoist_warning);
    // components their own toolchain installs; a missing toolchain fails them, not the npm install
    let mut by_toolchain: std::collections::BTreeMap<crate::toolchain::Toolchain, Vec<String>> = Default::default();
    for e in bitmap.entries.iter().filter(|e| e.is_available_on_current_lane() && !e.is_soft_removed()) {
        let dir = e.root_dir();
        if let Some(env) = crate::core_envs::for_dir(&ws.root, &ws.root.join(dir)).filter(|env| env.installs(ws, dir)) {
            by_toolchain.entry(env.toolchain()).or_default().push(dir.to_string());
        }
    }
    // (sign installs core env components itself, from each version's recorded dependency graph)
    if SKIP_CORE_ENV_INSTALLS.load(std::sync::atomic::Ordering::Relaxed) {
        by_toolchain.clear();
    }
    for (t, dirs) in by_toolchain {
        let env = crate::core_envs::of(t);
        // (planning only, or writing the lockfile: nothing installed)
        if (plan_only || lockfile_only) && !env.installs_when_planning() {
            continue;
        }
        let (outcome, error) = match env.install(ws, &dirs, force == Force::Repair) {
            Ok(crate::toolchain::Installed::Failed) => (crate::toolchain::Installed::Failed, Some(format!("{} failed (see its output above)", env.install_command()))),
            Ok(o) => (o, None),
            Err(e) => {
                report.failures.push(format!("{}: {e:#}", env.install_command()));
                (crate::toolchain::Installed::Failed, Some(format!("{e:#}")))
            }
        };
        report.toolchains.push(ToolchainInstall { toolchain: t, components: dirs.len(), ok: outcome != crate::toolchain::Installed::Failed, up_to_date: outcome == crate::toolchain::Installed::UpToDate, error });
    }
    // nothing for node_modules (e.g. a Cargo-only workspace) - unless the workspace policy declares packages
    // (they're the root's, components or not, as legacy installs them)
    let policy_packages = ws.config()?.is_some_and(|c| {
        let p = &c["teambit.dependencies/dependency-resolver"]["policy"];
        ["dependencies", "devDependencies", "peerDependencies"].iter().any(|k| p[*k].as_object().is_some_and(|o| !o.is_empty()))
    });
    // (the generator's envs are the root's too, as legacy installs them)
    let policy_packages = policy_packages || ws.config()?.is_some_and(|c| !generator_env_packages(ws, &c).is_empty());
    // (and a .bitmap workspace's root package.json: legacy's root policy)
    let policy_packages = policy_packages || !root_package_json_policy(ws).is_empty() || !root_package_json_peers(ws).is_empty();
    if comps.is_empty() && !policy_packages {
        report.up_to_date = true;
        lock.node_modules_unchanged();
        return Ok(report);
    }

    // fast path: nothing that shapes node_modules changed since the last install (component versions and
    // graphs, declared/missing packages, saved resolutions, runtime pin, flags) → no planning at all
    crate::progress::phase("checking components' dependencies", 0);
    let status_report = crate::status::status_for_install(ws)?;
    // (rootComponents: components get their env peers from their env's root - from_env_root)
    let mut env_roots = EnvRoots::read(ws, &status_report)?;
    // components whose versions couldn't be fetched (pending import) are planned from their files, as new ones: what
    // their recorded versions add - their envs' policy packages - is kept from bit.lock (`write_lock_if_changed`)
    set_pending_env_packages(ws, &status_report);
    let nm_dir = ws.root.join("node_modules");
    if let Some(path) = std::env::var_os("BITX_LEGACY_MANIFESTS") {
        let integrity = lock_integrity(ws);
        let (projects, overrides) = legacy_manifests::manifests(&legacy_inputs(ws, &nm_dir, &comps, &status_report, &ws_packages, &integrity)?);
        dump_legacy_manifests(&path, &projects, &overrides)?;
    }
    let state_file = nm_dir.join(".bitx-install.json");
    let fingerprint_inputs = |status_report: &crate::status::StatusReport| -> Result<String> {
        // bump when the plan or layout logic changes: installs made before it are planned again (fp29: components'
        // own component dependency versions and the variants peering on them; fp30: the public hoist; fp31: packages only
        // a stored graph describes laid out with their dependencies; fp38 - above every fp31-fp37 an earlier build used -:
        // a peer-pinning slot links its pinned version, the root keeps the workspace's versions, env peers within their
        // envs' ranges; fp39: the links an install makes, recorded for this fast path to confirm - and the components' own
        // links, laid out again; fp40: bit.lock entries judged with their packages fetched, so one recorded incomplete on a
        // fresh machine is resolved again; fp41: a component's env peers walked in name order and a variant's peer
        // groups in pnpm's sorted order - an install planned with fp40 may have laid out one package twice, as two
        // variants naming the same peers in another order, so it's planned again; fp42: a variant's peer groups name the
        // versions it links after optional peers are resolved - an install planned with fp41 may have laid out a slot
        // named after one version of a peer that links another, so it's planned again; fp43: another workspace's overrides
        // a stored graph recorded - as packages' peer ranges, as dependencies' versions - aren't the packages' own;
        // fp45 - above the fp44 an unmerged build used -: the hidden hoist takes pnpm's version of a package)
        let mut h = String::from("fp45\n");
        // legacy's publicHoistPattern (pnpm's shamefullyHoist, pnpm-workspace.yaml or PNPM_CONFIG_*: every package at the root)
        h.push_str(&format!("public-hoist {}\n", public_patterns.join(" ")));
        // the workspace's policy and overrides
        if let Some(cfg) = ws.config()? {
            let dr = &cfg["teambit.dependencies/dependency-resolver"];
            // (nodeLinker: switching layouts lays node_modules out again)
            h.push_str(&format!("{}\n{}\n{}\n{}\n", dr["policy"], dr["overrides"], dr["aspectsAsPeers"], dr["nodeLinker"]));
            h.push_str(&format!("{}\n", cfg["teambit.generator/generator"]["envs"]));
        }
        // (a .bitmap workspace's root package.json is policy too)
        for (name, range) in root_package_json_policy(ws) {
            h.push_str(&format!("root package.json {name}@{range}\n"));
        }
        for (name, range) in root_package_json_peers(ws) {
            h.push_str(&format!("root package.json peer {name}@{range}\n"));
        }
        for c in &comps {
            let graph = c.version.as_ref().and_then(|v| v.value["dependenciesGraphRef"].as_str()).unwrap_or("");
            h.push_str(&format!("{}@{}:{}:{graph}\n", c.id, c.bitmap_version, c.root_dir));
        }
        let ids: HashSet<&ComponentId> = comps.iter().map(|c| &c.id).collect();
        for st in status_report.components.iter().filter(|st| ids.contains(&st.id)) {
            for p in &st.issues.ordered.packages {
                h.push_str(&format!("{} {}@{} {}\n", st.id, p.name, p.version, p.lifecycle));
            }
            for m in &st.issues.missing_packages {
                h.push_str(&format!("{} missing {m}\n", st.id));
            }
            // component dependencies too: a merge can change only those (linked per component when changed)
            for d in &st.issues.ordered.components {
                h.push_str(&format!("{} comp {}@{}\n", st.id, d.package_name, d.version));
            }
            // its env: another env (or version) brings other peers
            if let Some(env) = &st.issues.env {
                h.push_str(&format!("{} env {env}\n", st.id));
            }
        }
        // a workspace env's env.jsonc: its peers go to the root (a workspace env is read from the workspace)
        let envs: BTreeSet<&str> = status_report.components.iter().filter(|st| ids.contains(&st.id)).filter_map(|st| st.issues.env.as_deref()).map(|e| e.split('@').next().unwrap_or(e)).collect();
        for env in envs {
            let pkg = crate::deps::detect::component_package_name(&ComponentId::parse_scoped(env).0);
            if let Some(c) = ws_packages.get(&pkg) {
                let text = fs::read(ws.root.join(&c.root_dir).join("env.jsonc")).unwrap_or_default();
                h.push_str(&format!("env.jsonc {env} {}\n", crate::hash::sha1_hex(&text)));
            }
        }
        h.push_str(&format!("runtime {} {} legacy-roots {legacy_roots}\n", bit_runtime_version(), if full_runtime() { "full" } else { "linked" }));
        if pnpm_mode {
            h.push_str("installer pnpm\n");
        }
        Ok(h)
    };
    // the fingerprint: those inputs plus the lockfiles as they are now. Taken again once this install wrote them, for
    // the state it records: one taken before would make the next install, with nothing changed, plan everything again
    let fingerprint_with = |inputs: &str| -> Result<String> {
        let mut h = inputs.to_string();
        if pnpm_lockfile {
            // a missing or edited pnpm-lock.yaml installs again: written, or its edits adopted (its content: whether it
            // was bitx's when this fingerprint was taken says nothing of an edit made after the install wrote it)
            let text = fs::read(ws.root.join(pnpm_lock::PNPM_LOCK)).unwrap_or_default();
            h.push_str(&format!("lockfile pnpm {}\n", crate::hash::sha1_hex(&text)));
        }
        h.push_str(&crate::hash::sha1_hex(serde_json::to_string(&crate::workspace::manifest::read_packages(&ws.root)?)?.as_bytes()));
        // BITX_INSTALL_FP=1: the inputs, to see what made an install run again
        if std::env::var_os("BITX_INSTALL_FP").is_some() {
            let _ = fs::write(ws.root.join("node_modules").join(".bitx-install-fp.txt"), &h);
        }
        Ok(crate::hash::sha1_hex(h.as_bytes()))
    };
    let inputs = fingerprint_inputs(&status_report)?;
    let fingerprint = fingerprint_with(&inputs)?;
    // ...and the inputs again when this install changed them: versions it added to components' package.json, packages it
    // installed that were missing (or imported without a version, which status reads from node_modules)
    let reads_node_modules = status_report.components.iter().any(|st| !st.issues.missing_packages.is_empty() || st.issues.ordered.packages.iter().any(|p| p.version.is_empty()));
    let fingerprint_now = |report: &InstallReport, dirs_relinked: bool| -> Result<String> {
        if report.overrides_pending {
            return Ok(String::new());
        }
        if report.added.is_empty() && !reads_node_modules && !dirs_relinked {
            return fingerprint_with(&inputs);
        }
        fingerprint_with(&fingerprint_inputs(&crate::status::status_for_install(ws)?)?)
    };
    let state: Value = fs::read(&state_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    // packages a running app kept (see PRUNE_PENDING) go once it stopped: that needs the full pass
    let prune_due = nm_dir.join(PRUNE_PENDING).exists() && !apps_running(&nm_dir);
    // envs loaded from their roots: a missing env root (a switch brought another env version) is laid out even when
    // nothing else changed - and so is a workspace env's missing injected dependency (a new one, or an earlier bitx's
    // install, which made none)
    let env_roots_missing = (!legacy_roots && roots::env_roots_configured(ws.config()?.as_ref()) && !roots::env_roots_intact(ws, &comps, &status_report))
        || !roots::env_injections_intact(&nm_dir, &comps, &status_report);
    // packages the install that recorded this state couldn't resolve: still up to date while the registry still says
    // it doesn't have them (asked again, once each - one published since is installed by planning again)
    let recorded_unresolved: Vec<String> = state["unresolved"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect();
    let up_to_date = !force.replan()
        && !prune_due
        && !env_roots_missing
        && state["fingerprint"] == fingerprint.as_str()
        && state["plan"].is_string()
        && links_intact(&ws.root, &nm_dir, &state)
        && components_linked_here(&ws.root, &nm_dir, &comps)
        && own_links_current(ws, &nm_dir, &comps)
        && still_unpublished(&ws.root, &recorded_unresolved);
    // ...and the links it planned are there, at their targets (one deleted or repointed since is linked again)
    let relinked = if up_to_date { relink_planned(&ws.root, &state) } else { None };
    if let Some(relinked) = relinked {
        report.links_restored = relinked;
        // core aspects an earlier install left waiting for Bit's runtime: linked now when it's here (never installed)
        if nm_dir.join(crate::ui::runtime::CORE_ASPECTS_PENDING).exists() {
            crate::ui::runtime::bit_core_if_installed();
            report.core_aspects_pending = nm_dir.join(crate::ui::runtime::CORE_ASPECTS_PENDING).exists();
        } else {
            lock.node_modules_unchanged();
        }
        report.up_to_date = true;
        report.components_linked = comps.len();
        report.packages = state["packages"].as_u64().unwrap_or(0) as usize;
        report.plan_ms = t0.elapsed().as_millis();
        // (what the registry still doesn't have: said again)
        report.unresolved = recorded_unresolved;
        return Ok(report);
    }

    crate::progress::phase("loading dependency graphs", 0);
    // 2. their dependency graphs; fetch any that aren't local yet (a lean import completes in the background)
    let mut missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for c in &comps {
        let Some(v) = &c.version else { continue };
        if let Some(g) = v.value["dependenciesGraphRef"].as_str() {
            if !repo.has(g) {
                let scope = lane.as_deref().and_then(|l| l.split_once('/').map(|(s, _)| s.to_string())).unwrap_or_else(|| c.id.scope.clone());
                missing.entry(scope).or_default().push(g.to_string());
            }
        }
    }
    for (scope, hashes) in &missing {
        let t = Instant::now();
        let n = crate::import::fetch_objects_into(&repo, remote, scope, lane.as_deref(), hashes)?;
        crate::progress::log(&format!("install: {} dependency graphs fetched from {scope} ({n} objects) in {} ms", hashes.len(), t.elapsed().as_millis()));
    }
    // BITX_INSTALL_NO_GRAPHS=1 (bitx sign): no stored graph - every range resolved now, as legacy's capsule install
    // does (even with its deps-graph feature: a capsule gets today's versions, not the snap's)
    let no_graphs = std::env::var_os("BITX_INSTALL_NO_GRAPHS").is_some();
    let mut graphs: Vec<(ComponentId, Value)> = comps
        .par_iter()
        .filter(|_| !no_graphs)
        .filter_map(|c| {
            let g = c.version.as_ref()?.value["dependenciesGraphRef"].as_str()?.to_string();
            let obj = repo.load(&g).ok().flatten()?;
            let mut g = obj.json_value().ok()?;
            // (a component dependency an older Bit recorded as `file:<dir>`: never a registry version)
            let dropped = drop_local_entries(&mut g);
            if dropped > 0 {
                crate::progress::log(&format!("install: {}'s dependency graph: {dropped} local (file:/link:) references left out", c.id));
            }
            // (an entry resolved again from the registry: its package and its edge go - what it records is the bytes
            // the registry doesn't serve - the references to it stay, so its dependents still get it: at that version,
            // described by the registry, `describe_only` below)
            if !reresolve.is_empty() {
                drop_graph_entries(&mut g, &|id| reresolve.contains_key(peers::split_node_id(id).0), false);
            }
            Some((c.id.clone(), g))
        })
        .collect();
    crate::progress::log(&format!("install: {} stored dependency graphs loaded", graphs.len()));
    let with_graph: HashSet<&ComponentId> = graphs.iter().map(|(id, _)| id).collect();
    report.components_without_graph =
        comps.iter().filter(|c| c.version.is_some() && !with_graph.contains(&c.id)).map(|c| c.id.clone()).collect();

    // 3. merge: packages (name@version → integrity), edges (node → neighbours), roots
    let mut integrity: BTreeMap<String, String> = BTreeMap::new();
    let mut bins: HashMap<String, bool> = HashMap::new();
    // packages built for another os/cpu/libc (optional native binaries) are skipped, like pnpm does
    let mut foreign: HashSet<String> = HashSet::new();
    let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // dependencies linked under another name (npm aliases): (dependent's package id, dependency node) → name
    let mut aliases: HashMap<(String, String), String> = HashMap::new();
    let mut root_votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    // names a stored graph has as a component's direct dependency
    let mut direct_in_graph: HashSet<String> = HashSet::new();
    // each package version's own non-optional peerDependencies, for choosing compatible peer versions
    let mut peer_ranges: HashMap<String, Vec<(String, String)>> = HashMap::new();
    // every package version's peer names (optional ones too), from recorded metadata only: the plan never
    // depends on what a previous install left in node_modules
    let mut recorded_peers: HashMap<String, HashSet<String>> = HashMap::new();
    // what the stored graphs record (`name@version` → integrity): a version only they vouch for is resolved again
    // from the registry, as legacy's pnpm does (below)
    let mut graph_integrity: HashMap<String, String> = HashMap::new();
    let mut counted_direct: Vec<(ComponentId, String, String)> = Vec::new();
    for (cid, g) in &graphs {
        // (rootComponents: what a component gets from its env's root isn't a vote for the workspace root - its env's
        // loader ^16 beside the other components' 13.3.2)
        let from_env_root: HashSet<String> = status_report.components.iter().find(|st| st.id == *cid).map(|st| env_roots.peer_set(st).into_iter().map(|(n, _)| n).collect()).unwrap_or_default();
        for (key, p) in g["packages"].as_object().into_iter().flatten() {
            if let Some(i) = p["resolution"]["integrity"].as_str() {
                integrity.entry(key.clone()).or_insert_with(|| i.to_string());
                graph_integrity.entry(key.clone()).or_insert_with(|| i.to_string());
            }
            let peers_of = required_peers(p);
            if !peers_of.is_empty() {
                peer_ranges.entry(key.clone()).or_insert(peers_of);
            }
            if let Some(m) = p["peerDependencies"].as_object() {
                recorded_peers.entry(key.clone()).or_default().extend(m.keys().cloned());
            }
            if p.get("hasBin").and_then(|b| b.as_bool()) == Some(true) {
                bins.insert(key.clone(), true);
            }
            if !platform_supported(p) {
                foreign.insert(key.clone());
            }
        }
        let mut depended: HashSet<String> = HashSet::new();
        for e in g["edges"].as_array().into_iter().flatten() {
            let Some(id) = e["id"].as_str() else { continue };
            let nbs: Vec<String> = e["neighbours"].as_array().into_iter().flatten().filter_map(|n| n["id"].as_str().map(String::from)).collect();
            depended.extend(nbs.iter().cloned());
            if id == "." {
                for n in &nbs {
                    if let Some((name, _)) = parse_node_id(n) {
                        direct_in_graph.insert(name.clone());
                        // (a candidate still, when nothing else has it)
                        if from_env_root.contains(&name) {
                            root_votes.entry(name).or_default().entry(n.clone()).or_default();
                            continue;
                        }
                        *root_votes.entry(name.clone()).or_default().entry(n.clone()).or_default() += 1;
                        counted_direct.push((cid.clone(), name, n.clone()));
                    }
                }
                continue;
            }
            edges.entry(id.to_string()).or_default().extend(nbs);
        }
        // nodes nobody depends on (e.g. the env) are roots too
        for e in g["edges"].as_array().into_iter().flatten() {
            if let Some(id) = e["id"].as_str() {
                if id != "." && !depended.contains(id) {
                    if let Some((name, _)) = parse_node_id(id) {
                        *root_votes.entry(name).or_default().entry(id.to_string()).or_default() += 1;
                    }
                }
            }
        }
    }
    // 3b. resolve what the stored graphs don't cover: packages a component declares (or imports without a
    // version) that nothing installed provides — new components, new dependencies
    let regs = Registries::load(&ws.root, crate::global_config::GlobalConfig::load().token());
    // (an env this install installs: read from the store, its components' peers planned in this pass)
    if env_roots.unplanned() && !plan_only && !lockfile_only {
        if let Ok(store) = Store::open() {
            let downloader = Downloader::new();
            env_roots.read_from_store(&|name: &str, version: &str| store_package_dir(&regs, &downloader, &store, name, version, None));
        }
        // (an env read only now: what its components' graphs voted for that its root gives them votes no more)
        for (cid, name, n) in &counted_direct {
            let Some(st) = status_report.components.iter().find(|st| st.id == *cid) else { continue };
            if env_roots.peer_set(st).iter().any(|(p, _)| p == name) {
                if let Some(v) = root_votes.get_mut(name).and_then(|votes| votes.get_mut(n)) {
                    *v = v.saturating_sub(1);
                }
            }
        }
    }
    let env_rooted = &env_roots;
    // what earlier installs resolved from the registry: reused as-is, so only new packages hit the registry
    // the workspace's resolved packages (bit.lock), or the per-machine file earlier versions kept
    let old_cache = ws.root.join("node_modules").join(RESOLVED_CACHE);
    let mut seeded = false;
    // "lockfile": "pnpm" and a pnpm-lock.yaml changed since bitx wrote it (pnpm, Renovate, by hand): its versions, with
    // bit.lock's overrides and looked-up integrities
    let edits = if pnpm_lockfile { pnpm_lock::edited(&ws.root).then(|| pnpm_lock::seed(&ws.root)).flatten() } else { None };
    let cached: Value = match (crate::workspace::manifest::read_packages(&ws.root)?, edits) {
        // (rewritten without a version change: bit.lock stays as it is)
        (lock, Some(adopted)) if pnpm_lock::same_versions(&lock, &adopted) || pnpm_lock::no_new_versions(&ws.root, &lock, &adopted) => lock,
        (lock, Some(mut adopted)) => {
            for k in ["overrides", "integrity"] {
                if lock[k].is_object() {
                    adopted[k] = lock[k].clone();
                }
            }
            report.adopted_pnpm_edits = !lock.is_null();
            seeded = true;
            adopted
        }
        (Value::Null, None) => fs::read(&old_cache)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .map(|v| json!({ "roots": v["roots"], "resolved": v["packages"], "integrity": v["integrity"] }))
            // adopting a pnpm monorepo: start from the versions it already has
            .or_else(|| pnpm_lock::seed(&ws.root).inspect(|_| seeded = true))
            .unwrap_or(Value::Null),
        (v, None) => v,
    };
    if seeded {
        report.seeded_from = Some(pnpm_lock::PNPM_LOCK);
    }
    // (a workspace directory an older lock recorded as a package, `pkg@file:<dir>`: linked, or resolved again once the
    // component left the workspace - never looked up on a registry)
    let mut cached = cached;
    if let Some(resolved) = cached["resolved"].as_object_mut() {
        resolved.retain(|id, _| !is_local_node(id));
    }
    if let Some(roots) = cached["roots"].as_object_mut() {
        roots.retain(|_, id| !id.as_str().is_some_and(is_local_node));
    }
    // a version 1 bit.lock didn't record npm aliases (`"string-width-cjs": "npm:string-width@^4"`): when an
    // installed package uses one, resolve again once, keeping the locked versions wherever ranges allow
    let mut prefer: HashMap<String, Vec<String>> = HashMap::new();
    // (packages from a pnpm-lock.yaml bitx wrote: always recorded aliases)
    let lock_version = match crate::workspace::manifest::read_lock_value(&ws.root)?["lockfileVersion"].as_u64() {
        Some(v) => v,
        None if pnpm_lock::written_by_bitx(&ws.root) => 2,
        None => 1,
    };
    let cached = if lock_version < 2 && !seeded && uses_npm_aliases(&ws.root.join("node_modules"), &cached) {
        for id in cached["resolved"].as_object().into_iter().flatten().map(|(id, _)| id) {
            if let Some((n, v)) = parse_node_id(id) {
                prefer.entry(n).or_default().push(v);
            }
        }
        report.migrated_lock = true;
        Value::Null
    } else {
        // whatever gets resolved again (a root that left the lock, a runtime pin) keeps the versions bit.lock had
        // wherever the ranges allow them, like a lockfile - nothing moves to a newer patch unless it has to
        for id in cached["resolved"].as_object().into_iter().flatten().map(|(id, _)| id) {
            if let Some((n, v)) = parse_node_id(peers::split_node_id(id).0) {
                let vs = prefer.entry(n).or_default();
                if !vs.contains(&v) {
                    vs.push(v);
                }
            }
        }
        cached
    };
    // the versions the repo's own lockfile resolves (yarn.lock, package-lock.json on its first install; its own
    // pnpm-lock.yaml's per-range choices on every manifest-mode install): kept wherever the ranges allow - adopting
    // bitx, or editing one package.json, doesn't move the rest to newer releases
    if (cached.is_null() && !seeded) || ws.is_manifest_mode() {
        for (n, vs) in repo_locks::locked(&ws.root) {
            let have = prefer.entry(n).or_default();
            for v in vs {
                if !have.contains(&v) {
                    have.push(v);
                }
            }
        }
    }
    let mut lock_changed = old_cache.exists() || seeded;
    let (overrides, override_warnings) = ws.config()?.map(|c| overrides::parse(&c)).unwrap_or_default();
    report.override_warnings = override_warnings;
    let mut cache_roots: BTreeMap<String, String> = BTreeMap::new();

    let mut cache_pkgs: BTreeMap<String, Value> = BTreeMap::new();
    for (id, p) in cached["resolved"].as_object().into_iter().flatten() {
        cache_pkgs.insert(id.clone(), p.clone());
    }
    // tarballs recorded where the registry's standard path isn't theirs (pnpm leaves standard ones out): downloaded
    // from there - the stored graphs' `resolution.tarball`, then bit.lock's `tarball`
    // (not a graph's tarball for a version bit.lock records other bytes of: that pin is the graph's integrity's, and the
    // workspace's own lock says which bytes it installs)
    let locked_integrity: HashMap<&str, &str> = cache_pkgs.iter().filter_map(|(id, p)| Some((peers::split_node_id(id).0, p["integrity"].as_str()?))).collect();
    let recorded_tarballs = graphs
        .iter()
        .flat_map(|(_, g)| g["packages"].as_object().into_iter().flatten())
        .filter(|(id, p)| locked_integrity.get(peers::split_node_id(id).0).is_none_or(|i| p["resolution"]["integrity"].as_str().is_none_or(|g| g == *i)))
        .map(|(id, p)| (id, &p["resolution"]["tarball"]))
        .chain(cache_pkgs.iter().map(|(id, p)| (id, &p["tarball"])));
    for (id, t) in recorded_tarballs {
        if let (Some((name, version)), Some(t)) = (parse_node_id(peers::split_node_id(id).0), t.as_str()) {
            if !remote::is_remote_version(&version) {
                regs.remember_tarball(&name, &version, t);
            }
        }
    }
    // a recorded package missing a dependency its manifest declares (a lock an earlier install wrote when that
    // dependency didn't resolve, or an earlier bitx recorded incompletely) isn't reused - it's resolved again, its
    // dependency with it. Else it's laid out without it, and Node finds whatever is hoisted in its place. Not the
    // dependencies the plan decides itself (workspace components, Bit's own, ones an override removes): bit.lock never
    // records those. (A frozen install changes no lock: the plan's invariant check reports it)
    // The entries' packages are fetched into the store first, to read what they declare: on a fresh machine (a CI runner,
    // a new clone) none is there yet, and an entry no manifest judged was reused as it was - laid out without the
    // dependency, the plan's invariant check then calling it a bitx bug. The install fetches them anyway (not a plan-only
    // or lockfile-only install, which fetches nothing: judged from what the store has)
    let mut cached = cached;
    // (the packages' manifests, read once for the pass: these entries' and the plan's heal below read the same ones)
    let manifests = PlanManifests::new(Store::open().ok());
    if !frozen {
        if let Ok(store) = Store::open() {
            if !plan_only && !lockfile_only {
                fetch_locked_into_store(&regs, &store, &cache_pkgs, accept_registry_integrity);
            }
            let removed: HashSet<&str> = overrides.iter().filter(|o| matches!(o.target, overrides::Target::Remove)).map(|o| o.dep.name.as_str()).collect();
            let decided = |name: &str| ws_packages.contains_key(name) || removed.contains(name) || matches!(name, "@teambit/legacy" | "@teambit/harmony") || crate::deps::core_aspects::is_core_aspect_package(name);
            let missing = entries_missing_dependencies(&cache_pkgs, &manifests, &decided);
            if !missing.is_empty() {
                crate::progress::log(&format!("install: bit.lock entries missing a declared dependency, resolved again: {}", missing.join(", ")));
                for id in &missing {
                    cache_pkgs.remove(id);
                    // (and not adopted back from bit.lock below)
                    if let Some(m) = cached["resolved"].as_object_mut() {
                        m.shift_remove(id);
                    }
                }
                lock_changed = true;
            }
        }
    }
    for (name, id) in cached["roots"].as_object().into_iter().flatten() {
        let Some(id) = id.as_str() else { continue };
        // a runtime pin that moved isn't reused
        if name == BIT_RUNTIME && parse_node_id(id).map(|(_, v)| v) != Some(bit_runtime_version()) {
            continue;
        }
        cache_roots.insert(name.clone(), id.to_string());
    }
    // the workspace's own dependencies (policy, root package.json): installed at the root like legacy
    let root_deps = workspace_root_deps(ws, &ws_packages)?;
    // every component's configured env: installed at the root when nothing else provides it (a component
    // not snapped yet, or snapped by bitx, whose stored package tree has its own packages only)
    let unsnapped_envs: Vec<String> = status_report
        .components
        .iter()
        .filter(|st| comps.iter().any(|c| c.id == st.id && c.version.is_none()))
        .filter_map(|st| st.issues.env.clone())
        .collect();
    let mut env_pkgs: BTreeMap<String, String> = BTreeMap::new();
    // every env version the components use (the root gets one; the others are found in the store by version when
    // the env runs - lint, format, compile, test)
    let mut env_versions: BTreeSet<(String, String)> = BTreeSet::new();
    for env in status_report.components.iter().filter(|st| comps.iter().any(|c| c.id == st.id)).filter_map(|st| st.issues.env.as_ref()) {
        let (id, ver) = ComponentId::parse_scoped(env);
        let pkg = component_package_name(&id);
        if let (Some(ver), false) = (ver, crate::deps::core_aspects::is_core_env(env) || ws_packages.contains_key(&pkg)) {
            // (an env snapped on a lane, `<hash>`: its package version is `0.0.0-<hash>`)
            let ver = if crate::hash::is_hash(&ver) { format!("0.0.0-{ver}") } else { ver };
            env_versions.insert((pkg.clone(), ver.clone()));
            env_pkgs.entry(pkg).or_insert(ver);
        }
    }
    // the range legacy's root manifest gives each package the components declare differently (dedupeDependencies): the
    // root's version satisfies it - `typescript: *` in most components and `^5.4.5` in one is TypeScript 5, not the
    // newest release `*` allows (7, without the JS API every TypeScript tool loads)
    let legacy_root_ranges = legacy_root_ranges(&status_report, &comps, &ws_packages, &root_deps);
    // roots nothing asks for anymore (an import was removed, a component deleted) drop out, and so do
    // versions a declared range no longer allows (a bumped range, a stale seeded lock)
    {
        let ids: HashSet<&ComponentId> = comps.iter().map(|c| &c.id).collect();
        let mut needed: HashSet<String> = HashSet::new();
        let mut ranges: HashMap<String, Vec<String>> = HashMap::new();
        // (and the Harmony apps' component versions, for the aspect check below only)
        let mut app_versions: HashMap<String, Vec<String>> = HashMap::new();
        // (a Harmony app's component versions - its aspects - are its own context's, aspects.rs: they don't move the root's)
        let app_types: BTreeSet<String> = comps.iter().flat_map(|c| aspects::workspace_app_types(&ws.root.join(&c.root_dir))).collect();
        let apps: HashSet<&ComponentId> = comps.iter().filter(|c| aspects::is_harmony_app(&ws.root.join(&c.root_dir), &app_types)).map(|c| &c.id).collect();
        for st in status_report.components.iter().filter(|st| ids.contains(&st.id)) {
            needed.extend(st.issues.ordered.packages.iter().map(|p| p.name.clone()));
            needed.extend(st.issues.missing_packages.iter().cloned());
            let app = apps.contains(&st.id);
            for p in st.issues.ordered.packages.iter().filter(|p| p.lifecycle != "peer") {
                ranges.entry(p.name.clone()).or_default().push(p.version.clone());
            }
            // components outside the workspace, installed as their packages (wanted_packages)
            for c in st.issues.ordered.components.iter().filter(|c| c.peer_range.is_none() && !c.version.is_empty()) {
                needed.insert(c.package_name.clone());
                let version = if crate::hash::is_hash(&c.version) { format!("0.0.0-{}", c.version) } else { c.version.clone() };
                if app {
                    app_versions.entry(c.package_name.clone()).or_default().push(version);
                    continue;
                }
                ranges.entry(c.package_name.clone()).or_default().push(version);
            }
        }
        for (name, range) in &root_deps {
            needed.insert(name.clone());
            ranges.entry(name.clone()).or_default().push(range.clone());
        }
        // an aspect's one copy (aspects.rs: every dependent gets it - the highest referenced) that every version the
        // components pin is at or below: the plan comes back to it whatever they pin. Dropped because no pin fits it,
        // each pin was resolved from the registry again on every install, with its packages, and then replaced by
        // this very copy (never recorded in bit.lock). A pin above it, or a range, is resolved as before
        let aspect_store = aspects::enabled(ws.config()?.as_ref()).then(|| Store::open().ok()).flatten();
        let aspect_copy = |name: &str, id: &str, v: &crate::semver::Semver| -> bool {
            let pins: Vec<&String> = ranges.get(name).into_iter().flatten().chain(app_versions.get(name).into_iter().flatten()).collect();
            !pins.is_empty()
                && pins.iter().all(|p| crate::semver::Semver::parse(p).is_some_and(|p| p <= *v))
                && aspect_store
                    .as_ref()
                    .zip(cache_pkgs.get(id).or_else(|| cache_pkgs.get(peers::split_node_id(id).0)).and_then(|p| p["integrity"].as_str()))
                    .is_some_and(|(st, i)| aspects::stored_aspect(st, i))
        };
        needed.extend(env_pkgs.keys().cloned());
            let before_ranges = cache_roots.len();
        // an overridden package's version is the override's, whatever components declare
        let overridden_names: HashSet<&str> = overrides.iter().filter(|o| o.parent.is_none()).map(|o| o.dep.name.as_str()).collect();
        cache_roots.retain(|name, id| {
            if overridden_names.contains(name.as_str()) {
                return true;
            }
            // a tarball's or a repository's: kept while a declared spec still names it (a range never does)
            if let Some((_, version)) = parse_node_id(id).filter(|(_, v)| remote::is_remote_version(v)) {
                let specs: Vec<&str> = cache_pkgs.get(id.as_str()).and_then(|e| e["specs"].as_array()).into_iter().flatten().filter_map(Value::as_str).collect();
                let names = |r: &String| remote::names(r, &version, &specs);
                return match root_deps.get(name) {
                    Some(policy) => names(policy),
                    None => ranges.get(name).is_none_or(|declared| declared.iter().any(names)),
                };
            }
            // (a remote spec: never this registry version)
            let fits = |r: &String, v: &crate::semver::Semver| remote::RemoteSpec::parse(r).is_none() && range::Range::parse(r).is_none_or(|r| r.satisfies(v));
            let Some(v) = parse_node_id(id).and_then(|(_, v)| crate::semver::Semver::parse(&v)) else { return true };
            // the workspace policy sets the root's version (legacy: the root importer's direct dependency), over
            // what components not snapped since still declare - e.g. a merge bumped it
            if let Some(policy) = root_deps.get(name) {
                return fits(policy, &v);
            }
            if aspect_copy(name, id, &v) {
                return true;
            }
            // (several ranges: the one legacy's root manifest has)
            if let Some(r) = legacy_root_ranges.get(name).and_then(|r| range::Range::parse(r)) {
                return r.satisfies(&v);
            }
            // the root holds one version (components that pin another get their own copy): the one an earlier install
            // chose stays while a component still declares a range it fits; a range bumped everywhere drops it
            ranges.get(name).is_none_or(|declared| declared.iter().any(|r| fits(r, &v)))
        });
        if cache_roots.len() != before_ranges {
            lock_changed = true;
        }
        let before = cache_roots.len();
        let runtime_used = comps.iter().any(|c| c.version.as_ref().and_then(|v| v.env()).is_some_and(|e| uses_bit_framework(&e)))
            || unsnapped_envs.iter().any(|e| uses_bit_framework(e));
        cache_roots.retain(|name, _| needed.contains(name) || (name == BIT_RUNTIME && runtime_used && full_runtime()));
        if cache_roots.len() != before {
            lock_changed = true;
        }
    }
    // only what the roots reach
    // override targets resolved earlier (bit.lock's packages.overrides), for the overrides still configured
    let mut cache_overrides: BTreeMap<String, String> = overrides
        .iter()
        .filter_map(|o| cached["overrides"][o.key.as_str()].as_str().map(|id| (o.key.clone(), id.to_string())))
        .collect();
    if cached["overrides"].as_object().map_or(0, |m| m.len()) != cache_overrides.len() {
        lock_changed = true;
    }
    let mut reach: Vec<String> = cache_roots.values().chain(cache_overrides.values()).cloned().collect();
    // a component's own range the root's version doesn't satisfy keeps the version resolved for it (linked in the
    // component's node_modules): the newest recorded one that satisfies it
    // and every env version the components use
    for (pkg, ver) in &env_versions {
        let at = format!("{pkg}@{ver}");
        if let Some(id) = cache_pkgs.keys().find(|id| *id == &at || id.starts_with(&format!("{at}("))) {
            reach.push(id.clone());
        }
    }
    for (_, name, _, r) in own_ranges(&status_report, &comps, &ws_packages, &root_deps, env_rooted) {
        let fits = |id: &str| parse_node_id(id).and_then(|(n, v)| (n == name).then_some(v)).and_then(|v| crate::semver::Semver::parse(&v)).filter(|v| r.satisfies(v));
        if cache_roots.get(&name).is_some_and(|id| fits(id).is_some()) {
            continue;
        }
        if let Some((id, _)) = cache_pkgs.keys().filter_map(|id| fits(id).map(|v| (id, v))).max_by(|a, b| a.1.cmp(&b.1)) {
            reach.push(id.clone());
        }
    }
    // ...and the versions of components outside the workspace a component depends on that the root's aren't (resolved for
    // its node_modules, wanted_packages): kept, or every install resolves them from the registry again
    for st in status_report.components.iter().filter(|st| comps.iter().any(|c| c.id == st.id)) {
        for d in st.issues.ordered.components.iter().filter(|d| d.peer_range.is_none() && !d.version.is_empty() && !ws_packages.contains_key(&d.package_name)) {
            let version = if crate::hash::is_hash(&d.version) { format!("0.0.0-{}", d.version) } else { d.version.clone() };
            let at = format!("{}@{version}", d.package_name);
            if let Some(id) = cache_pkgs.keys().find(|id| **id == at || id.starts_with(&format!("{at}("))) {
                reach.push(id.clone());
            }
        }
    }
    // ...and a published version of a workspace aspect a component declares itself (a Harmony app's own pin, aspects.rs):
    // the lock keeps it, so the next install needn't resolve it again
    // (whether a workspace component is an aspect, read once per component: many components depend on each)
    let mut is_aspect: HashMap<&str, bool> = HashMap::new();
    for st in status_report.components.iter().filter(|st| comps.iter().any(|c| c.id == st.id)) {
        let declared = st.issues.ordered.packages.iter().filter(|p| p.lifecycle != "peer").map(|p| (&p.name, &p.version)).chain(st.issues.ordered.components.iter().map(|d| (&d.package_name, &d.version)));
        for (name, spec) in declared {
            let Some(c) = ws_packages.get(name) else { continue };
            let Some(r) = range::Range::parse(spec) else { continue };
            if workspace_provides(c, spec) || !*is_aspect.entry(c.root_dir.as_str()).or_insert_with(|| aspects::workspace_component_is_aspect(&ws.root.join(&c.root_dir), None)) {
                continue;
            }
            let fits = |id: &str| parse_node_id(id).and_then(|(n, v)| (n == *name).then_some(v)).and_then(|v| crate::semver::Semver::parse(&v)).filter(|v| r.satisfies(v));
            if let Some((id, _)) = cache_pkgs.keys().filter_map(|id| fits(id).map(|v| (id, v))).max_by(|a, b| a.1.cmp(&b.1)) {
                reach.push(id.clone());
            }
        }
    }
    let mut keep: BTreeSet<String> = BTreeSet::new();
    while let Some(id) = reach.pop() {
        if !keep.insert(id.clone()) {
            continue;
        }
        // a root recorded with its peers (`x@1.0.0(react@18.3.1)`) reaches the package entry, which is kept by its
        // plain id: else every install drops it and resolves the root again
        let base = peers::split_node_id(&id).0;
        if base != id && cache_pkgs.contains_key(base) {
            reach.push(base.to_string());
        }
        for d in cache_pkgs.get(&id).and_then(|p| p["deps"].as_array()).into_iter().flatten() {
            if let Some(d) = d.as_str() {
                reach.push(d.to_string());
            }
        }
    }
    cache_pkgs.retain(|id, _| keep.contains(id));
    let peer_store = Store::open().ok();
    // `"aspectsAsPeers": false` after an install with it on: a package whose recorded dependency on a workspace component
    // is a version its manifest doesn't ask for (the aspect rule linked it to the component) is resolved again, so it
    // gets the version it pins
    let aspects_off = !aspects::enabled(ws.config()?.as_ref());
    let mut relinked_by_rule: Vec<String> = Vec::new();
    for (id, p) in cache_pkgs.iter_mut() {
        // the package's manifest, from the store (content-addressed by the recorded integrity)
        let manifest = |integrity: Option<&str>| {
            peer_store
                .as_ref()
                .zip(integrity)
                .filter(|(st, i)| st.has(i))
                .and_then(|(st, i)| st.path_for(i).ok())
                .and_then(|d| fs::read(d.join("package.json")).ok())
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        };
        // entries recorded before bit.lock kept peers: read once, then recorded
        if p.get("peers").is_none() {
            if let Some(m) = manifest(p["integrity"].as_str()) {
                record_peers(p, &m);
                lock_changed = true;
            }
        }
        // several versions of one dependency (merged peer variants): healed, and recorded
        let recorded = p["integrity"].as_str().map(String::from);
        if heal_lock_entry(p, || manifest(recorded.as_deref())) {
            lock_changed = true;
        }
        if aspects_off {
            let m = manifest(recorded.as_deref());
            let asks_other = |d: &str| {
                let Some((name, ver)) = parse_node_id(d).filter(|(n, _)| ws_packages.contains_key(n)) else { return false };
                let spec = m.as_ref().and_then(|m| m["dependencies"][&name].as_str().or(m["optionalDependencies"][&name].as_str()));
                spec.and_then(range::Range::parse).zip(crate::semver::Semver::parse(&ver)).is_some_and(|(r, v)| !r.satisfies(&v))
            };
            if p["deps"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).any(asks_other) {
                relinked_by_rule.push(id.clone());
                continue;
            }
        }
        adopt_locked(id, p, &mut integrity, &mut bins, &mut foreign, &mut edges, &mut aliases, &mut peer_ranges, &mut recorded_peers);
    }
    for id in &relinked_by_rule {
        cache_pkgs.remove(id);
        lock_changed = true;
    }
    duplicate_name_aliases(&edges, &integrity, &regs, peer_store.as_ref(), &mut aliases);
    let mut env_wanted: Vec<(String, String)> = Vec::new();
    // env-declared versions that aren't the root's, nothing known satisfies: resolved for those components' own
    // node_modules (an env's @types/node 12.20.4 where most components' envs have 22)
    let mut env_own: Vec<(String, String)> = Vec::new();
    // what the components get from their env (source "env": @types/*, the tester…), unless the workspace policy
    // pins it: the version most workspace components declare, like legacy's root - not the one most recorded
    // graphs happened to resolve (only snapped components have one, and newer ones dominate)
    {
        let mut declared: HashMap<String, HashMap<String, usize>> = HashMap::new();
        let ids: HashSet<&ComponentId> = comps.iter().map(|c| &c.id).collect();
        for st in status_report.components.iter().filter(|st| ids.contains(&st.id)) {
            for p in st.issues.ordered.packages.iter().filter(|p| p.source == "env" && p.lifecycle != "peer" && !p.version.is_empty()) {
                *declared.entry(p.name.clone()).or_default().entry(p.version.clone()).or_default() += 1;
            }
        }
        // the versions known to this install: recorded graphs, current roots, bit.lock's resolved packages
        let known: Vec<String> = edges.keys().chain(edges.values().flatten()).chain(root_votes.values().flat_map(|v| v.keys())).chain(cache_pkgs.keys()).cloned().collect();
        for (name, specs) in declared {
            if root_deps.contains_key(&name) {
                continue;
            }
            let candidates: BTreeSet<&String> = known.iter().filter(|id| parse_node_id(id).is_some_and(|(n, _)| n == name)).collect();
            let mut votes: BTreeMap<String, usize> = BTreeMap::new();
            let mut unresolved: Vec<(String, usize)> = Vec::new();
            for (spec, n) in specs {
                let Some(r) = range::Range::parse(&spec) else { continue };
                // the highest known version the declaration allows
                let best = candidates
                    .iter()
                    .filter_map(|id| parse_node_id(id).and_then(|(_, v)| crate::semver::Semver::parse(&v)).filter(|v| r.satisfies(v)).map(|v| (v, *id)))
                    .max_by(|a, b| a.0.cmp(&b.0));
                match best {
                    Some((_, id)) => *votes.entry(id.clone()).or_default() += n,
                    None => unresolved.push((spec, n)),
                }
            }
            let top_known = votes.values().copied().max().unwrap_or(0);
            let top = unresolved.iter().max_by_key(|(_, n)| *n).filter(|(_, n)| *n > top_known).map(|(spec, _)| spec.clone());
            env_own.extend(unresolved.iter().filter(|(spec, _)| Some(spec) != top.as_ref()).map(|(spec, _)| (name.clone(), spec.clone())));
            match unresolved.iter().max_by_key(|(_, n)| *n) {
                // the most declared version isn't installed or locked yet: resolved from the registry
                Some((spec, n)) if *n > top_known => {
                    root_votes.remove(&name);
                    env_wanted.push((name, spec.clone()));
                }
                _ if !votes.is_empty() => {
                    root_votes.insert(name, votes);
                }
                _ => {}
            }
        }
    }
    // the workspace policy's own dependencies are the root's (legacy: the root importer's direct dependencies):
    // a root version its range doesn't allow - what components' stored graphs vote for, a lock entry - goes, so
    // the range is resolved (e.g. a merge bumped the policy)
    for (name, range) in &root_deps {
        let Some(r) = range::Range::parse(range) else { continue };
        if let Some(votes) = root_votes.get_mut(name) {
            votes.retain(|id, _| parse_node_id(id).and_then(|(_, v)| crate::semver::Semver::parse(&v)).is_some_and(|v| r.satisfies(&v)));
            if votes.is_empty() {
                root_votes.remove(name);
            }
        }
    }
    for (name, id) in &cache_roots {
        let votes = root_votes.entry(name.clone()).or_default();
        if votes.is_empty() {
            votes.insert(id.clone(), 1);
        }
    }
    // a locked version nothing describes (a lock root without a `resolved` entry, a dependency recorded without an
    // integrity) whose copy is already here is described from it, without the registry: from the store's copy (its
    // integrity known: recorded in bit.lock), else from the `.pnpm` node an earlier install laid out - used only when
    // the registry can't be reached (offline: else its lookup fails, and the install with it)
    let mut from_install: BTreeMap<String, Vec<String>> = BTreeMap::new();
    {
        let store = Store::open().ok();
        let mut described: HashSet<String> = edges.keys().chain(cache_pkgs.keys()).map(|k| peers::split_node_id(k).0.to_string()).collect();
        let mut queue: Vec<String> = cache_roots.values().map(|id| peers::split_node_id(id).0.to_string()).collect();
        queue.extend(edges.values().flatten().map(|d| peers::split_node_id(d).0.to_string()).filter(|d| !integrity.contains_key(d)));
        queue.retain(|id| !described.contains(id));
        while let Some(id) = queue.pop() {
            if !described.insert(id.clone()) {
                continue;
            }
            // its dependencies the lock describes (left out above: nothing the lock describes reached them)
            if let Some(p) = cached["resolved"].get(id.as_str()).filter(|p| p.is_object() && !relinked_by_rule.contains(&id)) {
                adopt_locked(&id, p, &mut integrity, &mut bins, &mut foreign, &mut edges, &mut aliases, &mut peer_ranges, &mut recorded_peers);
                queue.extend(p["deps"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).map(|d| peers::split_node_id(d).0.to_string()));
                cache_pkgs.insert(id, p.clone());
                continue;
            }
            let Some((name, ver)) = parse_node_id(&id).filter(|(n, v)| ws_packages.get(n).is_none_or(|c| !workspace_provides(c, v))) else { continue };
            let known = integrity.get(&id).cloned().or_else(|| cached["integrity"][id.as_str()].as_str().map(String::from));
            let Some((manifest, deps)) = describe_installed(&nm_dir, store.as_ref(), known.as_deref(), &name, &ver) else { continue };
            queue.extend(deps.iter().cloned());
            let Some(i) = known else {
                from_install.insert(id, deps);
                continue;
            };
            let has_bin = !manifest["bin"].is_null() && manifest["bin"] != json!({});
            let mut v = json!({ "integrity": i, "deps": deps, "hasBin": has_bin });
            // a copy laid out without one of its dependencies (an install that couldn't resolve it) describes it
            // incompletely: left to the registry, which resolves it again with every dependency
            if !missing_dependencies(&manifest, &v).is_empty() {
                continue;
            }
            record_peers(&mut v, &manifest);
            for k in ["os", "cpu", "libc"] {
                if !manifest[k].is_null() {
                    v[k] = manifest[k].clone();
                }
            }
            adopt_locked(&id, &v, &mut integrity, &mut bins, &mut foreign, &mut edges, &mut aliases, &mut peer_ranges, &mut recorded_peers);
            cache_pkgs.insert(id, v);
            lock_changed = true;
        }
    }
    // aspects: one copy per workspace (aspects.rs) - before anything is wanted, so no other version of one is resolved
    // (a package not in the store yet is fetched to read it: whether it's an aspect is decided in this planning, as the
    // install fetches it anyway - a fresh machine (a CI pod, bitx sign) plans once, not again once it's fetched)
    let detector_downloader = Downloader::new();
    let detector_store = Store::open().ok();
    let aspect_detector = match (&detector_store, plan_only || lockfile_only) {
        (Some(store), false) => aspects::Detector::fetching(Box::new(|name: &str, version: &str, integrity: &str| {
            detector_downloader.fetch_into_store(&regs, store, name, version, integrity, false).is_ok()
        })),
        _ => aspects::Detector::new(),
    };
    let aspect_exempt: HashSet<String> = env_versions
        .iter()
        .map(|(p, _)| p.clone())
        .chain(env_pkgs.keys().cloned())
        .chain([BIT_RUNTIME.to_string(), "@teambit/harmony".to_string(), "@teambit/legacy".to_string()])
        .collect();
    let t_aspects = Instant::now();
    let mut aspect_rule = aspect_rule_for(ws, &aspect_detector, &comps, &status_report, &edges, &root_votes, &integrity, &foreign, &root_deps, &aspect_exempt);
    let (fetched, fetch_failed) = aspect_detector.fetch_stats();
    crate::progress::log(&format!("install: aspects read: {fetched} packages fetched to read ({fetch_failed} failed) in {} ms", t_aspects.elapsed().as_millis()));
    {
        let applied = aspects::apply(&aspect_rule, &mut edges, &mut root_votes, &mut graphs, &mut cache_pkgs, &mut cache_roots);
        lock_changed |= applied.lock_changed;
        report.aspects_deduped.extend(applied.collapsed);
    }
    // a lock root whose dependencies nothing records - no stored graph describes it, bit.lock has no `resolved`
    // entry (a lock written before its subtree was recorded): resolved again at its locked version, else it would
    // be installed without its dependencies. Roots a graph or the lock describes are left as they are
    let described: HashSet<&str> = edges.keys().map(|k| peers::split_node_id(k).0).chain(cache_pkgs.keys().map(|k| peers::split_node_id(k).0)).collect();
    let undescribed: Vec<(String, String)> = cache_roots
        .iter()
        .filter(|(name, id)| !described.contains(peers::split_node_id(id).0) && root_votes.get(*name).is_some_and(|v| v.len() == 1 && v.contains_key(*id)))
        .filter_map(|(name, id)| parse_node_id(peers::split_node_id(id).0).map(|(_, v)| (name.clone(), v)))
        .collect();
    for (name, _) in &undescribed {
        root_votes.remove(name);
    }
    let known: Vec<&String> = edges.keys().chain(edges.values().flatten()).chain(root_votes.values().flat_map(|v| v.keys())).collect();
    let (mut wanted, missing_by_comp, mut own_extras, mut env_set_only) = wanted_packages(&status_report, &comps, &root_votes, &ws_packages, &root_deps, &known, &legacy_root_ranges, &repo_locks::versions(&ws.root), env_rooted);
    for w in env_own {
        if !wanted.contains(&w) {
            wanted.push(w.clone());
        }
        own_extras.insert(w);
    }
    for (name, ver) in &undescribed {
        match wanted.iter_mut().find(|(n, _)| n == name) {
            Some(w) => w.1 = ver.clone(),
            None => wanted.push((name.clone(), ver.clone())),
        }
    }
    // an env version no installed node provides: resolved too (not for the root - its version stays)
    for (pkg, ver) in &env_versions {
        let at = format!("{pkg}@{ver}");
        let installed = known.iter().any(|id| **id == at || id.starts_with(&format!("{at}(")));
        // (the root's own version, when nothing has one yet, is wanted below with the root's - not when a graph already
        // provides another version: then nothing below wants it, and the env's root would have no env)
        let other_version = known.iter().any(|id| parse_node_id(id).is_some_and(|(n, _)| n == *pkg));
        let for_root = !root_votes.contains_key(pkg) && !other_version && env_pkgs.get(pkg) == Some(ver);
        if !installed && !for_root && !wanted.iter().any(|(n, r)| n == pkg && r == ver) {
            wanted.push((pkg.clone(), ver.clone()));
            own_extras.insert((pkg.clone(), ver.clone()));
        }
    }
    // the env-declared versions nothing provides yet, then the envs' own peers (legacy's mergeEnvPeersToRoot), then
    // the workspace policy's
    let mut root_wanted: Vec<(String, String)> = env_wanted.clone();
    // (an env this install installs: read from the store now, its peers planned with everything else)
    let env_store_dir = |name: &str, version: &str| -> Option<PathBuf> {
        let store = detector_store.as_ref()?;
        let at = if crate::hash::is_hash(version) { format!("0.0.0-{version}") } else { version.to_string() };
        let recorded = integrity.get(&format!("{name}@{at}")).cloned();
        store_package_dir(&regs, &detector_downloader, store, name, version, recorded.as_deref())
    };
    let env_dir: Option<&dyn Fn(&str, &str) -> Option<PathBuf>> = if plan_only || lockfile_only { None } else { Some(&env_store_dir) };
    let t_envs = Instant::now();
    let EnvRootPeers { peers: env_peers, supported: env_supported, overrides: mut env_overrides, unplanned: envs_unplanned } = env_peers_to_root(ws, &status_report, &comps, &ws_packages, &root_deps, env_dir);
    // (--lockfile-only plans from the envs that are laid out; what a graph recorded is judged by the envs' overrides
    // wherever they are, as an install judges it)
    if lockfile_only && envs_unplanned {
        env_overrides = env_peers_to_root(ws, &status_report, &comps, &ws_packages, &root_deps, Some(&env_store_dir)).overrides;
    }
    // (legacy's resolveEnvPeersFromRoot, true unless configured)
    if ws.config()?.is_some_and(|c| c["teambit.dependencies/dependency-resolver"]["resolveEnvPeersFromRoot"] == false) {
        env_overrides.clear();
    }
    crate::progress::log(&format!("install: envs' peers read in {} ms{}", t_envs.elapsed().as_millis(), if envs_unplanned { " (an env not in the store yet)" } else { "" }));
    // (and an env whose components get their peers from its root, unread when this pass planned: EnvRoots)
    if env_rooted.unplanned() {
        let unread: Vec<&str> = env_rooted.versions.iter().filter(|(_, p)| p.is_none()).map(|(e, _)| e.as_str()).collect();
        crate::progress::log(&format!("install: envs not installed yet, their components' peers planned once they are: {}", unread.join(", ")));
    }
    report.envs_unplanned = envs_unplanned || env_rooted.unplanned();
    let peers_new: Vec<(String, String)> = env_peers.into_iter().filter(|(n, _)| !root_wanted.iter().any(|(w, _)| w == n)).collect();
    // a root version of an env peer outside what the envs support - and what no component declares a range for itself
    // - goes, so the env's version is resolved: stored graphs recorded user-event 14.6.15, every env (and component)
    // now asks for ^13.5.0. Kept, it was the only version the peer plan had, so the workspace got it, reported as a
    // conflict - though 13.5.x satisfies everyone
    for (name, _) in &peers_new {
        let ranges: Vec<range::Range> = env_supported.get(name).into_iter().flatten().filter_map(|r| range::Range::parse(r)).collect();
        let Some(votes) = root_votes.get_mut(name).filter(|_| !ranges.is_empty()) else { continue };
        // (a range a component declares - not the peer range its env gives it, nor the version detected from what's
        // installed (`auto`: the very version in question) - keeps the versions it allows. Under rootComponents, any
        // version a component on an env not peering it declares: the envs peering it give it from their roots, the
        // workspace root's is the others' - their sass-loader 13.3.2, one env's ^16.0.8 in its root only)
        let own: Vec<range::Range> = status_report
            .components
            .iter()
            .flat_map(|st| {
                let elsewhere = env_rooted.on && !env_rooted.peer_set(st).iter().any(|(n, _)| n == name);
                st.issues.ordered.packages.iter().map(move |p| (p, elsewhere))
            })
            .filter(|(p, elsewhere)| p.name == *name && !p.version.is_empty() && (*elsewhere || (p.source != "auto" && (p.source != "env" || p.lifecycle != "peer"))))
            .filter_map(|(p, _)| range::Range::parse(&p.version))
            .collect();
        let keep = |v: &crate::semver::Semver| ranges.iter().all(|r| r.satisfies(v)) || own.iter().any(|r| r.satisfies(v));
        votes.retain(|id, _| parse_node_id(peers::split_node_id(id).0).and_then(|(_, v)| crate::semver::Semver::parse(&v)).is_some_and(|v| keep(&v)));
        if votes.is_empty() {
            root_votes.remove(name);
        }
    }
    // an env peer the root has at another version only because a component's peer range resolved it (to the newest it
    // allows: react 19.3.1) before the env's env.jsonc was read - a first install, which installs the env itself - is
    // the env's version (react 19.2.4), as legacy's build capsule installs it: else react-dom, which no component
    // imports, gets the env's version and react another, and React refuses to render. Never a version a snapped
    // component's graph records, nor one a component declares a range for that the env's version is outside of.
    for (name, version) in &peers_new {
        let (Some(votes), Some(v)) = (root_votes.get(name), crate::semver::Semver::parse(version)) else { continue };
        if direct_in_graph.contains(name) || votes.keys().any(|id| parse_node_id(peers::split_node_id(id).0).is_some_and(|(_, at)| at == *version)) {
            continue;
        }
        let declared = status_report.components.iter().flat_map(|st| st.issues.ordered.packages.iter()).filter(|p| p.name == *name && !p.version.is_empty());
        if declared.clone().all(|p| range::Range::parse(&p.version).is_some_and(|r| r.satisfies(&v))) {
            root_votes.remove(name);
        }
    }
    let env_peer_names: HashSet<String> = peers_new.iter().map(|(n, _)| n.clone()).collect();
    root_wanted.extend(peers_new);
    root_wanted.extend(root_deps.iter().map(|(n, r)| (n.clone(), r.clone())));
    // (a component's own config pin is its own: on a first install, with no root version yet, it's resolved next to
    // the policy's, for that component's node_modules)
    let config_pins: HashSet<(String, String)> = own_ranges(&status_report, &comps, &ws_packages, &root_deps, env_rooted).into_iter().map(|(_, n, raw, _)| (n, raw)).collect();
    // (a declared range that an exact version is outside of)
    let excludes = |declared: &str, version: &str| match (range::Range::parse(declared), crate::semver::Semver::parse(version)) {
        (Some(r), Some(v)) => !r.satisfies(&v),
        _ => false,
    };
    let mut env_rooted_peers: Vec<(String, String)> = Vec::new();
    // (rootComponents: the versions components on an env that doesn't peer a package declare for it)
    let wanted_elsewhere: HashSet<(String, String)> = if env_rooted.on {
        status_report
            .components
            .iter()
            .flat_map(|st| {
                let peers: HashSet<String> = env_rooted.peer_set(st).into_iter().map(|(n, _)| n).collect();
                st.issues.ordered.packages.iter().filter(move |p| !p.version.is_empty() && !peers.contains(&p.name)).map(|p| (p.name.clone(), p.version.clone()))
            })
            .collect()
    } else {
        HashSet::new()
    };
    for (name, range) in &root_wanted {
        if root_votes.contains_key(name) {
            continue;
        }
        // (the highest version components elsewhere declare: the root's)
        let elsewhere = wanted_elsewhere.iter().filter(|(n, _)| n == name).map(|(_, v)| v.clone()).max_by(|a, b| crate::semver::Semver::parse(a).cmp(&crate::semver::Semver::parse(b)).then(a.cmp(b)));
        // the policy's range, over a version components want (legacy: the policy sets it for all) - never over a
        // component's own (an env's root's compiler 6.0.0 stays wanted beside the policy's 5.0.0)
        match wanted.iter_mut().find(|(n, r)| n == name && !env_set_only.contains(&(n.clone(), r.clone()))) {
            Some(w) if w.1 != *range && config_pins.contains(&(name.clone(), w.1.clone())) => {
                own_extras.insert((name.clone(), w.1.clone()));
                wanted.push((name.clone(), range.clone()));
            }
            // (rootComponents: the components' version stays the root's - the env's components get its version from
            // its root, resolved for them, never the root's: sass-loader 13.3.2 at the root, the env's ^16.0.8 in its)
            Some(w) if env_peer_names.contains(name) && elsewhere.as_ref().is_some_and(|v| v != range) => {
                w.1 = elsewhere.clone().unwrap_or_default();
                env_rooted_peers.push((name.clone(), range.clone()));
            }
            // an env's peer version the components' own declared range doesn't allow (react-env's react 19.2.4, a
            // component now declaring ^19.3.0): the components' range is resolved too, and the peer plan takes the one
            // version every constraint allows (19.3.1: the component's range and the env's supportedRange) - as pnpm
            // resolves a specifier again when its lockfile's version no longer satisfies it. Replacing it with the
            // env's version kept the old one, reported as a peer conflict
            Some(w) if w.1 != *range && env_peer_names.contains(name) && excludes(&w.1, range) => {
                own_extras.insert((name.clone(), w.1.clone()));
                wanted.push((name.clone(), range.clone()));
            }
            Some(w) => w.1 = range.clone(),
            None => wanted.push((name.clone(), range.clone())),
        }
    }
    // (the root's own range, the same as an env's root's: the root's)
    for (name, range) in root_wanted.iter().filter(|(n, _)| !root_votes.contains_key(n)) {
        let pair = (name.clone(), range.clone());
        if env_set_only.remove(&pair) {
            own_extras.remove(&pair);
        }
    }
    for pair in env_rooted_peers {
        if !wanted.contains(&pair) {
            wanted.push(pair.clone());
        }
        own_extras.insert(pair.clone());
        env_set_only.insert(pair);
    }
    // envs nothing provides yet (no version of the package anywhere in the install)
    let provided: HashSet<String> = edges.keys().chain(edges.values().flatten()).filter_map(|id| parse_node_id(id).map(|(n, _)| n)).collect();
    for (name, ver) in &env_pkgs {
        // (another version of the env, wanted above for the components on it, isn't the root's: this one still is)
        if !root_votes.contains_key(name) && !provided.contains(name) && !wanted.iter().any(|(n, r)| n == name && !own_extras.contains(&(n.clone(), r.clone()))) {
            wanted.push((name.clone(), ver.clone()));
        }
    }
    // Bit's own @teambit/legacy (and @teambit/harmony, unless the policy pins it) is never resolved for a component that
    // declares it (Bit's repository's teambit.harmony/bit records @teambit/legacy 2.1.0): legacy drops it from every
    // component's manifest (WorkspaceManifestFactory) and overrides both to "-" (removedCoreDependencyOverrides), and
    // the runtime's copies are linked at the root
    if !full_runtime() && !is_bitx_tool_install(&ws.root) {
        let forced = ws.config()?.is_some_and(|c| harmony_in_policy(&c));
        wanted.retain(|(name, _)| !bit_owns_root(name, forced));
    }
    // Bit's framework, for components built on it (aspects, Bit envs): they use its core aspects without
    // declaring them, so the workspace gets a pinned runtime like any dependency (no global bit needed)
    let needs_runtime = comps.iter().any(|c| c.version.as_ref().and_then(|v| v.env()).is_some_and(|e| uses_bit_framework(&e)))
        || unsnapped_envs.iter().any(|e| uses_bit_framework(e))
        // a capsule install (bitx sign): every component gets them, as legacy links Bit's core aspects into each
        // capsule (a node component importing `@teambit/component` compiles there, and its schema resolves it)
        || capsule_install();
    if needs_runtime && full_runtime() && !root_votes.contains_key(BIT_RUNTIME) {
        wanted.push((BIT_RUNTIME.to_string(), bit_runtime_version()));
    }
    // likewise a package the plan reaches only as some package's dependency, with nothing recording its own
    // dependencies (a version an earlier resolve reused because a graph named it as a neighbour): resolved at its
    // version, for its dependencies only - not a root. Else it's installed bare and Node finds whatever is hoisted in
    // its place (execa 10 for a package declaring execa ^5, mdast-util-from-markdown 0.8 for one declaring ^2)
    let mut describe_only = undescribed_dependencies(&edges, &described, &integrity, &ws_packages);
    // ...and the stored graphs' entries resolved again (`reresolve`: their packages and edges dropped as loaded) that
    // only a root vote names - a component's direct dependency - and nothing describes yet
    for (name, version) in reresolve.keys().filter_map(|k| parse_node_id(k)) {
        let id = format!("{name}@{version}");
        let planned = root_votes.values().flat_map(|v| v.keys()).any(|n| peers::split_node_id(n).0 == id);
        if planned && !described.contains(id.as_str()) && !integrity.contains_key(&id) && !describe_only.contains(&(name.clone(), version.clone())) {
            describe_only.push((name, version));
        }
    }
    describe_only.retain(|d| !wanted.contains(d));
    wanted.extend(describe_only.iter().cloned());
    wanted.retain(|w| !(own_extras.contains(w) && aspect_rule.is_aspect(&w.0)));
    for (_, name, spec) in &aspect_rule.unresolved_pins {
        let w = (name.clone(), spec.clone());
        if !wanted.contains(&w) {
            wanted.push(w.clone());
        }
        own_extras.insert(w);
    }
    if frozen && !wanted.is_empty() {
        let list: Vec<String> = wanted.iter().take(8).map(|(n, r)| format!("{n}@{r}")).collect();
        bail!("bit.lock is out of date: {} package(s) would be resolved ({}{}). run {BIT} install and commit bit.lock", wanted.len(), list.join(", "), if wanted.len() > 8 { ", …" } else { "" });
    }
    // manifest mode: the versions this install resolves for imports nothing declared yet (written by the pass below)
    let mut resolved_now: HashMap<String, String> = HashMap::new();
    if !wanted.is_empty() {
        let t_res = Instant::now();
        let mut existing: HashMap<String, Vec<(String, String)>> = HashMap::new();
        // a lock root resolved again because nothing records its dependencies is looked up, not reused: reusing the
        // id a graph only names as a neighbour records nothing, and every install would resolve it again
        let refetch: HashSet<String> = undescribed.iter().chain(&describe_only).map(|(n, v)| format!("{n}@{v}")).collect();
        for id in edges.keys().chain(edges.values().flatten()).chain(root_votes.values().flat_map(|v| v.keys())) {
            if refetch.contains(peers::split_node_id(id).0) {
                continue;
            }
            if let Some((n, v)) = parse_node_id(id) {
                let e = existing.entry(n).or_default();
                if !e.iter().any(|(_, i)| i == id) {
                    e.push((v, id.clone()));
                }
            }
        }
        crate::progress::phase(format!("resolving {} packages from the registry", wanted.len()), 0);
        crate::progress::log(&format!("install: resolving {}", wanted.iter().take(20).map(|(n, r)| format!("{n}@{r}")).collect::<Vec<_>>().join(", ")));
        let age = age_policy(ws)?;
        let mut r = resolve::resolve(&wanted, &existing, &prefer, &regs, &Downloader::new(), &age, &overrides, &kept_roots(&root_votes))?;
        // a locked version the registry was asked to describe that an earlier install laid out: offline, that copy
        if !r.unreachable.is_empty() {
            let name_of = |f: &String| f.split(": ").next().unwrap_or_default().to_string();
            let unreachable: HashSet<String> = r.unreachable.iter().map(name_of).collect();
            let covered: Vec<String> = unreachable
                .iter()
                // (a wanted root, every one of its asks covered - not a transitive dependency, which no `wanted` entry
                // names: "all of none" covered it, and its failure was dropped with an incomplete bit.lock written)
                .filter(|n| {
                    let asks: Vec<&(String, String)> = wanted.iter().filter(|(w, _)| w == *n).collect();
                    !asks.is_empty() && asks.iter().all(|(w, v)| refetch.contains(&format!("{w}@{v}")) && from_install.contains_key(&format!("{w}@{v}")))
                })
                .cloned()
                .collect();
            let mut stack: Vec<String> = wanted.iter().filter(|(w, _)| covered.contains(w)).map(|(w, v)| format!("{w}@{v}")).collect();
            while let Some(id) = stack.pop() {
                let Some(deps) = from_install.remove(&id) else { continue };
                stack.extend(deps.iter().cloned());
                edges.entry(id.clone()).or_default().extend(deps);
                // (a lock root stays the root)
                if let Some(nv) = parse_node_id(&id).filter(|nv| undescribed.contains(nv)) {
                    root_votes.entry(nv.0).or_default().insert(id.clone(), 1);
                }
            }
            r.unreachable.retain(|f| !covered.contains(&name_of(f)));
        }
        // a registry that didn't answer (offline): nothing changes - no layout, no bit.lock - and the install fails, as
        // when a download fails; a layout without those packages would remove what the last install linked
        if !r.unreachable.is_empty() {
            report.failures.extend(r.unreachable.iter().map(|f| format!("couldn't resolve {f}")));
            report.fetch_failed = true;
            return Ok(report);
        }
        // (packages resolved only for their dependencies stay where the plan has them: not roots)
        r.picked.retain(|(n, range, _)| !describe_only.contains(&(n.clone(), range.clone())));
        // known-bad versions block before anything is linked (OSV: malicious packages + advisories)
        crate::progress::log(&format!("install: {} packages looked up on the registry in {} ms", r.packages.len(), t_res.elapsed().as_millis()));
        crate::progress::phase(format!("checking {} new packages for known issues", r.packages.len()), 0);
        // (a file remote's components are private packages: not sent to OSV)
        let osv = osv::check(&r.packages.values().filter(|p| !regs.scope_packages().owns(&p.name) && !remote::is_remote_version(&p.version)).map(|p| (p.name.clone(), p.version.clone())).collect::<Vec<_>>());
        if !osv.malicious.is_empty() {
            let list: Vec<String> = osv.malicious.iter().map(|(p, ids)| format!("{p} ({})", ids.join(", "))).collect();
            bail!("refusing to install known-malicious versions: {}\nnothing was installed or recorded; pin a safe version of these packages", list.join("; "));
        }
        report.vulnerable = osv.vulnerable;
        report.osv_unavailable = osv.unavailable;
        report.held_back = r.held_back.clone();
        // packages the registry couldn't answer for: reported, the rest installed (like an unpublished version) - but
        // bitx's own installs in ~/.bitx (Bit's runtime, the default preview) must be complete: they fail, as a
        // fetch that fails does, nothing changed
        if !r.failed.is_empty() && is_bitx_own_install(&ws.root) {
            report.failures.extend(r.failed.iter().cloned());
            report.fetch_failed = true;
            return Ok(report);
        }
        report.unresolved.extend(r.failed.iter().cloned());
        report.min_release_age_hours = age.minutes / 60;
        for p in r.packages.values() {
            if let Some(m) = p.meta["peerDependencies"].as_object() {
                recorded_peers.entry(p.id.clone()).or_default().extend(m.keys().cloned());
            }
            let peers_of = required_peers(&p.meta);
            if !peers_of.is_empty() {
                peer_ranges.entry(p.id.clone()).or_insert(peers_of);
            }
            integrity.insert(p.id.clone(), p.integrity.clone());
            if p.has_bin {
                bins.insert(p.id.clone(), true);
            }
            if !platform_supported(&p.meta) {
                foreign.insert(p.id.clone());
            }
            edges.entry(p.id.clone()).or_default().extend(p.deps.iter().cloned());
            for (target, alias) in &p.aliases {
                aliases.insert((p.id.clone(), target.clone()), alias.clone());
            }
        }
        for (name, range, id) in &r.picked {
            // (a component's own range is linked in its node_modules, not the root's)
            if own_extras.contains(&(name.clone(), range.clone())) && r.picked.iter().any(|(n, rr, _)| n == name && !own_extras.contains(&(n.clone(), rr.clone()))) {
                continue;
            }
            // (nor ever an env's root's version - sass-loader ^16 for one env's components, the root's 13.3.2)
            if env_set_only.contains(&(name.clone(), range.clone())) {
                continue;
            }
            let votes = root_votes.entry(name.clone()).or_default();
            if votes.is_empty() {
                votes.insert(id.clone(), 1);
            }
        }
        // remember the resolution: the packages the roots reach (new ones plus reused cached ones)
        for (name, range, id) in &r.picked {
            // a component's own range: its version is linked in its node_modules, the root's stays
            if own_extras.contains(&(name.clone(), range.clone())) {
                continue;
            }
            cache_roots.insert(name.clone(), id.clone());
        }
        // (a package missing a dependency that didn't resolve isn't recorded: the next install resolves it again)
        for p in r.packages.values().filter(|p| !r.incomplete.contains(&p.id)) {
            let mut v = json!({ "integrity": p.integrity, "deps": p.deps, "hasBin": p.has_bin });
            if let Some(t) = regs.tarball_to_record(&p.name, &p.version) {
                v["tarball"] = t.into();
            }
            // (a tarball's or a repository's: its own version, which its id doesn't say)
            if remote::is_remote_version(&p.version) {
                v["version"] = p.meta["version"].clone();
                // (the specs an earlier install resolved to it too)
                let mut specs: Vec<String> = cache_pkgs.get(&p.id).and_then(|e| e["specs"].as_array()).into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect();
                for sp in &p.specs {
                    if !specs.contains(sp) {
                        specs.push(sp.clone());
                    }
                }
                v["specs"] = json!(specs);
            }
            record_peers(&mut v, &p.meta);
            if !p.aliases.is_empty() {
                v["aliases"] = json!(p.aliases);
            }
            for k in ["os", "cpu", "libc"] {
                if !p.meta[k].is_null() {
                    v[k] = p.meta[k].clone();
                }
            }
            cache_pkgs.insert(p.id.clone(), v);
        }
        lock_changed = true;
        // unversioned imports get a version (written into the component's package.json by the pass below); a pnpm
        // workspace's manifests stay untouched - the imports are installed and reported
        let keep_manifests = ws.root.join("pnpm-workspace.yaml").is_file();
        for (root_dir, names) in &missing_by_comp {
            for n in names {
                let Some((_, _, id)) = r.picked.iter().find(|(pn, _, _)| pn == n) else { continue };
                let Some((_, ver)) = parse_node_id(id) else { continue };
                if keep_manifests {
                    report.undeclared.push(format!("{n}@^{ver} → {root_dir}"));
                    continue;
                }
                resolved_now.insert(n.clone(), format!("^{ver}"));
            }
        }
        report.resolved = r.packages.len();
        report.resolve_skipped = r.skipped;
        report.resolve_ms = t_res.elapsed().as_millis();
    }
    // manifest mode: each component's package.json dependency fields as its imports and its env say (see
    // workspace::manifest_deps) - not in a frozen install (CI: nothing written) nor a pnpm workspace (its manifests are
    // pnpm's: reported above)
    if ws.reads_component_package_json() && !frozen && !ws.root.join("pnpm-workspace.yaml").is_file() {
        report.added.extend(sync_manifest_deps(ws, &status_report, &comps, &resolved_now)?);
    }
    // overrides: every matching reference - in the stored graphs, bit.lock's packages, the roots - goes to
    // the override's version (or is removed); what only the replaced versions used drops out
    // name → the version a plain override gives it
    let mut override_pins: BTreeMap<String, String> = BTreeMap::new();
    if !overrides.is_empty() {
        // each override's target node: recorded in bit.lock, else the best version the install already
        // has, else resolved from the registry (and recorded)
        let mut ids_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for id in edges.keys().chain(edges.values().flatten()).chain(root_votes.values().flat_map(|v| v.keys())) {
            ids_of.entry(peers::split_node_id(id).0.to_string()).or_default().insert(id.clone());
        }
        for base in integrity.keys() {
            ids_of.entry(base.clone()).or_default().insert(base.clone());
        }
        // a version's complete copy: most dependencies, then the shortest id, then by name
        let best_id = |base: &str, ids_of: &BTreeMap<String, BTreeSet<String>>, edges: &BTreeMap<String, BTreeSet<String>>| -> String {
            ids_of
                .get(base)
                .and_then(|ids| ids.iter().max_by(|a, b| edges.get(*a).map_or(0, |d| d.len()).cmp(&edges.get(*b).map_or(0, |d| d.len())).then(b.len().cmp(&a.len())).then(b.cmp(a))))
                .cloned()
                .unwrap_or_else(|| base.to_string())
        };
        let mut targets: BTreeMap<String, String> = BTreeMap::new();
        let mut to_resolve: Vec<(String, String, String)> = Vec::new();
        for o in &overrides {
            let overrides::Target::Spec(spec) = &o.target else { continue };
            let Some(r) = range::Range::parse(spec) else {
                report.override_warnings.push(format!("{}: \"{spec}\" isn't a version or range", o.key));
                continue;
            };
            let fits = |id: &str| parse_node_id(id).is_some_and(|(n, v)| n == o.dep.name && crate::semver::Semver::parse(&v).is_some_and(|v| r.satisfies(&v)));
            if let Some(id) = cache_overrides.get(&o.key).filter(|id| fits(id) && integrity.contains_key(peers::split_node_id(id).0)) {
                targets.insert(o.key.clone(), best_id(peers::split_node_id(id).0, &ids_of, &edges));
                continue;
            }
            let versions: Vec<String> = ids_of.keys().filter_map(|b| parse_node_id(b).filter(|(n, _)| *n == o.dep.name).map(|(_, v)| v)).filter(|v| integrity.contains_key(&format!("{}@{v}", o.dep.name))).collect();
            match r.max_satisfying(versions.iter().map(String::as_str)) {
                Some(v) => {
                    targets.insert(o.key.clone(), best_id(&format!("{}@{v}", o.dep.name), &ids_of, &edges));
                }
                None => to_resolve.push((o.key.clone(), o.dep.name.clone(), spec.clone())),
            }
        }
        if !to_resolve.is_empty() {
            if frozen {
                bail!("bit.lock is out of date: overrides need versions it doesn't have ({}). run {BIT} install and commit bit.lock", to_resolve.iter().map(|(k, _, s)| format!("{k} → {s}")).collect::<Vec<_>>().join(", "));
            }
            let wanted: Vec<(String, String)> = to_resolve.iter().map(|(_, n, s)| (n.clone(), s.clone())).collect();
            let mut existing: HashMap<String, Vec<(String, String)>> = HashMap::new();
            for (base, ids) in &ids_of {
                if let Some((n, v)) = parse_node_id(base) {
                    existing.entry(n).or_default().extend(ids.iter().map(|id| (v.clone(), id.clone())));
                }
            }
            crate::progress::phase(format!("resolving {} overrides from the registry", wanted.len()), 0);
            let r = resolve::resolve(&wanted, &existing, &prefer, &regs, &Downloader::new(), &age_policy(ws)?, &overrides, &kept_roots(&root_votes))?;
            // (a registry that didn't answer: nothing changes, as below)
            if !r.unreachable.is_empty() {
                report.failures.extend(r.unreachable.iter().map(|f| format!("couldn't resolve {f}")));
                report.fetch_failed = true;
                return Ok(report);
            }
            for p in r.packages.values() {
                if let Some(m) = p.meta["peerDependencies"].as_object() {
                    recorded_peers.entry(p.id.clone()).or_default().extend(m.keys().cloned());
                }
                let peers_of = required_peers(&p.meta);
                if !peers_of.is_empty() {
                    peer_ranges.entry(p.id.clone()).or_insert(peers_of);
                }
                integrity.insert(p.id.clone(), p.integrity.clone());
                if p.has_bin {
                    bins.insert(p.id.clone(), true);
                }
                if !platform_supported(&p.meta) {
                    foreign.insert(p.id.clone());
                }
                edges.entry(p.id.clone()).or_default().extend(p.deps.iter().cloned());
                for (target, alias) in &p.aliases {
                    aliases.insert((p.id.clone(), target.clone()), alias.clone());
                }
                let mut v = json!({ "integrity": p.integrity, "deps": p.deps, "hasBin": p.has_bin });
                if let Some(t) = regs.tarball_to_record(&p.name, &p.version) {
                    v["tarball"] = t.into();
                }
                record_peers(&mut v, &p.meta);
                if !p.aliases.is_empty() {
                    v["aliases"] = json!(p.aliases);
                }
                for k in ["os", "cpu", "libc"] {
                    if !p.meta[k].is_null() {
                        v[k] = p.meta[k].clone();
                    }
                }
                if !r.incomplete.contains(&p.id) {
                    cache_pkgs.insert(p.id.clone(), v);
                }
            }
            // (bitx's own installs must be complete, as above)
            if !r.failed.is_empty() && is_bitx_own_install(&ws.root) {
                report.failures.extend(r.failed.iter().cloned());
                report.fetch_failed = true;
                return Ok(report);
            }
            report.unresolved.extend(r.failed.iter().filter(|f| !report.unresolved.contains(f)).cloned().collect::<Vec<_>>());
            for (key, name, spec) in &to_resolve {
                if let Some((_, _, id)) = r.picked.iter().find(|(n, s, _)| n == name && s == spec) {
                    targets.insert(key.clone(), id.clone());
                }
            }
            lock_changed = true;
        }
        // a plain override (`"@types/react": "^18.0.0"`) is the workspace's one version of that package, peers included
        for o in overrides.iter().filter(|o| o.parent.is_none() && o.dep.range.is_none()) {
            if let Some((_, v)) = targets.get(&o.key).and_then(|id| parse_node_id(peers::split_node_id(id).0)) {
                override_pins.insert(o.dep.name.clone(), v);
            }
        }
        let recorded: BTreeMap<String, String> = targets.iter().map(|(k, id)| (k.clone(), peers::split_node_id(id).0.to_string())).collect();
        if recorded != cache_overrides {
            cache_overrides = recorded;
            lock_changed = true;
        }

        // the rewrite: a reference → the target node, or None (removed)
        let lookup = |dependent: Option<&str>, name: &str, ver: &str| {
            let dependent = dependent.and_then(parse_node_id);
            overrides::find(&overrides, dependent.as_ref().map(|(n, v)| (n.as_str(), v.as_str())), name, ver).cloned()
        };
        // peer suffixes follow too: `x@1(react@19.1.0)` → `x@1(react@18.3.1)`
        let with_groups = |id: &str| -> String {
            let (base, groups) = peers::split_node_id(id);
            let mut out = base.to_string();
            for g in groups {
                let gb = peers::split_node_id(g).0;
                match parse_node_id(gb).and_then(|(n, v)| lookup(Some(base), &n, &v)) {
                    Some(o) => match &o.target {
                        overrides::Target::Remove => {}
                        overrides::Target::Spec(_) => out.push_str(&format!("({})", targets.get(&o.key).map(|t| peers::split_node_id(t).0).unwrap_or(gb))),
                    },
                    None => out.push_str(&format!("({g})")),
                }
            }
            out
        };
        let overridden: std::sync::Mutex<BTreeSet<(String, Option<String>)>> = std::sync::Mutex::new(BTreeSet::new());
        let rewrite = |dependent: Option<&str>, dep: &str| -> Option<String> {
            let Some((name, ver)) = parse_node_id(dep) else { return Some(dep.to_string()) };
            let Some(o) = lookup(dependent, &name, &ver) else { return Some(with_groups(dep)) };
            match &o.target {
                overrides::Target::Remove => {
                    overridden.lock().unwrap().insert((peers::split_node_id(dep).0.to_string(), None));
                    None
                }
                overrides::Target::Spec(_) => match targets.get(&o.key) {
                    Some(t) if peers::split_node_id(t).0 != peers::split_node_id(dep).0 => {
                        overridden.lock().unwrap().insert((peers::split_node_id(dep).0.to_string(), Some(peers::split_node_id(t).0.to_string())));
                        Some(t.clone())
                    }
                    _ => Some(with_groups(dep)),
                },
            }
        };
        let reachable = |edges: &BTreeMap<String, BTreeSet<String>>, votes: &BTreeMap<String, BTreeMap<String, usize>>| -> HashSet<String> {
            let mut seen: HashSet<String> = HashSet::new();
            let mut stack: Vec<&String> = votes.values().flat_map(|v| v.keys()).collect();
            while let Some(id) = stack.pop() {
                if seen.insert(id.clone()) {
                    stack.extend(edges.get(id).into_iter().flatten());
                }
            }
            seen
        };
        let before = reachable(&edges, &root_votes);
        let mut new_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (id, deps) in &edges {
            let new_id = with_groups(id);
            let new_deps: Vec<String> = deps.iter().filter_map(|d| rewrite(Some(id), d)).filter(|d| *d != new_id).collect();
            new_edges.entry(new_id).or_default().extend(new_deps);
        }
        let mut new_votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        for votes in root_votes.values() {
            for (id, n) in votes {
                if let Some(new_id) = rewrite(None, id) {
                    if let Some((name, _)) = parse_node_id(&new_id) {
                        *new_votes.entry(name).or_default().entry(new_id).or_default() += n;
                    }
                }
            }
        }
        for (_, g) in graphs.iter_mut() {
            for e in g["edges"].as_array_mut().into_iter().flatten() {
                let id = e["id"].as_str().unwrap_or(".").to_string();
                let dependent = (id != ".").then_some(id.as_str());
                if let Some(nbs) = e["neighbours"].as_array_mut() {
                    nbs.retain_mut(|n| match n["id"].as_str().map(|d| rewrite(dependent, d)) {
                        Some(Some(new)) => {
                            n["id"] = Value::String(new);
                            true
                        }
                        Some(None) => false,
                        None => true,
                    });
                }
                if id != "." {
                    e["id"] = Value::String(with_groups(&id));
                }
            }
        }
        let after = reachable(&new_edges, &new_votes);
        new_edges.retain(|id, _| after.contains(id) || !before.contains(id));
        edges = new_edges;
        root_votes = new_votes;
        // bit.lock's own records too (a lock resolved before the override, or by a bitx that applied overrides to the
        // stored graphs only): the dependencies each resolved package lists, and the roots; what only the replaced
        // versions reached drops out
        let lock_ref = |dependent: Option<&str>, d: &str| rewrite(dependent, d).map(|t| peers::split_node_id(&t).0.to_string());
        let lock_reach = |pkgs: &BTreeMap<String, Value>, start: Vec<String>| -> HashSet<String> {
            let mut seen: HashSet<String> = HashSet::new();
            let mut stack = start;
            while let Some(id) = stack.pop() {
                if seen.insert(id.clone()) {
                    stack.extend(pkgs.get(&id).and_then(|p| p["deps"].as_array()).into_iter().flatten().filter_map(|d| d.as_str().map(String::from)));
                }
            }
            seen
        };
        let referenced: HashSet<String> = cache_pkgs.values().flat_map(|p| p["deps"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(String::from))).collect();
        // (entries nothing references: env versions, components' own copies)
        let sources: Vec<String> = cache_pkgs.keys().filter(|id| !referenced.contains(*id)).cloned().collect();
        let lock_before = lock_reach(&cache_pkgs, cache_roots.values().chain(cache_overrides.values()).chain(sources.iter()).cloned().collect());
        for (id, p) in cache_pkgs.iter_mut() {
            let Some(deps) = p["deps"].as_array() else { continue };
            let mut new: Vec<String> = Vec::new();
            for d in deps.iter().filter_map(|d| d.as_str()) {
                if let Some(t) = lock_ref(Some(id), d).filter(|t| t != id && !new.contains(t)) {
                    new.push(t);
                }
            }
            if deps.iter().filter_map(|d| d.as_str()).ne(new.iter().map(String::as_str)) {
                p["deps"] = json!(new);
                lock_changed = true;
            }
        }
        let roots_before = cache_roots.clone();
        cache_roots = cache_roots.into_iter().filter_map(|(name, id)| lock_ref(None, &id).map(|t| (name, t))).collect();
        lock_changed |= roots_before != cache_roots;
        let kept_sources = sources.iter().filter(|id| lock_ref(None, id).as_deref() == Some(id.as_str())).cloned();
        let lock_after = lock_reach(&cache_pkgs, cache_roots.values().chain(cache_overrides.values()).cloned().chain(kept_sources).collect());
        let before_len = cache_pkgs.len();
        cache_pkgs.retain(|id, _| !lock_before.contains(id) || lock_after.contains(id));
        lock_changed |= cache_pkgs.len() != before_len;
        report.overridden = overridden.into_inner().unwrap_or_default().into_iter().collect();
    }
    // every planned package in the store before the plan reads their manifests (which peer a package also depends on,
    // whether a declared range allows the workspace's version, whether it's an aspect): the plan is the same on a cold
    // machine as on a warm one, and made once - not corrected by a second planning once the install fetched them. The
    // install fetches them anyway; one that can't be fetched here is the fetch step's to report. --lockfile-only installs
    // none of them: a bit.lock written on a fresh machine is the one an install, or a machine that has them, writes, but
    // what it takes to judge them is in the registry's metadata (`manifests_from_metadata`) - not asked for the ones
    // bit.lock describes (`locked`), whose entry says what their manifest does (`described_by_lock`)
    let fetch_planned = |edges: &BTreeMap<String, BTreeSet<String>>, integrity: &BTreeMap<String, String>, foreign: &HashSet<String>, peer_ranges: &HashMap<String, Vec<(String, String)>>, locked: &BTreeMap<String, Value>| -> Result<()> {
        let Some(store) = detector_store.as_ref().filter(|_| !plan_only) else { return Ok(()) };
        // (each package once, looked up in the store in parallel)
        let bases: BTreeSet<&str> = edges.iter().flat_map(|(n, deps)| std::iter::once(n).chain(deps.iter())).map(|n| peers::split_node_id(n).0).filter(|base| !foreign.contains(*base)).collect();
        let mut wanted: BTreeSet<(String, String, String)> = bases
            .into_par_iter()
            .filter_map(|base| {
                let (name, version) = parse_node_id(base)?;
                let i = integrity.get(base)?;
                (!ws_packages.contains_key(&name) && !store.has(i)).then(|| (name, version, i.clone()))
            })
            .collect();
        if lockfile_only {
            // (a package recorded with neither dependencies nor peers has nothing to judge)
            let judged: HashSet<&str> = edges.iter().filter(|(_, deps)| !deps.is_empty()).map(|(n, _)| peers::split_node_id(n).0).chain(peer_ranges.iter().filter(|(_, ps)| !ps.is_empty()).map(|(id, _)| id.as_str())).collect();
            wanted.retain(|(name, version, i)| {
                let base = format!("{name}@{version}");
                judged.contains(base.as_str()) && !manifests.has(i) && !described_by_lock(locked.get(&base), peer_ranges.get(&base))
            });
            wanted = manifests_from_metadata(&regs, &detector_downloader, wanted, &manifests)?;
        }
        if !wanted.is_empty() {
            crate::progress::phase("downloading packages", wanted.len());
            let pool = rayon::ThreadPoolBuilder::new().num_threads(regs.network().tarball_concurrency()).build()?;
            pool.install(|| {
                wanted.par_iter().for_each(|(name, version, i)| {
                    let _ = detector_downloader.fetch_into_store(&regs, store, name, version, i, accept_registry_integrity);
                    crate::progress::tick();
                })
            });
        }
        Ok(())
    };
    fetch_planned(&edges, &integrity, &foreign, &peer_ranges, &cache_pkgs)?;
    // what the stored graphs recorded of the overrides of the workspace that snapped them isn't the packages' own
    // (foreign_overrides.rs): their published manifests' peer ranges, and the dependencies those ask for
    {
        let bases: BTreeSet<&str> = edges.keys().map(|n| peers::split_node_id(n).0).chain(peer_ranges.keys().map(String::as_str)).collect();
        manifests.preload(bases.iter().filter_map(|b| integrity.get(*b)).map(String::as_str));
    }
    let recorded_ranges = frozen.then(|| peer_ranges.clone());
    // (a version this install gives a package everywhere: the workspace's override, then an env's `override` peer)
    let everywhere = |name: &str| override_pins.get(name).or_else(|| env_overrides.get(name)).cloned();
    let mut pinned_peers = foreign_overrides::restore_peer_ranges(&mut peer_ranges, &|id: &str| integrity.get(id).and_then(|i| manifests.known(i)), &everywhere);
    if !plan_only {
        let mut outside = {
            let decided = |dependent: &str, name: &str, range: &str| {
                let by = parse_node_id(dependent);
                cache_pkgs.contains_key(dependent)
                    || ws_packages.contains_key(name)
                    || aspect_rule.is_aspect(name)
                    || matches!(name, "@teambit/legacy" | "@teambit/harmony")
                    || crate::deps::core_aspects::is_core_aspect_package(name)
                    || overrides::find_for_range(&overrides, by.as_ref().map(|(n, v)| (n.as_str(), v.as_str())), name, range).is_some()
            };
            foreign_overrides::dependencies_outside(&edges, &|id: &str| integrity.get(id).and_then(|i| manifests.known(i)), &|n: &str, d: &str| pnpm_lock::link_name(&aliases, n, d), &decided, &|name: &str| env_overrides.get(name).cloned())
        };
        // (name, range) → the version for it: bit.lock's (resolved for it by an earlier install), else the highest the
        // install has, else the registry's
        let mut asks: BTreeSet<(String, String)> = outside.iter().map(|o| (o.name.clone(), o.range.clone())).collect();
        let highest = |ids: &mut dyn Iterator<Item = &String>, name: &str, r: &range::Range| -> Option<String> {
            ids.filter_map(|id| parse_node_id(peers::split_node_id(id).0).filter(|(n, _)| n == name))
                .filter_map(|(_, v)| Some((crate::semver::Semver::parse(&v)?, v)))
                .filter(|(v, _)| r.satisfies(v))
                .max_by(|a, b| a.0.cmp(&b.0))
                .map(|(_, v)| format!("{name}@{v}"))
        };
        let mut target_of: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut to_resolve: Vec<(String, String)> = Vec::new();
        // (the lock's entries are as its overrides left them: with other ones now, resolved again)
        let lock_usable = cached["overrides"].as_object().map_or(cache_overrides.is_empty(), |m| m.len() == cache_overrides.len() && m.iter().all(|(k, v)| cache_overrides.get(k).map(String::as_str) == v.as_str()));
        // frozen: nothing is resolved. A bit.lock without a version one of them needs (written before this) can't give
        // what an install would lay out: what the graphs recorded stays, all of it - not some of the changes, a layout no
        // install makes
        if let Some(recorded) = recorded_ranges {
            let missing: Vec<String> = asks
                .iter()
                .filter(|(name, spec)| {
                    range::Range::parse(spec).is_some_and(|r| cached["resolved"].as_object().filter(|_| lock_usable).and_then(|m| highest(&mut m.keys(), name, &r)).or_else(|| highest(&mut integrity.keys(), name, &r)).is_none())
                })
                .map(|(name, spec)| format!("{name}@{spec}"))
                .collect();
            if !missing.is_empty() {
                report.config_warnings.push(format!("bit.lock has no {}: installed at the versions the components' dependency graphs recorded. run {BIT} install and commit bit.lock", some_of(&missing)));
                peer_ranges = recorded;
                pinned_peers.clear();
                outside.clear();
                asks.clear();
            }
        }
        for ask in &asks {
            let Some(r) = range::Range::parse(&ask.1) else { continue };
            let locked = cached["resolved"].as_object().filter(|_| lock_usable).and_then(|m| highest(&mut m.keys(), &ask.0, &r));
            if let Some(id) = locked {
                // its entry, and those of what it depends on, were left out above (no root reaches them): back
                let mut stack = vec![id.clone()];
                while let Some(d) = stack.pop() {
                    let Some(p) = cached["resolved"].get(d.as_str()).filter(|_| !cache_pkgs.contains_key(&d)) else { continue };
                    adopt_locked(&d, p, &mut integrity, &mut bins, &mut foreign, &mut edges, &mut aliases, &mut peer_ranges, &mut recorded_peers);
                    stack.extend(p["deps"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).map(|d| peers::split_node_id(d).0.to_string()));
                    cache_pkgs.insert(d, p.clone());
                }
                target_of.insert(ask.clone(), id);
            } else if let Some(id) = highest(&mut integrity.keys(), &ask.0, &r) {
                target_of.insert(ask.clone(), id);
            } else {
                to_resolve.push(ask.clone());
            }
        }
        if !to_resolve.is_empty() && !frozen {
            crate::progress::phase(format!("resolving {} packages from the registry", to_resolve.len()), 0);
            crate::progress::log(&format!("install: recorded in a graph at a version their dependents don't allow, resolving {}", to_resolve.iter().map(|(n, r)| format!("{n}@{r}")).collect::<Vec<_>>().join(", ")));
            let mut existing: HashMap<String, Vec<(String, String)>> = HashMap::new();
            for id in edges.keys() {
                if let Some((n, v)) = parse_node_id(peers::split_node_id(id).0) {
                    existing.entry(n).or_default().push((v, id.clone()));
                }
            }
            // (asked twice, briefly, first: a resolve waits a registry out for minutes, for versions the install has a way
            // without - an offline install shouldn't)
            let downloader = Downloader::new();
            let probe = downloader.metadata_tries(&regs, &to_resolve[0].0, false, 2, std::time::Duration::from_secs(20));
            let mut r = match probe {
                Err(e) if !registry::definitive(&format!("{e:#}")) => resolve::Resolution { unreachable: vec![format!("{}: {e:#}", to_resolve[0].0)], ..Default::default() },
                _ => resolve::resolve(&to_resolve, &existing, &prefer, &regs, &downloader, &age_policy(ws)?, &overrides, &kept_roots(&root_votes))?,
            };
            // the ones the registry has whole. The graph's version stays for the others - one it doesn't have, or no
            // registry to ask (offline: the graphs have a complete install without them) - and is asked for again by the
            // next install when there was no answer
            let mut found: BTreeSet<String> = BTreeSet::new();
            if r.unreachable.is_empty() {
                r.picked.retain(|(_, _, id)| {
                    let tree = resolved_tree(&r.packages, id);
                    let whole = !tree.iter().any(|id| r.incomplete.contains(id));
                    if whole {
                        found.extend(tree);
                    }
                    whole
                });
            } else {
                r.picked.clear();
                report.overrides_pending = true;
            }
            r.packages.retain(|id, _| found.contains(id));
            let kept: Vec<String> = to_resolve.iter().filter(|(n, s)| !r.picked.iter().any(|(pn, ps, _)| pn == n && ps == s)).map(|(n, s)| format!("{n}@{s}")).collect();
            if !kept.is_empty() {
                let why = if report.overrides_pending { "the registry couldn't be reached. the next install asks for it again" } else { "the registry doesn't have it" };
                report.config_warnings.push(format!("{} kept at the version a component's dependency graph recorded: {why}", some_of(&kept)));
            }
            let osv = osv::check(&r.packages.values().filter(|p| !regs.scope_packages().owns(&p.name) && !remote::is_remote_version(&p.version)).map(|p| (p.name.clone(), p.version.clone())).collect::<Vec<_>>());
            if !osv.malicious.is_empty() {
                let list: Vec<String> = osv.malicious.iter().map(|(p, ids)| format!("{p} ({})", ids.join(", "))).collect();
                bail!("refusing to install known-malicious versions: {}\nnothing was installed or recorded; pin a safe version of these packages", list.join("; "));
            }
            report.vulnerable.extend(osv.vulnerable);
            report.osv_unavailable = report.osv_unavailable.take().or(osv.unavailable);
            report.held_back.extend(r.held_back.iter().cloned());
            crate::progress::log(&format!("install: {} packages looked up on the registry, {} failed", r.packages.len(), r.failed.len()));
            for p in r.packages.values() {
                let mut v = json!({ "integrity": p.integrity, "deps": p.deps, "hasBin": p.has_bin });
                if let Some(t) = regs.tarball_to_record(&p.name, &p.version) {
                    v["tarball"] = t.into();
                }
                record_peers(&mut v, &p.meta);
                if !p.aliases.is_empty() {
                    v["aliases"] = json!(p.aliases);
                }
                for k in ["os", "cpu", "libc"] {
                    if !p.meta[k].is_null() {
                        v[k] = p.meta[k].clone();
                    }
                }
                adopt_locked(&p.id, &v, &mut integrity, &mut bins, &mut foreign, &mut edges, &mut aliases, &mut peer_ranges, &mut recorded_peers);
                cache_pkgs.insert(p.id.clone(), v);
            }
            for (name, range, id) in &r.picked {
                target_of.insert((name.clone(), range.clone()), id.clone());
            }
            report.resolved += r.packages.len();
            lock_changed |= !r.packages.is_empty();
        }
        // (lockfile only: a manifest neither the store nor the registry gave can't be judged by - what bit.lock has for that
        // package's dependencies stays in it)
        if lockfile_only && lock_usable {
            let unjudged: HashSet<String> = edges
                .iter()
                .filter(|(n, _)| {
                    let base = peers::split_node_id(n).0;
                    !cache_pkgs.contains_key(base) && integrity.get(base).is_some_and(|i| manifests.known(i).is_none())
                })
                .flat_map(|(_, deps)| deps)
                .filter_map(|d| parse_node_id(peers::split_node_id(d).0).map(|(n, _)| n))
                .collect();
            let locked = cached["resolved"].as_object();
            let mut stack: Vec<String> = locked.into_iter().flat_map(|m| m.keys()).filter(|id| parse_node_id(peers::split_node_id(id).0).is_some_and(|(n, _)| unjudged.contains(&n))).cloned().collect();
            while let Some(d) = stack.pop() {
                let Some(p) = cached["resolved"].get(d.as_str()).filter(|_| !cache_pkgs.contains_key(&d)) else { continue };
                stack.extend(p["deps"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).map(|d| peers::split_node_id(d).0.to_string()));
                cache_pkgs.insert(d, p.clone());
            }
        }
        for o in outside {
            let Some(id) = target_of.get(&(o.name, o.range)) else { continue };
            // (a version's complete copy: most dependencies, then the shortest id, then the first by name)
            let base = peers::split_node_id(id).0;
            let target = edges
                .iter()
                .filter(|(k, _)| peers::split_node_id(k).0 == base)
                .max_by(|a, b| a.1.len().cmp(&b.1.len()).then(b.0.len().cmp(&a.0.len())).then(b.0.cmp(a.0)))
                .map_or_else(|| base.to_string(), |(k, _)| k.clone());
            crate::progress::log(&format!("install: {}: {} recorded in a graph, its manifest asks for {target}", o.node, o.dep));
            if let Some(deps) = edges.get_mut(&o.node) {
                deps.remove(&o.dep);
                deps.insert(target);
            }
        }
        if !pinned_peers.is_empty() {
            // what the install links from outside the graph: the root's packages, the versions components get on their own
            let mut ids_of: HashMap<&str, HashMap<&str, Vec<&String>>> = HashMap::new();
            for id in edges.keys() {
                let base = peers::split_node_id(id).0;
                if let Some((name, version)) = base.rsplit_once('@') {
                    ids_of.entry(name).or_default().entry(version).or_default().push(id);
                }
            }
            // (a graph's own direct dependencies are root votes too: one of a package a graph had pinned counts only when
            // something here asks for that version - else it's the other workspace's choice, kept by nothing)
            let mut asked: HashMap<&str, Vec<range::Range>> = HashMap::new();
            let declared = status_report.components.iter().flat_map(|st| &st.issues.ordered.packages).filter(|p| !p.version.is_empty() && p.source != "auto").map(|p| (p.name.as_str(), p.version.as_str()));
            for (name, raw) in root_wanted.iter().map(|(n, r)| (n.as_str(), r.as_str())).chain(declared) {
                asked.entry(name).or_default().extend(range::Range::parse(raw));
            }
            // (a peer a component imports itself with nothing declaring it: the version detected is the one it gets, a use
            // as any other. Not a package that has the peer: detected from the graph, it's what's in question)
            let declared_names: HashSet<&str> = asked.keys().copied().collect();
            let peer_names: HashSet<&str> = pinned_peers.iter().map(|(_, peer)| peer.as_str()).collect();
            for p in status_report.components.iter().flat_map(|st| &st.issues.ordered.packages).filter(|p| p.source == "auto" && !p.version.is_empty()) {
                if peer_names.contains(p.name.as_str()) && !declared_names.contains(p.name.as_str()) {
                    asked.entry(p.name.as_str()).or_default().extend(range::Range::parse(&p.version));
                }
            }
            let pinned_names: HashSet<&str> = pinned_peers.iter().flat_map(|(pkg, peer)| [pkg.rsplit_once('@').map_or(pkg.as_str(), |(n, _)| n), peer.as_str()]).collect();
            let kept_vote = |name: &str, id: &str| {
                !pinned_names.contains(name)
                    || ws_packages.contains_key(name)
                    || parse_node_id(peers::split_node_id(id).0).and_then(|(_, v)| crate::semver::Semver::parse(&v)).is_none_or(|v| asked.get(name).is_some_and(|rs| rs.iter().any(|r| r.satisfies(&v))))
            };
            let mut starts: BTreeSet<String> = root_votes.iter().filter_map(|(name, votes)| top_vote(votes).filter(|(id, _)| kept_vote(name, id))).map(|(id, _)| id.clone()).collect();
            for (_, name, _, r) in own_ranges(&status_report, &comps, &ws_packages, &root_deps, env_rooted) {
                let Some(versions) = ids_of.get(name.as_str()) else { continue };
                if let Some(v) = r.max_satisfying(versions.keys().copied()) {
                    starts.extend(versions[v].iter().map(|id| id.to_string()));
                }
            }
            for d in status_report.components.iter().flat_map(|st| &st.issues.ordered.components) {
                let version = if crate::hash::is_hash(&d.version) { format!("0.0.0-{}", d.version) } else { d.version.clone() };
                starts.extend(ids_of.get(d.package_name.as_str()).and_then(|v| v.get(version.as_str())).into_iter().flatten().map(|id| id.to_string()));
            }
            let at_root = |name: &str| root_votes.get(name).is_some_and(|v| v.keys().any(|id| kept_vote(name, id))) || ws_packages.contains_key(name);
            let provided = |name: &str| asked.contains_key(name) || ws_packages.contains_key(name);
            let given = |name: &str| root_votes.get(name).and_then(top_vote).filter(|(id, _)| kept_vote(name, id)).and_then(|(id, _)| parse_node_id(peers::split_node_id(id).0)).map(|(_, v)| v);
            let settled = foreign_overrides::settle_peers(&mut edges, starts.into_iter().collect(), &pinned_peers, &peer_ranges, &at_root, &provided, &given);
            crate::progress::log(&format!("install: {} peer ranges a graph recorded pinned, read from the packages' manifests; {settled} peers settled", pinned_peers.len()));
        }
        fetch_planned(&edges, &integrity, &foreign, &peer_ranges, &cache_pkgs)?;
    }
    // aspects again, with what resolution and the overrides added (a new dependency on another version of one)
    aspect_rule = aspect_rule_for(ws, &aspect_detector, &comps, &status_report, &edges, &root_votes, &integrity, &foreign, &root_deps, &aspect_exempt);
    report.aspects_unplanned = aspect_rule.undecided;
    let (app_nodes, app_links) = {
        let applied = aspects::apply(&aspect_rule, &mut edges, &mut root_votes, &mut graphs, &mut cache_pkgs, &mut cache_roots);
        lock_changed |= applied.lock_changed;
        report.aspects_deduped.extend(applied.collapsed);
        report.aspects_deduped.sort();
        report.aspects_deduped.dedup();
        (applied.app_nodes, applied.app_links)
    };
    let nm_for_envs = ws.root.join("node_modules");
    // peers and @types: one version for the whole workspace (constraints: envs' env.jsonc supportedRange,
    // workspace pins), packages peer-depending on them rewritten to that one copy; conflicts reported
    crate::progress::phase("resolving peers for the workspace", 0);
    let peer_plan = {
        let mut constraints = peers::Constraints::new();
        let mut peer_names: BTreeSet<String> = BTreeSet::new();
        let mut envs: BTreeSet<(String, String)> = BTreeSet::new();
        // how many components each env speaks for: when envs disagree, the ones most of the workspace uses win
        let mut env_users: HashMap<(String, String), usize> = HashMap::new();
        for c in &comps {
            // (the env as configured now: a component moved to another env version brings that version's policy)
            let st = status_report.components.iter().find(|st| st.id == c.id);
            let e = c.version.as_ref().and_then(|_| configured_env(c, st)).map(|(env, ver)| (env, ver.unwrap_or_default()));
            if let Some(e) = e {
                *env_users.entry(e.clone()).or_default() += 1;
                envs.insert(e);
            }
        }
        let mut weights: HashMap<String, usize> = HashMap::new();
        for (env, ver) in &envs {
            let Some(policy) = env_peer_policy(ws, &nm_for_envs, env, ver, &integrity) else { continue };
            for p in policy["peers"].as_array().into_iter().flatten() {
                let (Some(name), Some(range)) = (p["name"].as_str(), p["supportedRange"].as_str().or(p["version"].as_str())) else { continue };
                peer_names.insert(name.to_string());
                let who = format!("env {env}{}", if ver.is_empty() { String::new() } else { format!("@{ver}") });
                weights.insert(who.clone(), env_users.get(&(env.clone(), ver.clone())).copied().unwrap_or(1));
                constraints.entry(name.to_string()).or_default().push((who, range.to_string()));
            }
        }
        // installed versions; peer names also come from packages' peer suffixes, and every @types package
        // installed versions and how much the workspace uses each (every reference: dependency edges and
        // peer suffixes). One workspace version for what envs declare as peers, and every @types package;
        // other peer-dependencies (typescript, eslint, webpack…) can differ per env and keep their own
        let mut available: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        let count = |id: &str, available: &mut BTreeMap<String, BTreeMap<String, usize>>| {
            let (base, groups) = peers::split_node_id(id);
            if let Some((n, v)) = parse_node_id(base) {
                *available.entry(n).or_default().entry(v).or_default() += 1;
            }
            for g in groups {
                if let Some((n, v)) = parse_node_id(peers::split_node_id(g).0) {
                    *available.entry(n).or_default().entry(v).or_default() += 1;
                }
            }
        };
        for (id, deps) in &edges {
            count(id, &mut available);
            for d in deps {
                count(d, &mut available);
            }
        }
        for v in root_votes.values() {
            for (id, n) in v {
                for _ in 0..(*n).min(1000) {
                    count(id, &mut available);
                }
            }
        }
        peer_names.extend(available.keys().filter(|n| n.starts_with("@types/")).cloned());
        // what components themselves declare for those packages (bit-cloud's react-dom@18.3.1)
        {
            let ids: HashSet<&ComponentId> = comps.iter().map(|c| &c.id).collect();
            for st in status_report.components.iter().filter(|st| ids.contains(&st.id)) {
                for p in &st.issues.ordered.packages {
                    // an env's broad peer ranges don't constrain (react-dom), but the @types it declares do: they're
                    // the versions its tester and code are written against (legacy's root has them) - and so do the
                    // dev tools it gives its components (vitest 3.2.4, vite ^6.2.6): legacy's root takes the version
                    // most components have, so 88 components on vitest 3 outvote old packages' references to vitest 2
                    if peer_names.contains(&p.name) && !p.version.is_empty() && (p.source != "env" || p.lifecycle != "peer" || p.name.starts_with("@types/")) {
                        constraints.entry(p.name.clone()).or_default().push((st.id.to_string(), p.version.clone()));
                    }
                }
            }
        }
        // overrides win over everything: every reference to the package already is the override's version
        for (name, v) in &override_pins {
            if peer_names.contains(name) {
                constraints.entry(name.clone()).or_default().push(("workspace.jsonc".into(), v.clone()));
            }
        }
        // workspace pins (dependency-resolver policy) win
        // (a .bitmap workspace's root package.json wins over workspace.jsonc's for what it names, as legacy's merged
        // policy)
        let (pj_deps, pj_peers) = crate::workspace::root_package_json_policy(&ws.root);
        if let Some(cfg) = ws.config()? {
            let policy = &cfg["teambit.dependencies/dependency-resolver"]["policy"];
            for key in ["peerDependencies", "dependencies", "devDependencies"] {
                for (name, range) in policy[key].as_object().into_iter().flatten() {
                    if peer_names.contains(name) && !pj_deps.contains_key(name) && !pj_peers.contains_key(name) {
                        if let Some(r) = range.as_str().or(range["version"].as_str()) {
                            constraints.entry(name.clone()).or_default().push(("workspace.jsonc".into(), r.to_string()));
                        }
                    }
                }
            }
        }
        let pj_peers_names: HashSet<String> = pj_peers.keys().cloned().collect();
        for (name, r) in pj_peers.into_iter().chain(pj_deps.into_iter().filter(|(n, _)| !pj_peers_names.contains(n))) {
            if peer_names.contains(&name) {
                // (the workspace's own pin, as workspace.jsonc's: the root's version)
                constraints.entry(name).or_default().push(("workspace.jsonc".into(), r));
            }
        }
        peer_names.retain(|n| !ws_packages.contains_key(n) && !aspect_rule.is_aspect(n));
        let mut plan = peers::plan_weighted(&peer_names, &constraints, &available, &peer_ranges, &weights);
        // rootComponents: an env's components get its peers from its root (from_env_root), not the workspace version -
        // an env (or a component on it) asking for another version isn't left without it, so it's no conflict
        if env_rooted.on {
            let from_env: HashSet<(String, String)> = status_report
                .components
                .iter()
                .flat_map(|st| env_rooted.entries(st).into_iter().map(move |(name, _)| (st.id.to_string(), name)))
                .collect();
            for c in &mut plan.conflicts {
                c.unsatisfied.retain(|(who, _)| !who.starts_with("env ") && !from_env.contains(&(who.clone(), c.name.clone())));
            }
            plan.conflicts.retain(|c| !c.unsatisfied.is_empty());
        }
        plan
    };
    report.peers_chosen = peer_plan.chosen.clone();
    if plan_only {
        return Ok(report);
    }
    // components' own declared versions (their config's or their env's - not a peer they take from the workspace), and
    // the peer versions they pin that the workspace version doesn't satisfy: those stay (in that component's
    // node_modules), as pnpm installs a component importer's own dependency - packages' peers still converge. (An env's
    // @types/node 12.20.4 is the component's, though jest-tester's peer @types/node is 22.10.5 workspace-wide.)
    // (its runtime and dev component dependencies outside the workspace are its pins too: an old theme at 0.0.29
    // while the workspace has 2.x - pnpm links it in the component's importer)
    let explicit_pins: HashMap<(ComponentId, String), String> = status_report
        .components
        .iter()
        .flat_map(|st| {
            let comp_pins = own_component_pins(st, &ws_packages, &root_deps).map(move |(n, v)| ((st.id.clone(), n), v));
            // (what it gets from its env's root at the env's range: EnvRoots)
            let declared = st.issues.ordered.packages.iter().filter(|p| p.lifecycle != "peer" && !p.version.is_empty()).map(move |p| ((st.id.clone(), p.name.clone()), p.version.clone()));
            comp_pins.chain(declared).chain(env_rooted.entries(st).into_iter().map(move |(n, v)| ((st.id.clone(), n), v)))
        })
        .collect();
    let mut pinned_exceptions: HashMap<(ComponentId, String), String> = HashMap::new();
    for (cid, g) in &graphs {
        for raw in g["edges"].as_array().into_iter().flatten().filter(|e| e["id"] == ".").flat_map(|e| e["neighbours"].as_array().into_iter().flatten().filter_map(|n| n["id"].as_str())) {
            let Some((name, ver)) = parse_node_id(peers::split_node_id(raw).0) else { continue };
            let (Some(ws_ver), Some(pin)) = (peer_plan.chosen.get(&name), explicit_pins.get(&(cid.clone(), name.clone()))) else { continue };
            let Some(r) = range::Range::parse(pin) else { continue };
            let excluded = crate::semver::Semver::parse(ws_ver).is_none_or(|v| !r.satisfies(&v));
            if excluded && crate::semver::Semver::parse(&ver).is_some_and(|v| r.satisfies(&v)) {
                pinned_exceptions.insert((cid.clone(), name), peers::canonical_id(raw, &peer_plan.chosen));
            }
        }
    }
    let mut exception_ids: HashSet<String> = pinned_exceptions.values().cloned().collect();
    // (an app's own context keeps its variants)
    exception_ids.extend(app_nodes.iter().cloned());
    // ...and a component's own declared version of a peer its stored graph doesn't record (an env's @types/node
    // 12.20.4, the workspace's 22.10.5): the newest version the range allows stays, for its node_modules
    // (and each peer its env's root gives it, EnvRoots::peer_set: the env's react-dom 18 beside the workspace's 19)
    let env_sets = status_report.components.iter().flat_map(|st| env_rooted.peer_set(st).into_iter().filter_map(move |(n, v)| Some((st.id.clone(), n, v.clone(), range::Range::parse(&v)?))));
    let mut exc_seen: HashSet<(String, String)> = HashSet::new();
    for (_, name, raw, r) in own_ranges(&status_report, &comps, &ws_packages, &root_deps, env_rooted).into_iter().chain(env_sets) {
        if aspect_rule.is_aspect(&name) {
            continue;
        }
        if !exc_seen.insert((name.clone(), raw)) {
            continue;
        }
        if peer_plan.chosen.get(&name).and_then(|v| crate::semver::Semver::parse(v)).is_none_or(|v| r.satisfies(&v)) {
            continue;
        }
        let newest = edges
            .keys()
            .filter(|id| peers::split_node_id(id).1.is_empty())
            .filter_map(|id| parse_node_id(id).filter(|(n, _)| *n == name).and_then(|(_, v)| crate::semver::Semver::parse(&v).filter(|s| r.satisfies(s))).map(|s| (s, id)))
            .max_by(|a, b| a.0.cmp(&b.0));
        if let Some((_, id)) = newest {
            exception_ids.insert(id.clone());
        }
    }
    if !peer_plan.chosen.is_empty() {
        // exceptions keep their own version (their peers still converge)
        // the workspace versions a package's peers converge to: those its declared ranges accept
        // (@rspack/dev-server@2.2.0's "@rspack/core": "^2.0.0" keeps its core 2.x when the workspace chose 1.7.11)
        let chosen_for = |id: &str| -> std::borrow::Cow<'_, BTreeMap<String, String>> {
            let base = peers::split_node_id(id).0;
            let Some(ranges) = peer_ranges.get(base) else { return std::borrow::Cow::Borrowed(&peer_plan.chosen) };
            let rejected: Vec<&String> = ranges
                .iter()
                .filter(|(q, r)| peer_plan.chosen.get(q).and_then(|v| crate::semver::Semver::parse(v)).is_some_and(|v| range::Range::parse(r).is_some_and(|rr| !rr.satisfies(&v))))
                .map(|(q, _)| q)
                .collect();
            if rejected.is_empty() {
                return std::borrow::Cow::Borrowed(&peer_plan.chosen);
            }
            let mut m = peer_plan.chosen.clone();
            for q in rejected {
                m.remove(q);
            }
            std::borrow::Cow::Owned(m)
        };
        let canon = |id: &str| {
            let chosen = chosen_for(id);
            let suffix_only = peers::canonical_id(id, &chosen);
            if exception_ids.contains(&suffix_only) { suffix_only } else { canonical_full(id, &chosen) }
        };
        // only a peer reference converges to the workspace version: a package's regular dependency keeps
        // the version it resolved to (`"@testing-library/jest-dom": "5.16.5"` stays 5.16.5)
        let peer_names = |id: &str| -> HashSet<String> {
            recorded_peers.get(id).cloned().unwrap_or_default()
        };
        // ...except a workspace singleton (an env's peer marked workspaceSingleton: webpack, react): one version
        // for every package that uses it, like legacy's install - two webpacks in one build mix their parsers
        let singletons: HashSet<String> = status_report
            .components
            .iter()
            .flat_map(|st| st.issues.ordered.policy.iter())
            .filter(|p| p.value.as_ref().is_some_and(|v| v["workspaceSingleton"] == true))
            .map(|p| p.name.clone())
            .collect();
        // ...and a regular dependency whose declared range allows the workspace's version (`"webpack": "^5.88.2"`
        // with 5.109.2 chosen): an older graph recorded another version, the range never asked for it
        // (a graph that recorded no peer context lists a declared peer as a plain dependency: the manifest says
        // `"peerDependencies": {"webpack": "^5.20.0"}`, so it's the workspace's webpack all the same)
        let range_allows_chosen = |dependent: &str, name: &str| -> bool {
            let Some(chosen) = peer_plan.chosen.get(name).and_then(|v| crate::semver::Semver::parse(v)) else { return false };
            let Some(m) = integrity.get(peers::split_node_id(dependent).0).and_then(|i| manifests.get(i)) else { return false };
            if m["peerDependencies"].get(name).is_some() {
                return true;
            }
            let spec = m["dependencies"][name].as_str().or_else(|| m["optionalDependencies"][name].as_str());
            match spec {
                Some(spec) => range::Range::parse(spec).is_some_and(|r| r.satisfies(&chosen)),
                // a capsule install (bitx sign): not declared at all (design.themes.base-theme's @types/react), the
                // graph took it from the developer's workspace - the capsule resolves it from its root
                None => capsule_install(),
            }
        };
        let peer_cache: std::sync::Mutex<HashMap<String, HashSet<String>>> = std::sync::Mutex::new(HashMap::new());
        let is_peer_ref = |dependent: &str, dep: &str| -> bool {
            let Some((name, _)) = parse_node_id(dep) else { return false };
            if !peer_plan.chosen.contains_key(&name) || singletons.contains(&name) || range_allows_chosen(dependent, &name) {
                return true;
            }
            let base = peers::split_node_id(dependent).0.to_string();
            let mut cache = peer_cache.lock().unwrap();
            let names = cache.entry(base.clone()).or_insert_with(|| {
                let mut n = peer_names(&base);
                n.extend(peers::split_node_id(dependent).1.iter().filter_map(|g| parse_node_id(g).map(|(n, _)| n)));
                n
            });
            names.contains(&name)
        };
        // a peer reference the package's range rejects the workspace version for keeps its own version
        let peer_fits = |dependent: &str, dep: &str| -> bool { parse_node_id(dep).is_none_or(|(name, _)| chosen_for(dependent).contains_key(&name) || !peer_plan.chosen.contains_key(&name)) };
        // versions some package depends on regularly - or as a peer whose range rejects the workspace version
        // (vitest-tester's `"vitest": "^2.0.4"` with vitest 3 chosen keeps vitest 2): they stay, next to the workspace
        // version, with their own dependencies - else the reference points at a node whose edges went to the
        // workspace version, laid out without its dependencies (vitest 2 finding a hoisted execa 2)
        let mut kept: HashSet<String> = HashSet::new();
        for (old, deps) in &edges {
            for d in deps {
                if !is_peer_ref(old, d) || !peer_fits(old, d) {
                    kept.insert(peers::split_node_id(d).0.to_string());
                }
            }
        }
        let canon_node = |id: &str| -> String {
            if kept.contains(peers::split_node_id(id).0) { peers::canonical_id(id, &chosen_for(id)) } else { canon(id) }
        };
        let before: BTreeSet<String> = edges.keys().cloned().collect();
        let mut new_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (old, deps) in &edges {
            let new = canon_node(old);
            let entry = new_edges.entry(new.clone()).or_default();
            // a node remapped to another version of a peer keeps that version's own dependencies only
            let same_version = parse_node_id(peers::split_node_id(old).0) == parse_node_id(peers::split_node_id(&new).0);
            if same_version {
                // the peer versions its id names now: a peer reference follows them - its id says typescript 5.9.2,
                // so it links 5.9.2, though the 6.0.3 it had stays as an exception for whoever pins it
                let named: HashMap<String, String> = peers::split_node_id(&new).1.into_iter().filter_map(|g| parse_node_id(peers::split_node_id(g).0)).collect();
                entry.extend(
                    deps.iter()
                        .map(|d| match (is_peer_ref(old, d), peer_fits(old, d)) {
                            (true, true) => {
                                let c = canon(d);
                                let differs = parse_node_id(peers::split_node_id(&c).0).is_some_and(|(n, v)| named.get(&n).is_some_and(|at| *at != v));
                                if differs { canonical_full(d, &chosen_for(old)) } else { c }
                            }
                            (true, false) => peers::canonical_id(d, &chosen_for(d)),
                            _ => canon_node(d),
                        })
                        .filter(|d| *d != new),
                );
            }
        }
        for id in &exception_ids {
            new_edges.entry(id.clone()).or_default();
        }
        // a reference without dependencies (a graph that recorded no peer context) goes to the complete
        // copy of the same version, when there is one
        let mut richest: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for (id, deps) in &new_edges {
            let base = peers::split_node_id(id).0.to_string();
            let e = richest.entry(base).or_insert((0, id.clone()));
            // most dependencies, then the shortest id, then the first by name: the same choice every run
            if deps.len() > e.0 || (deps.len() == e.0 && (id.len() < e.1.len() || (id.len() == e.1.len() && *id < e.1))) {
                *e = (deps.len(), id.clone());
            }
        }
        let redirect: HashMap<String, String> = new_edges
            .iter()
            .filter(|(_, deps)| deps.is_empty())
            .filter_map(|(id, _)| {
                let (n, best) = richest.get(peers::split_node_id(id).0)?;
                (*n > 0 && best != id).then(|| (id.clone(), best.clone()))
            })
            .collect();
        if !redirect.is_empty() {
            new_edges.retain(|id, _| !redirect.contains_key(id));
            for deps in new_edges.values_mut() {
                let moved: Vec<String> = deps.iter().filter(|d| redirect.contains_key(*d)).cloned().collect();
                for d in moved {
                    deps.remove(&d);
                    deps.insert(redirect[&d].clone());
                }
            }
        }
        edges = new_edges;
        let mut votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        for (name, v) in &root_votes {
            let m = votes.entry(name.clone()).or_default();
            for (id, n) in v {
                *m.entry(canon(id)).or_default() += n;
            }
        }
        for v in votes.values_mut() {
            let moved: Vec<(String, usize)> = v.iter().filter(|(id, _)| redirect.contains_key(*id)).map(|(id, n)| (id.clone(), *n)).collect();
            for (id, n) in moved {
                v.remove(&id);
                *v.entry(redirect[&id].clone()).or_default() += n;
            }
        }
        root_votes = votes;
        for (name, ver) in &peer_plan.chosen {
            let plain = format!("{name}@{ver}");
            // the complete copy (most dependencies), then the shortest id
            let id = edges
                .iter()
                .filter(|(k, _)| peers::split_node_id(k).0 == plain)
                .max_by(|a, b| a.1.len().cmp(&b.1.len()).then(b.0.len().cmp(&a.0.len())).then(b.0.cmp(a.0)))
                .map(|(k, _)| k.clone())
                .unwrap_or(plain);
            root_votes.insert(name.clone(), BTreeMap::from([(id, usize::MAX / 2)]));
        }
        report.peers = peer_plan.chosen.len();
        report.peer_variants_collapsed = before.len().saturating_sub(edges.len());
        report.peer_conflicts = peer_plan.conflicts.clone();
    }
    // the runtime's core aspects at the root, where envs and aspects require them from
    if let Some(bit_id) = root_votes.get(BIT_RUNTIME).and_then(top_vote).map(|(id, _)| id.clone()) {
        let deps: Vec<String> = edges.get(&bit_id).map(|e| e.iter().cloned().collect()).unwrap_or_default();
        let core: HashSet<&str> = crate::deps::core_aspects::CORE_ASPECT_PACKAGES.iter().copied().chain(["@teambit/harmony", "@teambit/legacy"]).collect();
        for dep in deps {
            if let Some((name, _)) = parse_node_id(&dep) {
                if core.contains(name.as_str()) && !ws_packages.contains_key(&name) {
                    root_votes.insert(name, BTreeMap::from([(dep.clone(), usize::MAX / 2)]));
                    report.core_aspects += 1;
                }
            }
        }
    }
    // a declared peer the workspace root has resolves to the root's version (Bit's pnpm runs with
    // resolvePeersFromWorkspaceRoot): `html-webpack-plugin@5.3.2` gets the workspace's webpack 5.108.4, not the
    // 5.97.1 another graph recorded - two webpacks in one build ("The 'compilation' argument must be an
    // instance of Compilation")
    {
        let root_version = |votes: &BTreeMap<String, BTreeMap<String, usize>>, q: &str| -> Option<String> {
            votes.get(q).and_then(top_vote).map(|(id, _)| id.clone())
        };
        let mut renamed: HashMap<String, String> = HashMap::new();
        let mut rewired: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (id, deps) in &edges {
            let (base, groups) = peers::split_node_id(id);
            let Some(needed) = peer_ranges.get(base) else { continue };
            let mut new_deps = deps.clone();
            let mut new_groups: BTreeSet<String> = groups.iter().map(|g| g.to_string()).collect();
            for (q, range) in needed {
                let Some(have) = deps.iter().find(|d| parse_node_id(d).is_some_and(|(n, _)| n == *q)) else { continue };
                let Some(want) = root_version(&root_votes, q) else { continue };
                let want_base = peers::split_node_id(&want).0;
                if peers::split_node_id(have).0 == want_base {
                    continue;
                }
                let fits = parse_node_id(want_base).and_then(|(_, v)| crate::semver::Semver::parse(&v)).is_some_and(|v| range::Range::parse(range).is_some_and(|r| r.satisfies(&v)));
                if !fits {
                    continue;
                }
                new_deps.remove(have);
                new_deps.insert(want.clone());
                new_groups.retain(|g| parse_node_id(g).is_none_or(|(n, _)| n != *q));
                new_groups.insert(want_base.to_string());
            }
            if new_deps != *deps {
                let variant = format!("{base}{}", new_groups.iter().map(|g| format!("({g})")).collect::<String>());
                renamed.insert(id.clone(), variant.clone());
                rewired.entry(variant).or_insert(new_deps);
            }
        }
        if !renamed.is_empty() {
            edges.retain(|id, _| !renamed.contains_key(id));
            for (id, deps) in rewired {
                edges.entry(id).or_insert(deps);
            }
            for deps in edges.values_mut() {
                let moved: Vec<String> = deps.iter().filter(|d| renamed.contains_key(*d)).cloned().collect();
                for d in moved {
                    deps.remove(&d);
                    deps.insert(renamed[&d].clone());
                }
            }
            for votes in root_votes.values_mut() {
                let moved: Vec<(String, usize)> = votes.iter().filter(|(id, _)| renamed.contains_key(*id)).map(|(id, n)| (id.clone(), *n)).collect();
                for (id, n) in moved {
                    votes.remove(&id);
                    *votes.entry(renamed[&id].clone()).or_default() += n;
                }
            }
        }
        // ...and the root's copy of a version is the only one (dedupePeerDependents)
        dedupe_to_root_copies(&mut edges, &mut root_votes, &peer_ranges, &exception_ids);
    }
    // peers next to their dependents (pnpm's layout): a package whose graph entry didn't record its peers
    // (`react-dom@19.2.9` with no `(react@…)`) gets them linked at the workspace's version, else it finds
    // whatever is hoisted (react 17 under react-dom 19: "Cannot read properties of undefined (reading 'S')")
    {
        let workspace_version = |q: &str| -> Option<String> {
            root_votes.get(q).and_then(top_vote).map(|(id, _)| id.clone())
        };
        let mut all: BTreeSet<String> = edges.keys().cloned().collect();
        for nbs in edges.values() {
            all.extend(nbs.iter().cloned());
        }
        for n in all.clone() {
            let base = peers::split_node_id(&n).0.to_string();
            let Some(needed) = peer_ranges.get(&base) else { continue };
            let Some((self_name, _)) = parse_node_id(&base) else { continue };
            let have: HashSet<String> = edges.get(&n).into_iter().flatten().filter_map(|d| parse_node_id(d).map(|(name, _)| name)).collect();
            let mut add: Vec<String> = Vec::new();
            for (q, range) in needed {
                if *q == self_name || have.contains(q) || ws_packages.contains_key(q) {
                    continue;
                }
                let Some(id) = workspace_version(q) else { continue };
                // never a version outside the peer's range when the install has one inside it (the newest)
                let r = range::Range::parse(range);
                let version_of = |id: &str| parse_node_id(peers::split_node_id(id).0).and_then(|(_, v)| crate::semver::Semver::parse(&v));
                let fits = |id: &str| r.as_ref().is_none_or(|r| version_of(id).is_some_and(|v| r.satisfies(&v)));
                if fits(&id) {
                    add.push(id);
                    continue;
                }
                let inside = all
                    .iter()
                    .filter(|c| parse_node_id(c).is_some_and(|(n, _)| n == *q) && fits(c))
                    .max_by(|a, b| version_of(a).cmp(&version_of(b)).then(edges.get(*a).map_or(0, |e| e.len()).cmp(&edges.get(*b).map_or(0, |e| e.len()))).then(b.len().cmp(&a.len())));
                add.push(inside.cloned().unwrap_or(id));
            }
            if !add.is_empty() {
                edges.entry(n).or_default().extend(add);
            }
        }
    }
    // the versions a component gets in its own node_modules that its stored graph doesn't record (a component without
    // one - snapped by bitx - or changed since its snap): its declared component versions and the newest version
    // its own ranges allow. Each is a start in the component's context (pnpm resolves a component importer's peers from
    // its own dependencies and the workspace root) - not whatever context reached that version first: an env's,
    // whose peers come from the policy alone (cloud-provider@0.0.49 with another @apollo/client than the component's)
    let own_starts: BTreeMap<String, String> = {
        let ids: HashSet<&ComponentId> = comps.iter().map(|c| &c.id).collect();
        let mut bases: BTreeSet<String> = BTreeSet::new();
        for st in status_report.components.iter().filter(|st| ids.contains(&st.id)) {
            for d in st.issues.ordered.components.iter().filter(|d| d.peer_range.is_none() && !d.version.is_empty() && !ws_packages.contains_key(&d.package_name)) {
                if aspect_rule.is_aspect(&d.package_name) && aspect_rule.app_pins(&st.id, &d.package_name).is_none() {
                    continue;
                }
                let version = if crate::hash::is_hash(&d.version) { format!("0.0.0-{}", d.version) } else { d.version.clone() };
                bases.insert(format!("{}@{version}", d.package_name));
            }
        }
        // (and the env's whole peer set a component gets from its env's root: EnvRoots::peer_set)
        let env_sets = status_report.components.iter().filter(|st| ids.contains(&st.id)).flat_map(|st| {
            env_rooted.peer_set(st).into_iter().filter(|(n, _)| !ws_packages.contains_key(n)).filter_map(move |(n, v)| Some((st.id.clone(), n, v.clone(), range::Range::parse(&v)?)))
        });
        let mut versions_of: HashMap<String, Vec<(crate::semver::Semver, String)>> = HashMap::new();
        for id in edges.keys() {
            if let Some((n, v)) = parse_node_id(peers::split_node_id(id).0) {
                if let Some(s) = crate::semver::Semver::parse(&v) {
                    versions_of.entry(n).or_default().push((s, v));
                }
            }
        }
        let mut starts_seen: HashSet<(String, String)> = HashSet::new();
        for (cid, name, raw, r) in own_ranges(&status_report, &comps, &ws_packages, &root_deps, env_rooted).into_iter().chain(env_sets) {
            if aspect_rule.is_aspect(&name) && aspect_rule.app_pins(&cid, &name).is_none() {
                continue;
            }
            if !starts_seen.insert((name.clone(), raw)) {
                continue;
            }
            let newest = versions_of.get(&name).into_iter().flatten().filter(|(s, _)| r.satisfies(s)).map(|(s, v)| (s.clone(), v.clone())).max_by(|a, b| a.0.cmp(&b.0));
            if let Some((_, v)) = newest {
                bases.insert(format!("{name}@{v}"));
            }
        }
        // one node per version: the complete copy (most dependencies), then the shortest id, then the first by name
        let mut best: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for (id, deps) in &edges {
            let base = peers::split_node_id(id).0;
            if !bases.contains(base) {
                continue;
            }
            let e = best.entry(base.to_string()).or_insert((deps.len(), id.clone()));
            if deps.len() > e.0 || (deps.len() == e.0 && (id.len() < e.1.len() || (id.len() == e.1.len() && *id < e.1))) {
                *e = (deps.len(), id.clone());
            }
        }
        best.into_iter().map(|(base, (_, id))| (base, id)).collect()
    };
    // optional peers as pnpm resolves them: from the packages above each dependent, a variant per context, and none
    // when nothing above provides one (an env's eslint parser gets no workspace typescript: Node finds the env's own)
    let renamed: HashMap<String, String> = {
        let mut optional: HashMap<String, BTreeSet<String>> = HashMap::new();
        let store = Store::open().ok();
        // a peer the package also depends on is its own dependency (the manifest, when the store has it, says)
        let own_dependency = |id: &str| -> Box<dyn Fn(&String) -> bool> {
            let manifest = store
                .as_ref()
                .zip(integrity.get(id))
                .filter(|(st, i)| st.has(i))
                .and_then(|(st, i)| st.path_for(i).ok())
                .and_then(|d| fs::read(d.join("package.json")).ok())
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            match manifest {
                Some(m) => Box::new(move |q: &String| m["dependencies"].get(q).is_some() || m["optionalDependencies"].get(q).is_some()),
                None => Box::new(|_: &String| false),
            }
        };
        for (id, names) in &recorded_peers {
            let required: HashSet<&str> = peer_ranges.get(id).into_iter().flatten().map(|(q, _)| q.as_str()).collect();
            let mut opt: BTreeSet<String> = names.iter().filter(|q| !required.contains(q.as_str())).cloned().collect();
            if opt.is_empty() {
                continue;
            }
            let depends = own_dependency(id);
            opt.retain(|q| !depends(q));
            if !opt.is_empty() {
                optional.insert(id.clone(), opt);
            }
        }
        let link = |node: &str, dep: &str| pnpm_lock::link_name(&aliases, node, dep).unwrap_or_default();
        let fixed = |id: &str| parse_node_id(id).is_none_or(|(name, ver)| ws_packages.contains_key(&name) || foreign.contains(&format!("{name}@{ver}")));
        let root: BTreeMap<String, String> = root_votes
            .iter()
            .filter(|(name, _)| !ws_packages.contains_key(*name))
            .filter_map(|(name, votes)| top_vote(votes).map(|(id, _)| (name.clone(), id.clone())))
            .collect();
        // ...and the required peers whose declared range rejects the version the root links (react-swipeable's
        // `"react": "^16.8.3 || ^17"` with React 19 at the root): pnpm resolves them from the context all the same, out of
        // range, so a component's dependency gets the component's React - not another version a stored graph
        // recorded next to it (two Reacts in one test: "Cannot read properties of null (reading 'useRef')")
        let mut required: HashMap<String, BTreeSet<String>> = HashMap::new();
        for (id, ranges) in &peer_ranges {
            let rejected: BTreeSet<String> = ranges
                .iter()
                .filter(|(q, range)| {
                    root.get(q)
                        .and_then(|id| parse_node_id(peers::split_node_id(id).0))
                        .and_then(|(_, v)| crate::semver::Semver::parse(&v))
                        .is_some_and(|v| range::Range::parse(range).is_some_and(|r| !r.satisfies(&v)))
                })
                .map(|(q, _)| q.clone())
                .collect();
            if rejected.is_empty() {
                continue;
            }
            let depends = own_dependency(id);
            let rejected: BTreeSet<String> = rejected.into_iter().filter(|q| !depends(q)).collect();
            if !rejected.is_empty() {
                required.insert(id.clone(), rejected);
            }
        }
        let policy: BTreeSet<String> = root_deps.keys().cloned().collect();
        let envs: HashSet<String> = env_versions.iter().map(|(p, v)| format!("{p}@{v}")).collect();
        // what's linked from outside the graph: every root candidate, components' own copies
        let mut extra: Vec<String> = root_votes.values().flat_map(|v| v.keys().cloned()).collect();
        extra.extend(pinned_exceptions.values().cloned());
        extra.extend(own_starts.values().cloned());
        for (_, g) in &graphs {
            for e in g["edges"].as_array().into_iter().flatten().filter(|e| e["id"] == ".") {
                extra.extend(e["neighbours"].as_array().into_iter().flatten().filter_map(|n| n["id"].as_str()).map(|raw| canonical_full(raw, &peer_plan.chosen)));
            }
        }
        // a start no node has any more - a graph's direct dependency recorded with peers an earlier step rewired to the
        // root's copy (`eslint-plugin-jest@27.6.3(…)(typescript@5.8.3)` went to the `typescript@5.5.3` one) - is that
        // copy: else it's laid out as a node of its own, with no dependencies at all
        let stale: HashMap<String, String> = {
            let referenced: HashSet<&String> = edges.values().flatten().collect();
            let mut by_base: HashMap<&str, Vec<&String>> = HashMap::new();
            for k in edges.keys() {
                by_base.entry(peers::split_node_id(k).0).or_default().push(k);
            }
            extra
                .iter()
                .filter(|id| !edges.contains_key(*id) && !referenced.contains(id))
                .filter_map(|id| {
                    let (base, groups) = peers::split_node_id(id);
                    let shared = |k: &str| peers::split_node_id(k).1.iter().filter(|g| groups.contains(g)).count();
                    let best = by_base.get(base)?.iter().max_by(|a, b| {
                        shared(a).cmp(&shared(b)).then(edges[**a].len().cmp(&edges[**b].len())).then(b.len().cmp(&a.len())).then(b.cmp(a))
                    })?;
                    Some((id.clone(), (*best).clone()))
                })
                .collect()
        };
        let mut extra: Vec<String> = extra.into_iter().map(|id| stale.get(&id).cloned().unwrap_or(id)).collect();
        extra.sort();
        extra.dedup();
        let graph = optional_peers::Graph { edges: &edges, optional: &optional, required: &required, link_name: &link, fixed: &fixed };
        let r = optional_peers::resolve(&graph, &optional_peers::Starts { root: &root, policy: &policy, envs: &envs, extra });
        edges = r.edges;
        for votes in root_votes.values_mut() {
            let moved: Vec<(String, usize)> = votes.iter().filter(|(id, _)| r.renamed.contains_key(*id)).map(|(id, n)| (id.clone(), *n)).collect();
            for (id, n) in moved {
                votes.remove(&id);
                *votes.entry(r.renamed[&id].clone()).or_default() += n;
            }
        }
        for own in pinned_exceptions.values_mut() {
            if let Some(new) = r.renamed.get(own) {
                *own = new.clone();
            }
        }
        let mut renamed = r.renamed;
        for (old, best) in stale {
            let now = renamed.get(&best).cloned().unwrap_or(best);
            renamed.insert(old, now);
        }
        renamed
    };
    // a node id recorded in a component's graph → the node it is now
    // Bit's own harmony and legacy: no package gets a copy of its own (legacy's install overrides `@teambit/legacy@*`
    // and `@teambit/harmony@*` to `-` in every manifest - removedCoreDependencyOverrides, lynx.ts - and links the
    // running Bit's): an aspect package with its own harmony 0.4.6 next to Bit's 0.4.12 gives a component two `Aspect`
    // and `SlotRegistry` types. A workspace policy pinning harmony makes it that version everywhere (legacy's
    // forcedHarmonyVersion override): the root's
    if !full_runtime() && !is_bitx_tool_install(&ws.root) {
        let forced = ws.config()?.is_some_and(|c| harmony_in_policy(&c));
        let forced_root: Option<String> = forced.then(|| root_votes.get("@teambit/harmony").and_then(top_vote).map(|(id, _)| id.clone())).flatten();
        let owned = |id: &str| parse_node_id(id).is_some_and(|(n, _)| n == "@teambit/legacy" || (n == "@teambit/harmony" && !forced));
        let harmony = |id: &str| parse_node_id(id).is_some_and(|(n, _)| n == "@teambit/harmony");
        edges.retain(|id, _| !owned(id));
        for (id, deps) in edges.iter_mut() {
            deps.retain(|d| !owned(d));
            if let Some(root) = forced_root.as_ref().filter(|r| !harmony(id) && deps.iter().any(|d| harmony(d) && d != *r)) {
                deps.retain(|d| !harmony(d));
                deps.insert(root.clone());
            }
        }
        for name in ["@teambit/legacy", "@teambit/harmony"] {
            if bit_owns_root(name, forced) {
                root_votes.remove(name);
            }
        }
    }
    let follow = |id: String| -> String { renamed.get(&id).cloned().unwrap_or(id) };
    // every node: those with edges plus leaf neighbours
    let mut nodes: BTreeSet<String> = edges.keys().cloned().collect();
    for nbs in edges.values() {
        nodes.extend(nbs.iter().cloned());
    }
    for votes in root_votes.values() {
        nodes.extend(votes.keys().cloned());
    }
    // a stored graph's version of a package the workspace policy decides, outside the policy's range (the policy
    // moved on, e.g. bitx update): not installed, and neither is what only it depends on - it may not even be
    // published. A version some component's config pins stays, and one a component gets from its env's root
    // (from_env_root).
    {
        let pinned: HashSet<String> = status_report
            .components
            .iter()
            .flat_map(|st| {
                // (and every peer its env's root has: the env's compiler 6.0.0 beside the policy's 5.0.0)
                let from_root = env_rooted.entries(st).into_iter().chain(env_rooted.peer_set(st)).map(|(n, _)| n);
                st.issues.ordered.packages.iter().filter(|p| p.source == "config").map(|p| p.name.clone()).chain(from_root)
            })
            .collect();
        let outside: Vec<String> = nodes
            .iter()
            .filter(|n| {
                parse_node_id(peers::split_node_id(n).0).is_some_and(|(name, ver)| {
                    !pinned.contains(name.as_str())
                        && root_deps.get(&name).and_then(|r| range::Range::parse(r)).is_some_and(|r| crate::semver::Semver::parse(&ver).is_some_and(|v| !r.satisfies(&v)))
                })
            })
            .cloned()
            .collect();
        if !outside.is_empty() {
            let reach = |start: Vec<String>| -> HashSet<String> {
                let mut seen: HashSet<String> = HashSet::new();
                let mut stack = start;
                while let Some(n) = stack.pop() {
                    if seen.insert(n.clone()) {
                        stack.extend(edges.get(&n).into_iter().flatten().cloned());
                    }
                }
                seen
            };
            let outside_set: HashSet<&String> = outside.iter().collect();
            let candidates = reach(outside.clone());
            // (what the root links stays with what it reaches, though an outside version reaches it too: the policy's own
            // version that an older version's dependencies cycle back to - else the root's link has no node)
            let roots = root_votes.values().flat_map(|v| v.keys()).filter(|id| !outside_set.contains(id)).cloned();
            let kept = reach(nodes.iter().filter(|n| !candidates.contains(*n)).cloned().chain(roots).collect());
            let drop: HashSet<String> = candidates.into_iter().filter(|n| !kept.contains(n)).collect();
            nodes.retain(|n| !drop.contains(n));
            edges.retain(|n, _| !drop.contains(n));
        }
    }
    // workspace components are linked, not installed - except the published versions external packages
    // depend on: like pnpm, a package gets the versions it was published with, not the workspace's copy
    // (a package published against carousel@4.8.9 keeps it, whatever version the workspace has); other platforms'
    // binaries are skipped
    // only versions recorded as published (with an integrity): one recorded without (a snap linked in the
    // workspace that built it) stays a link to the workspace component
    let published_ws: HashSet<String> = edges
        .values()
        .flatten()
        .filter(|d| parse_node_id(peers::split_node_id(d).0).is_some_and(|(name, ver)| ws_packages.contains_key(&name) && integrity.contains_key(&format!("{name}@{ver}"))))
        // (a workspace aspect is always the component - except a version a Harmony app pins for itself)
        .filter(|d| parse_node_id(d).is_some_and(|(name, _)| !aspect_rule.is_aspect(&name)) || app_nodes.contains(*d))
        .cloned()
        .collect();
    // (a workspace component's node that is its link: never laid out from the store, never looked up in a registry -
    // whatever version form it has, a snap's raw hash included)
    let workspace_link = |n: &str| parse_node_id(peers::split_node_id(n).0).is_some_and(|(name, _)| ws_packages.contains_key(&name)) && !published_ws.contains(n) && !app_nodes.contains(n);
    nodes.retain(|n| !workspace_link(n) && parse_node_id(n).is_some_and(|(name, ver)| !foreign.contains(&format!("{name}@{ver}"))));
    report.skipped_other_platforms = foreign.len();
    // every package laid out with its own dependencies (pnpm's invariant): a node the plan left without one its recorded
    // entry lists - a peer variant whose edges went to another version, a node only a later step named - gets it, at the
    // version recorded (its laid-out node), else it finds whatever is hoisted in its place. Peers (resolved from the
    // context), Bit's own packages, other platforms' binaries and workspace components are the plan's to decide.
    // What a package depends on: bit.lock's entry, else what the stored graphs record for that version (a package only
    // a graph describes: a reference an earlier step renamed - `webpack@5.106.2` where the graph has its
    // `webpack@5.106.2(…)` variant - has none of that variant's edges), else its manifest, at a version the plan has
    // (the planned packages' manifests read side by side first - most already read for the bit.lock entries' check)
    manifests.preload(nodes.iter().filter_map(|n| integrity.get(peers::split_node_id(n).0)).map(String::as_str));
    // dependencies the plan links elsewhere or not at all, whatever a manifest declares: removed by an override, aspects
    // (one copy per workspace) and Bit's core aspects (Bit's runtime's)
    let override_removed: HashSet<String> = overrides.iter().filter(|o| matches!(o.target, overrides::Target::Remove)).map(|o| o.dep.name.clone()).collect();
    let plan_decides = |name: &str| override_removed.contains(name) || aspect_rule.is_aspect(name) || crate::deps::core_aspects::is_core_aspect_package(name);
    let graph_deps = recorded_graph_deps(&graphs);
    // (`start`: the nodes to heal, and what healing them plans in turn - every node here; the nodes the own peer
    // contexts plan below, again)
    let heal = |nodes: &mut BTreeSet<String>, edges: &mut BTreeMap<String, BTreeSet<String>>, start: Vec<String>| {
        let mut by_base: HashMap<String, Vec<String>> = HashMap::new();
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        for n in nodes.iter() {
            let base = peers::split_node_id(n).0;
            by_base.entry(base.to_string()).or_default().push(n.clone());
            if let Some((name, _)) = parse_node_id(base) {
                by_name.entry(name).or_default().push(n.clone());
            }
        }
        // the copy with the most dependencies, then the shortest id
        let richest = |ids: &[String], edges: &BTreeMap<String, BTreeSet<String>>| -> Option<String> {
            ids.iter().max_by(|a, b| edges.get(*a).map_or(0, |e| e.len()).cmp(&edges.get(*b).map_or(0, |e| e.len())).then(b.len().cmp(&a.len())).then(b.cmp(a))).cloned()
        };
        // the highest version of `name` the plan has that `spec` allows
        let in_range = |name: &str, spec: &str, by_name: &HashMap<String, Vec<String>>, edges: &BTreeMap<String, BTreeSet<String>>| -> Option<String> {
            let r = range::Range::parse(spec)?;
            let version_of = |id: &str| parse_node_id(peers::split_node_id(id).0).and_then(|(_, v)| crate::semver::Semver::parse(&v));
            let fits: Vec<String> = by_name.get(name)?.iter().filter(|id| version_of(id).is_some_and(|v| r.satisfies(&v))).cloned().collect();
            let best = fits.iter().filter_map(|id| version_of(id)).max()?;
            richest(&fits.into_iter().filter(|id| version_of(id).as_ref() == Some(&best)).collect::<Vec<_>>(), edges)
        };
        let skipped = |name: &str, peers_of: Option<&HashSet<String>>| peers_of.is_some_and(|p| p.contains(name)) || ws_packages.contains_key(name) || matches!(name, "@teambit/legacy" | "@teambit/harmony");
        let mut queue: Vec<String> = start;
        let mut visited: HashSet<String> = HashSet::new();
        let mut healed = 0usize;
        while let Some(n) = queue.pop() {
            if !visited.insert(n.clone()) {
                continue;
            }
            let base = peers::split_node_id(&n).0.to_string();
            let have: HashSet<String> = edges.get(&n).into_iter().flatten().filter_map(|d| pnpm_lock::link_name(&aliases, &n, d)).collect();
            let peers_of = recorded_peers.get(&base);
            let manifest = integrity.get(&base).and_then(|i| manifests.get(i));
            // (link name, recorded dependency)
            let recorded: Vec<(String, String)> = match cache_pkgs.get(&base) {
                Some(entry) => entry["deps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| d.as_str())
                    .filter_map(|d| Some((entry["aliases"][d].as_str().map(String::from).or_else(|| parse_node_id(peers::split_node_id(d).0).map(|(n, _)| n))?, d.to_string())))
                    .collect(),
                None => graph_deps.get(&base).into_iter().flatten().filter_map(|d| Some((pnpm_lock::link_name(&aliases, &n, d)?, d.clone()))).collect(),
            };
            let from_graph = !cache_pkgs.contains_key(&base);
            let mut add: Vec<String> = Vec::new();
            let mut linked: HashSet<String> = have.clone();
            for (link, d) in &recorded {
                let d_base = peers::split_node_id(d).0;
                let Some((name, _)) = parse_node_id(d_base) else { continue };
                if linked.contains(link) || skipped(&name, peers_of) || foreign.contains(d_base) || (from_graph && plan_decides(&name)) {
                    continue;
                }
                // its node: the recorded version's, else the version the plan has that the declared range allows, else
                // the recorded version as a node of its own (its dependencies healed in turn)
                let declared = manifest.as_ref().and_then(|m| m["dependencies"][link.as_str()].as_str().or_else(|| m["optionalDependencies"][link.as_str()].as_str()).map(String::from));
                let target = by_base
                    .get(d_base)
                    .and_then(|ids| richest(ids, &edges))
                    .or_else(|| declared.as_deref().and_then(|spec| in_range(&name, spec, &by_name, &edges)))
                    .or_else(|| integrity.contains_key(d_base).then(|| d_base.to_string()));
                let Some(target) = target.filter(|t| *t != n) else { continue };
                if !nodes.contains(&target) {
                    nodes.insert(target.clone());
                    by_base.entry(d_base.to_string()).or_default().push(target.clone());
                    by_name.entry(name.clone()).or_default().push(target.clone());
                    queue.push(target.clone());
                }
                linked.insert(link.clone());
                add.push(target);
            }
            // ...and what its manifest declares that nothing recorded: the version the plan has that its range allows,
            // else the exact version it pins when that one is recorded (resolved, with an integrity) - a node of its own,
            // its dependencies healed in turn
            if let Some(m) = &manifest {
                for (name, spec) in undeclared_links(m, &linked) {
                    if skipped(&name, peers_of) || plan_decides(&name) {
                        continue;
                    }
                    let pinned = format!("{name}@{}", spec.trim());
                    let target = in_range(&name, &spec, &by_name, &edges).or_else(|| (integrity.contains_key(&pinned) && !foreign.contains(&pinned) && pinned != n).then(|| pinned.clone()));
                    if let Some(target) = target {
                        if !nodes.contains(&target) {
                            nodes.insert(target.clone());
                            by_base.entry(target.clone()).or_default().push(target.clone());
                            by_name.entry(name.clone()).or_default().push(target.clone());
                            queue.push(target.clone());
                        }
                        linked.insert(name);
                        add.push(target);
                    }
                }
            }
            if !add.is_empty() {
                healed += 1;
                if healed <= 20 {
                    crate::progress::log(&format!("install: {n} was planned without {} of its dependencies ({}): linked", add.len(), add.join(", ")));
                }
                edges.entry(n.clone()).or_default().extend(add);
            }
        }
        if healed > 20 {
            crate::progress::log(&format!("install: {healed} packages were planned without some of their dependencies: linked"));
        }
    };
    let start: Vec<String> = nodes.iter().cloned().collect();
    heal(&mut nodes, &mut edges, start);

    // pnpm's per-project peers for a component's own versions: a component with its own version of a peer (react 18
    // beside the root's 19) gets the packages in its folder that peer on it - its own next 14, its own react-dom 18, the
    // root's version of a library it shares - as variants built against its version, laid out as nodes of their own.
    // Linked from its folder in their place (own_ctx: (component dir, node) → variant); the root's nodes stay as they are.
    // Without them, next 14 renders with its own React 18 and resolves React 19 inside: two Reacts in one build
    let mut own_ctx: HashMap<(String, String), String> = HashMap::new();
    let mut own_ctx_links: Vec<(ComponentId, String, String)> = Vec::new();
    // (hoisted: no virtual store to lay variants out in - the packages that peer on the component's version are copied
    // into its folder instead, where Node finds its version from them; pnpm mode: pnpm resolves its importers' peers)
    let hoisted_layout = hoisted::enabled(ws.config()?.as_ref());
    if !pnpm_mode {
        let policy_harmony = ws.config()?.is_some_and(|c| harmony_in_policy(&c));
        let peer_names: HashSet<&String> = recorded_peers.values().flatten().collect();
        let version_of = |id: &str| parse_node_id(peers::split_node_id(id).0).map(|(_, v)| v);
        let root_node = |name: &str| root_votes.get(name).and_then(top_vote).map(|(id, _)| id.clone());
        let mut by_name: HashMap<String, Vec<(crate::semver::Semver, String)>> = HashMap::new();
        for n in nodes.iter().filter(|n| !foreign.contains(peers::split_node_id(n).0)) {
            if let Some((name, v)) = parse_node_id(peers::split_node_id(n).0) {
                if let Some(sv) = crate::semver::Semver::parse(&v) {
                    by_name.entry(name).or_default().push((sv, n.clone()));
                }
            }
        }
        // an edge target the plan left out - an id only a stored dependency graph names (a variant whose planned copy has
        // other peers), not another platform's binary nor a workspace component's link: in a component's context its
        // planned copy (the same package and version, the most peers in common) stands in for it, so its variant is
        // made from a node with all its dependencies. One with no planned copy stays as it is (never walked)
        let planned_copy: HashMap<String, String> = {
            let mut by_base: HashMap<&str, Vec<&String>> = HashMap::new();
            for n in &nodes {
                by_base.entry(peers::split_node_id(n).0).or_default().push(n);
            }
            edges
                .values()
                .flatten()
                .filter(|d| !nodes.contains(*d) && !workspace_link(d) && !foreign.contains(peers::split_node_id(d).0))
                .filter_map(|d| {
                    let (base, groups) = peers::split_node_id(d);
                    let shared = |k: &str| peers::split_node_id(k).1.iter().filter(|g| groups.contains(g)).count();
                    let deps_of = |k: &str| edges.get(k).map_or(0, |e| e.len());
                    let best = by_base.get(base)?.iter().max_by(|a, b| shared(a).cmp(&shared(b)).then(deps_of(a).cmp(&deps_of(b))).then(b.len().cmp(&a.len())).then(b.cmp(a)))?;
                    Some((d.clone(), (*best).clone()))
                })
                .collect()
        };
        let mut new_nodes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for c in &comps {
            let Some(st) = status_report.components.iter().find(|st| st.id == c.id) else { continue };
            let declared: Vec<(String, range::Range)> = st
                .issues
                .ordered
                .packages
                .iter()
                .filter(|p| !p.version.is_empty() && (p.lifecycle != "peer" || from_env_root(p, env_rooted.on)) && !ws_packages.contains_key(&p.name) && !bit_owns_root(&p.name, policy_harmony))
                .filter_map(|p| {
                    let version = env_rooted.range(st, p).unwrap_or_else(|| p.version.clone());
                    range::Range::parse(&version).map(|r| (p.name.clone(), r))
                })
                .collect();
            // ...and its runtime and dev component dependencies outside the workspace, at their exact versions (an old
            // theme at 0.0.29 beside the root's 2.x: the inputs peering on it get the component's)
            let comp_pins: Vec<(String, range::Range)> = own_component_pins(st, &ws_packages, &root_deps)
                .filter(|(n, _)| !bit_owns_root(n, policy_harmony) && !st.issues.ordered.packages.iter().any(|p| p.name == *n && p.lifecycle != "peer"))
                .filter_map(|(n, v)| range::Range::parse(&v).map(|r| (n, r)))
                .collect();
            // ...and every peer its env's root gives it (EnvRoots::peer_set): the packages it uses get the env's whole
            // peer set - `@testing-library/react` built against the env's react-dom 18 beside its react 18, not the
            // root's react-dom 19 (two Reacts: "Cannot read properties of undefined")
            let env_set: Vec<(String, range::Range)> = env_rooted
                .peer_set(st)
                .into_iter()
                .filter(|(n, _)| !ws_packages.contains_key(n) && !bit_owns_root(n, policy_harmony) && !declared.iter().any(|(d, _)| d == n))
                .filter_map(|(n, v)| range::Range::parse(&v).map(|r| (n, r)))
                .collect();
            let missing_any: Vec<(String, range::Range)> = if env_rooted.on && !env_set.is_empty() {
                st.issues
                    .missing_packages
                    .iter()
                    .filter(|n| !ws_packages.contains_key(*n) && !declared.iter().chain(&env_set).any(|(d, _)| d == *n))
                    .filter_map(|n| Some((n.clone(), range::Range::parse("*")?)))
                    .collect()
            } else {
                Vec::new()
            };
            let satisfies = |r: &range::Range, id: &str| version_of(id).and_then(|v| crate::semver::Semver::parse(&v)).is_some_and(|v| r.satisfies(&v));
            // its own peer versions: a peer it declares whose root version its range rejects - the newest it allows
            let mut own: BTreeMap<String, String> = BTreeMap::new();
            for (name, r) in declared.iter().chain(&comp_pins).chain(&env_set) {
                // (no root version - envs disagreeing on it: none goes to the root - its env's is its own all the same)
                let root_fits = match root_node(name) {
                    Some(id) => satisfies(r, &id),
                    None => !env_set.iter().any(|(n, _)| n == name),
                };
                if !peer_names.contains(name) || root_fits {
                    continue;
                }
                let Some((_, node)) = by_name.get(name).into_iter().flatten().filter(|(v, _)| r.satisfies(v)).max_by(|a, b| a.0.cmp(&b.0).then(b.1.len().cmp(&a.1.len()))) else { continue };
                // (the start as the optional peers pass named it: else any variant of that version, one built against
                // another react than the component's included)
                let node = own_starts.get(peers::split_node_id(node).0).map(|id| follow(id.clone())).filter(|id| nodes.contains(id)).unwrap_or_else(|| node.clone());
                own.insert(name.clone(), node);
            }
            if own.is_empty() {
                continue;
            }
            let own_versions: BTreeMap<String, String> = own.iter().filter_map(|(n, id)| version_of(id).map(|v| (n.clone(), v))).collect();
            // a node in the component's context: its peers on the component's own versions, its dependencies likewise
            fn in_context(
                n: &str,
                own: &BTreeMap<String, String>,
                own_versions: &BTreeMap<String, String>,
                edges: &BTreeMap<String, BTreeSet<String>>,
                recorded_peers: &HashMap<String, HashSet<String>>,
                nodes: &BTreeSet<String>,
                planned: &HashMap<String, String>,
                memo: &mut HashMap<String, String>,
                new_nodes: &mut BTreeMap<String, BTreeSet<String>>,
            ) -> String {
                // (an edge target the plan left out: its planned copy's variant, else itself - never a variant made from
                // edges no planned node has)
                if !nodes.contains(n) {
                    return match planned.get(n) {
                        Some(p) => in_context(p, own, own_versions, edges, recorded_peers, nodes, planned, memo, new_nodes),
                        None => n.to_string(),
                    };
                }
                let base = peers::split_node_id(n).0;
                let peers_of = recorded_peers.get(base);
                let deps = edges.get(n).cloned().unwrap_or_default();
                // a package depending on one of the component's peers itself (jest-config's own @babel/core) gives its
                // own dependencies that one - pnpm resolves a peer from the nearest parent that has it: the component's
                // version stops there (else jest-config's slot named @babel/core 7.26.9 links its own 7.28.3)
                let shadowed: BTreeSet<String> =
                    deps.iter().filter_map(|d| parse_node_id(peers::split_node_id(d).0).map(|(m, _)| m)).filter(|m| own.contains_key(m) && !peers_of.is_some_and(|p| p.contains(m))).collect();
                if !shadowed.is_empty() {
                    let narrowed: BTreeMap<String, String> = own.iter().filter(|(k, _)| !shadowed.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
                    if narrowed.is_empty() {
                        return n.to_string();
                    }
                    let narrowed_versions: BTreeMap<String, String> = own_versions.iter().filter(|(k, _)| narrowed.contains_key(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
                    return in_context(n, &narrowed, &narrowed_versions, edges, recorded_peers, nodes, planned, memo, new_nodes);
                }
                // (keyed by the node and the component versions in play: `<node>\0<names>`)
                let key = format!("{n}\0{}", own.keys().cloned().collect::<Vec<_>>().join(","));
                if let Some(v) = memo.get(&key) {
                    return v.clone();
                }
                // (a cycle back to a node being decided: that node as it is)
                memo.insert(key.clone(), n.to_string());
                let mut out: BTreeSet<String> = BTreeSet::new();
                for d in &deps {
                    let name = parse_node_id(d).map(|(n, _)| n).unwrap_or_default();
                    let target = match own.get(&name) {
                        Some(o) if peers_of.is_some_and(|p| p.contains(&name)) => in_context(o, own, own_versions, edges, recorded_peers, nodes, planned, memo, new_nodes),
                        _ => in_context(d, own, own_versions, edges, recorded_peers, nodes, planned, memo, new_nodes),
                    };
                    out.insert(target);
                }
                if out == deps {
                    return n.to_string();
                }
                let mut id = peers::canonical_id(n, own_versions);
                if id == n {
                    // (only a dependency changed: the component's versions it reaches named, as pnpm names a transitive
                    // peer - its own peers and those its changed dependencies carry, not every version the component has)
                    let reached: BTreeMap<String, String> = own_versions
                        .iter()
                        .filter(|(q, v)| {
                            peers_of.is_some_and(|p| p.contains(*q)) || out.iter().filter(|t| !deps.contains(*t)).any(|t| peers::split_node_id(t).0 == format!("{q}@{v}") || t.contains(&format!("({q}@{v}")))
                        })
                        .map(|(q, v)| (q.clone(), v.clone()))
                        .collect();
                    id = with_peer_groups(n, if reached.is_empty() { own_versions } else { &reached });
                }
                if !nodes.contains(&id) {
                    new_nodes.entry(id.clone()).or_insert(out);
                }
                memo.insert(key, id.clone());
                id
            }
            // what's walked in its context: its packages, and the component dependencies that are its own versions or
            // peer on one (legacy links those in its folder; one only reaching a peer further down stays the root's)
            let walked: Vec<&(String, range::Range)> = declared
                .iter()
                .chain(comp_pins.iter().filter(|(name, r)| {
                    own.contains_key(name)
                        || by_name.get(name).into_iter().flatten().filter(|(v, _)| r.satisfies(v)).any(|(_, n)| recorded_peers.get(peers::split_node_id(n).0).is_some_and(|p| p.iter().any(|q| own.contains_key(q))))
                }))
                // (its env's peers, and what it imports that wasn't installed yet - no dependency entry: the root's
                // copies of them are its too, built against its env's peers - react-dom 18 against its react 18)
                .chain(&env_set)
                .chain(&missing_any)
                .collect();
            let mut memo: HashMap<String, String> = HashMap::new();
            let mut ctx_new_nodes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (name, r) in walked {
                let root = root_node(name);
                for (_, n) in by_name.get(name).into_iter().flatten().filter(|(v, _)| r.satisfies(v)) {
                    let v = in_context(n, &own, &own_versions, &edges, &recorded_peers, &nodes, &planned_copy, &mut memo, &mut ctx_new_nodes);
                    if v != *n && !hoisted_layout {
                        own_ctx.insert((c.root_dir.to_string(), node_dir(n)), v.clone());
                        // the root's version, linked from the root: its variant goes in the component's folder
                        if root.as_deref() == Some(n.as_str()) {
                            own_ctx_links.push((c.id.clone(), name.clone(), v));
                        }
                    }
                }
            }
            if hoisted_layout {
                // each package whose context changed, copied into the component's folder as it is (one version per name:
                // two in its tree can't both be there, so neither is)
                let mut by_pkg: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
                for (key, now) in &memo {
                    let orig = key.split('\0').next().unwrap_or(key);
                    if orig != now {
                        if let Some((name, _)) = parse_node_id(peers::split_node_id(orig).0).filter(|(n, _)| !own.contains_key(n)) {
                            by_pkg.entry(name).or_default().entry(peers::split_node_id(orig).0.to_string()).or_insert_with(|| orig.to_string());
                        }
                    }
                }
                for (name, versions) in by_pkg.into_iter().filter(|(_, v)| v.len() == 1) {
                    if let Some((_, node)) = versions.into_iter().next() {
                        own_ctx_links.push((c.id.clone(), name, node));
                    }
                }
            } else {
                new_nodes.extend(ctx_new_nodes);
            }
        }
        // a variant's dependencies are planned nodes or variants made here. One that is neither keeps its edge but is
        // never added bare: a workspace component's link (a registry package's variant depending on a workspace aspect
        // snapped on a lane, `name@<hash>`, was looked up in the registry and failed the install), another platform's
        // binary (skipped, as for every other node), or a package with no planned copy - planned below with its own
        // dependencies
        let mut to_heal: Vec<String> = new_nodes.keys().cloned().collect();
        for deps in new_nodes.values() {
            to_heal.extend(deps.iter().filter(|d| !nodes.contains(*d) && !new_nodes.contains_key(*d) && !workspace_link(d) && !foreign.contains(peers::split_node_id(d).0)).cloned());
        }
        for (id, deps) in new_nodes {
            edges.insert(id, deps);
        }
        nodes.extend(to_heal.iter().cloned());
        // (every package planned here with each dependency it declares: what its bit.lock entry, the stored graphs or
        // its manifest name, as for the nodes above - a variant whose source node lacked one included)
        heal(&mut nodes, &mut edges, to_heal);
    }

    // the plan's invariant: every package is laid out with each dependency its manifest declares (not optional, not a
    // peer, not one the plan decides). One without it finds whatever is hoisted in its place - an old schema-utils
    // without `validate` under webpack-dev-server. A bug in the plan: an error in debug builds and the test suite
    // (BITX_STRICT_PLAN), a warning otherwise
    {
        let unresolved = |name: &str| report.unresolved.iter().chain(&report.failures).any(|f| f.starts_with(&format!("{name}@")) || f.starts_with(&format!("{name}:")));
        let unlinked = unlinked_dependencies(&nodes, &edges, &aliases, &integrity, &manifests, &|name: &str| {
            ws_packages.contains_key(name) || matches!(name, "@teambit/legacy" | "@teambit/harmony") || plan_decides(name) || unresolved(name)
        });
        if !unlinked.is_empty() {
            let msg = format!(
                "{} {} planned without a dependency {} declare{} (a bitx bug, please report it): {}{}",
                unlinked.len(),
                if unlinked.len() == 1 { "package" } else { "packages" },
                if unlinked.len() == 1 { "it" } else { "they" },
                if unlinked.len() == 1 { "s" } else { "" },
                unlinked.iter().take(5).cloned().collect::<Vec<_>>().join("; "),
                if unlinked.len() > 5 { "; …" } else { "" }
            );
            crate::progress::log(&format!("install: {msg}"));
            if strict_plan() {
                bail!("{msg}");
            }
            report.config_warnings.push(msg);
        }
    }
    drop(manifests);
    let plan_hash = {
        // bump when the layout logic changes (the hidden hoist, the root's Bit-owned links, unplanned root links pruned,
        // components' own versions in their dirs, and their bins, the public hoist): node_modules is laid out again
        let mut h = String::from("layout 17\n");
        h.push_str(&format!("public-hoist {}\n", public_patterns.join(" ")));
        // each node with its dependencies: a node whose links changed (an optional peer no longer provided) lays out again
        for n in &nodes {
            h.push_str(n);
            for d in edges.get(n).into_iter().flatten() {
                h.push(' ');
                h.push_str(d);
            }
            h.push('\n');
        }
        for c in &comps {
            h.push_str(&format!("{}@{}:{}\n", c.id, c.bitmap_version, c.root_dir));
        }
        // a changed component's current component versions decide its own links - and so do the package versions its
        // config or env declares: a version the plan already lays out for another package (its nodes the same) is
        // still a link of its own in the component's dir when the root has another one (it was "up to date" without
        // it). (Not a detected import's: its version is the model's - the component's version, above - or the one
        // installed, which an install changes: hashed, the install after it would never be up to date)
        for st in &status_report.components {
            for d in &st.issues.ordered.components {
                h.push_str(&format!("{} comp {}@{}\n", st.id, d.package_name, d.version));
            }
            for p in st.issues.ordered.packages.iter().filter(|p| p.source != "auto") {
                h.push_str(&format!("{} pkg {}@{} {}\n", st.id, p.name, p.version, p.lifecycle));
            }
        }
        if legacy_roots {
            h.push_str("legacy-roots\n");
        }
        // the layout: switching nodeLinker relays node_modules out
        if hoisted::enabled(ws.config().ok().flatten().as_ref()) {
            h.push_str("node-linker hoisted\n");
        }
        // the install-script policy: allowing a package builds it on the next install
        if let Some(cfg) = ws.config().ok().flatten() {
            let dr = &cfg["teambit.dependencies/dependency-resolver"];
            for k in ["allowScripts", "dangerouslyAllowAllScripts", "neverBuiltDependencies"] {
                if !dr[k].is_null() {
                    h.push_str(&format!("{k} {}\n", dr[k]));
                }
            }
        }
        if let Ok(v) = std::env::var("BIT_ALLOW_SCRIPTS") {
            h.push_str(&format!("BIT_ALLOW_SCRIPTS {v}\n"));
        }
        if pnpm_mode {
            h.push_str("installer pnpm\n");
        }
        if pnpm_lockfile {
            h.push_str("lockfile pnpm\n");
        }
        if let Some(root) = global_virtual_store_root() {
            // where it is too: an install moved to another root relinks every node there
            h.push_str(&format!("global virtual store {}\n", root.display()));
        }
        if std::env::var_os("BITX_PNPM_GVS").is_some() {
            h.push_str("pnpm global virtual store\n");
        }
        // older layouts linked Bit's core aspects from a global Bit install (~/.bvm): relayout, so they're replaced
        // with links into bitx's runtime (or wait for it)
        if has_global_bit_links(&ws.root.join("node_modules")) {
            h.push_str("global-bit-links\n");
        }
        crate::hash::sha1_hex(h.as_bytes())
    };
    let nm = ws.root.join("node_modules");
    let state_path = nm.join(".bitx-install.json");
    report.packages = nodes.len();
    report.peer_variants = nodes.len() - nodes.iter().map(|n| peers::split_node_id(n).0).collect::<HashSet<_>>().len();
    report.roots = root_votes.len();
    report.plan_ms = t0.elapsed().as_millis();
    // record what resolution added (or migrate the old per-machine file) even when node_modules is current: now when
    // nothing is fetched (lockfile only, the same layout below), else once every package is fetched
    let same_layout = !force.replan()
        && !prune_due
        && !env_roots_missing
        && state["plan"] == plan_hash.as_str()
        && links_intact(&ws.root, &nm, &state)
        && components_linked_here(&ws.root, &nm, &comps)
        && (pnpm_mode || hoisted::enabled(ws.config()?.as_ref()) || nodes_laid_out(&nm, &nodes, &integrity, &foreign, &ws_packages));
    if !frozen && lock_changed && !pnpm_mode && (lockfile_only || same_layout) {
        report.lock_written |= write_lock_if_changed(&ws.root, json!({ "roots": cache_roots, "resolved": cache_pkgs, "overrides": cache_overrides, "integrity": cached["integrity"] }))?;
        let _ = fs::remove_file(&old_cache);
        lock_changed = false;
    }
    if lockfile_only {
        return Ok(report);
    }
    // (pnpm mode writes pnpm-lock.yaml with the install: a changed resolution installs)
    let pnpm_lock_stale = pnpm_mode
        && lock_changed
        && lock_sections(&cached) != lock_sections(&json!({ "roots": cache_roots, "resolved": cache_pkgs, "overrides": cache_overrides, "integrity": cached["integrity"] }));
    // ("lockfile": "pnpm": a missing or edited pnpm-lock.yaml is written with the install)
    let pnpm_lock_due = pnpm_lockfile && !frozen && !pnpm_lock::intact(&ws.root);
    // a type package nothing declares - no component (its graph's direct dependencies, its package.json, its env), not
    // the workspace policy - only another package depends on it. The peer plan gives every @types package one workspace
    // version, but legacy's install keeps @types out of the public hoist (Bit's publicHoistPattern is only
    // eslint/prettier plugins, pnpm.package-manager.ts - see public_hoist; only shamefullyHoist's `*` takes them to
    // the root, as it does under legacy): such a package isn't at the root, only in the hidden hoist. At
    // the root it would be an implicit type library of every compile (TypeScript loads each node_modules/@types) - a
    // stub without type definitions fails them all (TS2688), and @types/jasmine's globals replace jest's
    let declared: HashSet<&str> = status_report.components.iter().flat_map(|st| st.issues.ordered.packages.iter().map(|p| p.name.as_str())).collect();
    let policy_names: HashSet<String> = ws
        .config()?
        .map(|c| {
            let p = &c["teambit.dependencies/dependency-resolver"]["policy"];
            ["dependencies", "devDependencies", "peerDependencies"].iter().flat_map(|k| p[*k].as_object().into_iter().flatten().map(|(n, _)| n.clone())).collect::<Vec<_>>()
        })
        .unwrap_or_default()
        .into_iter()
        .chain(root_deps.keys().cloned())
        .collect();
    let undeclared_types = |name: &str| {
        name.starts_with("@types/") && !direct_in_graph.contains(name) && !cache_roots.contains_key(name) && !declared.contains(name) && !policy_names.contains(name)
    };
    // (nodeLinker "hoisted" is flat: every package at the root, as legacy's hoisted install)
    let flat = hoisted::enabled(ws.config()?.as_ref());
    // the packages the plan links at the root (the version most components ask for)
    let planned_roots: BTreeSet<&str> = root_votes
        .iter()
        .filter(|(name, votes)| !ws_packages.contains_key(*name) && !votes.is_empty() && (flat || !undeclared_types(name)))
        .map(|(name, _)| name.as_str())
        .collect();
    // the packages publicly hoisted (legacy's publicHoistPattern, see public_hoist): linked at the root too, never in a
    // name the root links itself, a workspace component's or Bit's runtime's. (pnpm mode: pnpm hoists them itself; the
    // hoisted layout has every package at the root already)
    // ...and the hidden hoist (pnpm's default hoistPattern `*`): every other package, in node_modules/.pnpm/node_modules
    // for what imports it without declaring it, by the same walk
    let (public_roots, hidden_hoist): (BTreeMap<String, String>, BTreeMap<String, String>) = if flat || pnpm_mode {
        Default::default()
    } else {
        let laid_out: BTreeSet<String> = nodes.iter().filter(|n| !foreign.contains(peers::split_node_id(n).0)).cloned().collect();
        // the importers' direct dependencies: the root's choice for each name (its top vote: the version the peer plan
        // gives a type package nothing declares, say) first, then the components' other versions. Not a type package
        // nothing declares nor peers on (the plan gives every @types package a version): no importer has it, so the walk
        // finds its nearest version, as pnpm's does
        let peered = |name: &str| {
            let group = format!("({name}@");
            peer_ranges.values().flatten().any(|(peer, _)| peer == name) || nodes.iter().any(|n| n.contains(&group))
        };
        let importers: Vec<(&String, &BTreeMap<String, usize>)> = root_votes.iter().filter(|(name, _)| !undeclared_types(name) || peered(name)).collect();
        let mut direct: Vec<(String, String)> = importers.iter().filter_map(|(name, votes)| Some(((*name).clone(), top_vote(votes)?.0.clone()))).collect();
        for (name, votes) in importers {
            let top = top_vote(votes).map(|(n, _)| n);
            direct.extend(votes.keys().filter(|n| Some(*n) != top).map(|n| (name.clone(), n.clone())));
        }
        let taken: HashSet<String> = planned_roots
            .iter()
            .map(|n| n.to_string())
            .chain(ws_packages.keys().cloned())
            .chain(crate::deps::core_aspects::CORE_ASPECT_PACKAGES.iter().map(|n| n.to_string()))
            .chain(["@teambit/harmony", "@teambit/legacy", BIT_RUNTIME].map(String::from))
            .collect();
        let public = public_hoist::plan(&laid_out, &edges, &aliases, &direct, &taken, &public_patterns);
        // (what the root links itself is found there by every package: never hoisted too)
        let at_root: HashSet<String> = planned_roots.iter().map(|n| n.to_string()).chain(public.keys().cloned()).collect();
        let hidden = public_hoist::plan_hidden(&laid_out, &edges, &aliases, &direct, &at_root);
        (public, hidden)
    };
    // ...recorded with the install for what installs the components apart (the build's capsules root, which tells them
    // from links an older install left - the public hoist's too: legacy's capsules are installed with it; pnpm mode:
    // pnpm's layout decides the root, none recorded)
    let components_roots: Option<BTreeSet<&str>> =
        (!pnpm_mode).then(|| planned_roots.iter().copied().filter(|n| !undeclared_types(n)).chain(public_roots.keys().map(String::as_str)).collect());
    // the version each root link is planned at: a root added or moved among packages the graph already has (a policy or
    // root package.json entry that's already a transitive dependency) leaves the nodes - and the plan's hash - as they
    // were, but not its links. Recorded with the install; an install recorded before it has its roots checked on disk
    let root_nodes: BTreeMap<String, String> = root_votes
        .iter()
        .filter(|(name, _)| planned_roots.contains(name.as_str()))
        .filter_map(|(name, votes)| Some((name.clone(), top_vote(votes)?.0.clone())))
        .chain(public_roots.iter().map(|(n, v)| (n.clone(), v.clone())))
        .collect();
    let roots_same = match state["rootNodes"].as_object() {
        Some(recorded) => recorded.len() == root_nodes.len() && root_nodes.iter().all(|(name, node)| recorded.get(name).and_then(Value::as_str) == Some(node.as_str())),
        None => planned_roots.iter().all(|name| fs::symlink_metadata(nm.join(name)).is_ok()),
    } && state["hoisted"].as_object().is_none_or(|recorded| recorded.len() == hidden_hoist.len() && hidden_hoist.iter().all(|(name, node)| recorded.get(name).and_then(Value::as_str) == Some(node.as_str())));
    let root_nodes_json = json!(root_nodes);
    let hoisted_json = json!(hidden_hoist);
    let state_with_roots = |mut v: Value| {
        v["rootNodes"] = root_nodes_json.clone();
        v["hoisted"] = hoisted_json.clone();
        v
    };
    let relinked = if same_layout && roots_same && !pnpm_lock_stale && !pnpm_lock_due { relink_planned(&ws.root, &state) } else { None };
    if let Some(relinked) = relinked {
        report.links_restored = relinked;
        // same layout: record the fingerprint so the next run takes the fast path (with what the registry couldn't
        // resolve, for it to ask again)
        // (nothing linked: the links the last install planned are still the plan's)
        let mut recorded = state_with_roots(install_state(&ws.root, &nm, &plan_hash, &nodes, fingerprint_now(&report, false)?, &components_roots));
        for key in ["links", "bins"] {
            if state[key].is_object() {
                recorded[key] = state[key].clone();
            }
        }
        if !report.unresolved.is_empty() {
            recorded["unresolved"] = json!(report.unresolved);
        }
        fs::write(&state_path, serde_json::to_string_pretty(&recorded)?)?;
        report.up_to_date = true;
        report.components_linked = comps.len();
        return Ok(report);
    }

    // 4. fetch every package version missing from the store, in parallel
    let t1 = Instant::now();
    let store = Store::open()?;
    let mut versions: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut unknown: BTreeSet<(String, String)> = BTreeSet::new();
    // (installed copies whose integrity only bit.lock's lookups record: not fetched again, but pnpm-lock.yaml lists them)
    let mut laid_out_integrity: BTreeMap<(String, String), String> = BTreeMap::new();
    // (every version without a recorded integrity whose copy is laid out: kept as it is)
    let mut kept: BTreeSet<(String, String)> = BTreeSet::new();
    // integrities looked up by earlier installs
    let mut cached_integrity: BTreeMap<String, String> =
        cached["integrity"].as_object().into_iter().flatten().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect();
    for n in &nodes {
        let (name, ver) = parse_node_id(n).unwrap();
        match integrity.get(&format!("{name}@{ver}")) {
            Some(i) => {
                versions.insert((name, ver), i.clone());
            }
            // (a copy an earlier install laid out stays as it is: offline, the registry can't say - bit.lock's
            // recorded lookup still vouches for it, so pnpm-lock.yaml keeps it: an install over an earlier one, like
            // the second pass after an env arrived, writes the lockfile the first did)
            None if installed_node(&nm, n, &name, &ver) => {
                kept.insert((name.clone(), ver.clone()));
                if let Some(i) = cached_integrity.get(&format!("{name}@{ver}")) {
                    laid_out_integrity.insert((name, ver), i.clone());
                }
            }
            None => {
                unknown.insert((name, ver));
            }
        }
    }
    report.packages_kept = kept.len();
    // entries recorded without integrity (components that were linked in the tagging workspace):
    // ask the registry for their dist
    let downloader = Downloader::new();
    unknown.retain(|(n, v)| match cached_integrity.get(&format!("{n}@{v}")) {
        Some(i) => {
            versions.insert((n.clone(), v.clone()), i.clone());
            false
        }
        None => true,
    });
    if !unknown.is_empty() {
        if frozen {
            bail!("bit.lock is out of date: {} package(s) have no recorded integrity. run {BIT} install and commit bit.lock", unknown.len());
        }
        crate::progress::phase("looking up package integrity", unknown.len());
    }
    // the tarballs pinned for them (a graph's or bit.lock's `tarball`, recorded without an integrity): stale next to the
    // registry's integrity, dropped once it's looked up (see Registries::drop_stale_pin)
    let pinned_unknown: HashMap<(String, String), String> =
        unknown.iter().filter_map(|(n, v)| match regs.tarball_for(n, v) { (u, true) => Some(((n.clone(), v.clone()), u)), _ => None }).collect();
    let meta_pool = rayon::ThreadPoolBuilder::new().num_threads(regs.network().metadata_concurrency()).build()?;
    let resolved: Vec<((String, String), Result<String>)> = meta_pool.install(|| {
        unknown
            .par_iter()
            .map(|(n, v)| {
                let r = downloader.dist_integrity(&regs, n, v);
                crate::progress::tick();
                ((n.clone(), v.clone()), r)
            })
            .collect()
    });
    let mut meta_failures = Vec::new();
    // the failures (each failure's own message: a version's earlier failure is no answer for its later one) that are the
    // registry saying the package isn't there: left out, not an error
    let not_there: std::sync::Mutex<HashSet<String>> = Default::default();
    for (key, r) in resolved {
        match r {
            Ok(i) => {
                if let Some(pin) = pinned_unknown.get(&key) {
                    regs.drop_stale_pin(&key.0, &key.1, pin);
                }
                cached_integrity.insert(format!("{}@{}", key.0, key.1), i.clone());
                versions.insert(key, i);
            }
            Err(e) => {
                let failure = format!("{}@{}: {e:#}", key.0, key.1);
                if registry::not_found(&e) {
                    not_there.lock().unwrap().insert(failure.clone());
                }
                meta_failures.push(failure)
            }
        }
    }
    // bit.lock is written once every package is fetched (below): an install that can't fetch changes nothing
    let lock_due = !frozen && !pnpm_mode && (lock_changed || cached_integrity.len() != cached["integrity"].as_object().map_or(0, |o| o.len()));
    // the workspace's own lockfiles vouch for a version's integrity over the graphs bit.cloud recorded:
    // pnpm-lock.yaml, then bit.lock (lookups and integrities accepted earlier)
    let mut trusted = pnpm_lock::integrities(&ws.root);
    trusted.extend(cached_integrity.iter().map(|(k, v)| (k.clone(), v.clone())));
    // versions only a component's dependency graph vouches for (recorded wherever the component was snapped - a
    // company mirror's repack of an old package, say): legacy hands pnpm such graphs, pnpm resolves them again from
    // the registry (graphs saved without the resolution settings / pnpmfile checksum always are) and installs what
    // the registry publishes. So does bitx, out loud: the registry's integrity is accepted, reported and recorded in
    // bit.lock. The workspace's own lockfiles stay strict (--accept-registry-integrity)
    let lock_vouches = |id: &str, i: &str| {
        let prefix = format!("{id}(");
        cache_pkgs.iter().any(|(k, p)| (k == id || k.starts_with(&prefix)) && p["integrity"].as_str() == Some(i))
    };
    let graph_only: HashSet<(String, String)> = versions
        .iter()
        .filter(|((n, v), i)| {
            let id = format!("{n}@{v}");
            !trusted.contains_key(&id) && graph_integrity.get(&id) == Some(*i) && !lock_vouches(&id, i)
        })
        .map(|(k, _)| k.clone())
        .collect();
    regs.mark_seeded(graph_only.iter().map(|(n, v)| format!("{n}@{v}")));
    for ((n, v), i) in versions.iter_mut() {
        if let Some(t) = trusted.get(&format!("{n}@{v}")) {
            *i = t.clone();
        }
    }
    let pnpm = nm.join(".pnpm");
    let mut root_links = 0;
    let mut root_choice: BTreeMap<&str, &str> = BTreeMap::new();
    // the links into the virtual store this install makes at the root and for the components' own versions: recorded
    // with the install, for the fast path to confirm they're still there (see relink_planned)
    let planned_links: PlannedLinks = Default::default();
    // the hoisted layout: where each `name@version` went (install scripts build every copy)
    let mut hoisted_placements: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let t2;
    if pnpm_mode {
        // pnpm mode: pnpm's engine fetches and links the plan, from the pnpm-lock.yaml written for it
        for (name, votes) in &root_votes {
            if !planned_roots.contains(name.as_str()) {
                continue;
            }
            let Some((n, _)) = top_vote(votes) else { continue };
            if nodes.contains(n) {
                root_choice.insert(name.as_str(), n.as_str());
            }
        }
        // versions the registry doesn't serve: nothing is installed (pnpm stops before node_modules when it can't fetch)
        if !meta_failures.is_empty() {
            report.failures.extend(std::mem::take(&mut meta_failures));
            report.fetch_failed = true;
            return Ok(report);
        }
        manifest_aliases(&nodes, &edges, &cache_pkgs, &versions, &store, &mut aliases);
        let packages = json!({ "roots": cache_roots, "resolved": cache_pkgs, "overrides": cache_overrides, "integrity": cached_integrity });
        let ws_names: HashSet<String> = ws_packages.keys().cloned().collect();
        let plan = pnpm_lock::Plan { packages: &packages, nodes: &nodes, edges: &edges, aliases: &aliases, integrity: &versions, bins: &bins, root_choice: &root_choice, ws_packages: &ws_names };
        crate::progress::phase(format!("installing {} packages with pnpm", nodes.len()), 0);
        // node_modules is about to change: the record of the last complete install goes until this one
        // completes, so an interrupted install is never taken for an up-to-date one
        let _ = fs::remove_file(&state_path);
        report.lock_written |= pnpm_layout(ws, &nm, &regs, &plan, frozen)?;
        report.pins_dropped = regs.pins_dropped();
        root_links = root_choice.len();
        report.fetch_ms = t1.elapsed().as_millis();
        t2 = Instant::now();
    } else {
        let to_fetch: Vec<((String, String), String)> = versions.par_iter().filter(|(_, i)| !store.has_and_mark(i)).map(|(k, i)| (k.clone(), i.clone())).collect();
        crate::progress::phase("downloading packages", to_fetch.len());
        report.packages_cached = versions.len() - to_fetch.len();
        let bytes = AtomicUsize::new(0);
        let failures = std::sync::Mutex::new(Vec::new());
        let replaced = std::sync::Mutex::new(Vec::new());
        // (pnpm's network-concurrency: 16 unless configured)
        let pool = rayon::ThreadPoolBuilder::new().num_threads(regs.network().tarball_concurrency()).build()?;
        let download = |batch: &[&((String, String), String)], tick: bool| -> Vec<(String, String)> {
            let failed = std::sync::Mutex::new(Vec::new());
            batch.par_iter().for_each(|(key, integ)| {
                let (name, ver) = key;
                let accept = accept_registry_integrity || graph_only.contains(key);
                match downloader.fetch_into_store(&regs, &store, name, ver, integ, accept) {
                    Ok((n, new_integrity)) => {
                        bytes.fetch_add(n, Ordering::Relaxed);
                        if let Some(i) = new_integrity {
                            replaced.lock().unwrap().push(((name.clone(), ver.clone()), i));
                        }
                    }
                    Err(e) => {
                        let failure = format!("{name}@{ver}: {e:#}");
                        if registry::not_found(&e) {
                            not_there.lock().unwrap().insert(failure.clone());
                        }
                        failed.lock().unwrap().push((format!("{name}@{ver}"), failure))
                    }
                }
                if tick {
                    crate::progress::tick();
                }
            });
            failed.into_inner().unwrap()
        };
        let all: Vec<&((String, String), String)> = to_fetch.iter().collect();
        let mut failed = pool.install(|| download(&all, true));
        // downloads that failed below HTTP (connections cut, refused, timed out): once more, a few at a time - a
        // proxy or firewall that drops connections under load lets fewer through
        let cut: HashSet<String> = failed.iter().filter(|(_, e)| registry::connection_level(e)).map(|(id, _)| id.clone()).collect();
        // (a host cut off stays cut off: it answered nothing for a while - see Registries::host_cut_off - and a slower
        // pass would only wait out its timeouts once more; the others' failed downloads are tried again)
        if !cut.is_empty() {
            crate::progress::log(&format!("install: {} downloads failed below HTTP: trying them again, 4 at a time", cut.len()));
            let again: Vec<&((String, String), String)> = to_fetch.iter().filter(|((n, v), _)| cut.contains(&format!("{n}@{v}"))).collect();
            let slow = rayon::ThreadPoolBuilder::new().num_threads(4.min(regs.network().tarball_concurrency())).build()?;
            let still = slow.install(|| download(&again, false));
            failed.retain(|(id, _)| !cut.contains(id));
            failed.extend(still);
        }
        for (_, e) in failed {
            failures.lock().unwrap().push(e);
        }
        // (after the resolve's failures: a package the registry doesn't have must not read as installed)
        let download_failed = failures.into_inner().unwrap();
        let download_failures = download_failed.len();
        let mut fetch_failed = download_failures > 0 || !meta_failures.is_empty();
        let step_downloaded = to_fetch.len().saturating_sub(download_failures);
        let step_bytes = bytes.into_inner();
        report.fetch_ms = t1.elapsed().as_millis();
        crate::progress::log(&format!(
            "install: downloaded and extracted {} of {} packages ({} bytes, {} failed, {} from the store) in {} ms",
            step_downloaded,
            to_fetch.len(),
            step_bytes,
            download_failures,
            report.packages_cached,
            report.fetch_ms
        ));
        // the summary's counts, of the versions installed: downloaded by this install - here, or by its planning (which
        // fetches packages to read them) and its earlier passes - else already in the store
        let downloaded = regs.downloaded();
        let here: Vec<usize> = versions.keys().filter_map(|(n, v)| downloaded.get(&format!("{n}@{v}")).copied()).collect();
        report.packages_downloaded = here.len();
        report.bytes_downloaded = here.iter().sum();
        report.packages_cached = versions.len().saturating_sub(here.len() + download_failures);
        // versions the registry doesn't have (404: a private package of another registry, an unpublished version) -
        // a version a component's dependency graph pins as much as one resolved from a range: reported as packages
        // the registry couldn't resolve, the rest installed without them. Anything else (network, integrity) still
        // stops the install with nothing changed
        // (a workspace's install only: bitx's own installs in ~/.bitx - Bit's runtime, the default preview - must be
        // complete, and fail as they were)
        let not_there = not_there.into_inner().unwrap();
        // every failure a stored graph's entry to resolve again (see `install_passes`): nothing changes in this pass,
        // the next one resolves them from the registry. (Not in that pass itself: what it resolved is the registry's)
        let to_reresolve = regs.reresolve();
        // (who asks for each package that couldn't be fetched: before a prune drops its edges)
        for f in meta_failures.iter().chain(download_failed.iter()) {
            let id = failure_id(f);
            let by = requesters(id, &edges, &graphs, &status_report.components);
            if !by.is_empty() {
                crate::progress::log(&format!("install: {id} couldn't be fetched, requested by {}", by.join(", ")));
                report.requested_by.insert(id.to_string(), by);
            }
        }
        if fetch_failed && reresolve.is_empty() && meta_failures.is_empty() && download_failed.iter().all(|f| to_reresolve.contains_key(failure_id(f))) {
            let failed: HashSet<&str> = download_failed.iter().map(|f| failure_id(f)).collect();
            report.reresolve = to_reresolve.into_iter().filter(|(k, _)| failed.contains(k.as_str())).collect();
            report.failures.extend(download_failed);
            report.fetch_failed = true;
            return Ok(report);
        }
        if fetch_failed && !is_bitx_own_install(&ws.root) && meta_failures.iter().chain(download_failed.iter()).all(|f| not_there.contains(f)) {
            let gone: HashSet<(String, String)> = meta_failures.iter().chain(download_failed.iter()).filter_map(|f| parse_node_id(failure_id(f))).collect();
            prune_unfetchable(&gone, &mut nodes, &mut edges, &mut versions);
            report.unresolved.extend(meta_failures.drain(..).chain(download_failed));
            fetch_failed = false;
        } else {
            report.failures.extend(meta_failures);
            report.failures.extend(download_failed);
        }
        // a package that couldn't be fetched (or whose version the registry doesn't describe): nothing changes - no
        // prune, no relink, no bit.lock - as pnpm stops before node_modules when it can't fetch. A layout without
        // them would drop what the last install linked (the root's react, eslint…) for links to nothing
        if fetch_failed {
            report.fetch_failed = true;
            return Ok(report);
        }
        // recorded integrities no registry serves: the registry's, from now on (bit.lock too)
        let replaced = replaced.into_inner().unwrap();
        for (key, i) in &replaced {
            cached_integrity.insert(format!("{}@{}", key.0, key.1), i.clone());
            versions.insert(key.clone(), i.clone());
            report.integrity_replaced.push(format!("{}@{}", key.0, key.1));
        }
        report.integrity_replaced.sort();
        report.pins_dropped = regs.pins_dropped();
        // a recorded tarball that didn't serve its package (the registry moved it): bit.lock says where it came from
        // instead, or nothing when that's the standard path - not a failed request and a packument on every fresh
        // install from it
        let mut tarballs_moved = false;
        for (id, p) in cache_pkgs.iter_mut() {
            let Some((name, ver)) = parse_node_id(peers::split_node_id(id).0) else { continue };
            if p["tarball"].is_null() || !regs.tarball_moved(&name, &ver) {
                continue;
            }
            match regs.tarball_to_record(&name, &ver) {
                Some(t) => p["tarball"] = t.into(),
                None => {
                    if let Some(o) = p.as_object_mut() {
                        o.remove("tarball");
                    }
                }
            }
            tarballs_moved = true;
        }
        if lock_due || ((!replaced.is_empty() || tarballs_moved) && !frozen) {
            report.lock_written |= write_lock_if_changed(&ws.root, json!({ "roots": cache_roots, "resolved": cache_pkgs, "overrides": cache_overrides, "integrity": cached_integrity }))?;
            let _ = fs::remove_file(&old_cache);
        }
        // node_modules is about to change: the record of the last complete install goes until this one
        // completes, so an interrupted install is never taken for an up-to-date one
        let _ = fs::remove_file(&state_path);

        // npm aliases only a package's manifest names (a stored graph's dependency, recorded by its package id)
        manifest_aliases(&nodes, &edges, &cache_pkgs, &versions, &store, &mut aliases);
        // 5. layout
        crate::progress::phase(format!("linking {} packages", nodes.len()), 0);
        t2 = Instant::now();
        if hoisted::enabled(ws.config()?.as_ref()) {
            // nodeLinker "hoisted": a flat node_modules of real directories, no .pnpm virtual store
            let _ = fs::remove_dir_all(&pnpm);
            let mut roots: BTreeMap<String, String> = BTreeMap::new();
            for (name, votes) in &root_votes {
                if ws_packages.contains_key(name) {
                    continue;
                }
                let Some((n, _)) = top_vote(votes).filter(|(n, _)| nodes.contains(*n)) else { continue };
                roots.insert(name.clone(), n.clone());
                root_choice.insert(name.as_str(), n.as_str());
                root_links += 1;
            }
            let skip: HashSet<String> = ws_packages.keys().cloned().collect();
            hoisted_placements = hoisted::link(&nm, &nodes, &edges, &roots, &versions, &store, &aliases, &foreign, &skip)?;
        } else {
        fs::create_dir_all(&pnpm)?;
            // packages the plan no longer has (old peer variants, removed dependencies) leave .pnpm
            {
                let keep: HashSet<String> = nodes.iter().map(|n| node_dir(n)).collect();
                let stale: Vec<PathBuf> = fs::read_dir(&pnpm)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| {
                        let n = e.file_name().to_string_lossy().to_string();
                        n != "node_modules" && !n.starts_with('.') && !keep.contains(&n)
                    })
                    .map(|e| e.path())
                    .collect();
                // a running app (bitx run) has these paths loaded (webpack resolves into .pnpm): they stay until an install
                // runs while nothing is
                if !stale.is_empty() && apps_running(&nm) {
                    report.prune_deferred = stale.len();
                    let _ = fs::write(nm.join(PRUNE_PENDING), "");
                } else {
                    report.pruned = stale.len();
                    stale.par_iter().for_each(|p| {
                        let _ = fs::remove_dir_all(p);
                    });
                    let _ = fs::remove_file(nm.join(PRUNE_PENDING));
                }
            }
            // a global virtual store (BITX_GVS=1 or BITX_VIRTUAL_STORE): nodes built once per store, linked from .pnpm
            let global: HashSet<String> = if let Some(root) = global_virtual_store_root() {
                // packages whose install scripts will run write into their own directory: they stay in the workspace
                let dr = ws.config()?.map(|c| c["teambit.dependencies/dependency-resolver"].clone()).unwrap_or(Value::Null);
                let policy = scripts::Policy::load(&dr)?;
                let built: HashSet<&str> = if policy.can_run_any() {
                    nodes
                        .iter()
                        .filter(|n| {
                            let (name, ver) = parse_node_id(n).unwrap_or_default();
                            policy.verdict(&name, &ver) == scripts::Verdict::Run
                                && versions.get(&(name, ver)).and_then(|i| store.path_for(i).ok()).is_some_and(|p| !scripts::lifecycle_scripts(&p).is_empty())
                        })
                        .map(String::as_str)
                        .collect()
                } else {
                    HashSet::new()
                };
                global_virtual_store(&root, &nm, &nodes, &edges, &aliases, &versions, &store, &ws_packages, &foreign, &built)?
            } else {
                HashSet::new()
            };
            // package files: node_modules/.pnpm/<node>/node_modules/<name>, hard-linked from the store
            nodes.par_iter().try_for_each(|n| -> Result<()> {
                if global.contains(n) {
                    return Ok(());
                }
                let (name, ver) = parse_node_id(n).unwrap();
                let Some(integ) = versions.get(&(name.clone(), ver)) else { return Ok(()) };
                let Ok(src) = store.path_for(integ) else { return Ok(()) };
                if !src.join(".complete").exists() {
                    return Ok(());
                }
                let dest = pnpm.join(node_dir(n)).join("node_modules").join(&name);
                if force == Force::Repair && fs::symlink_metadata(&dest).is_ok() {
                    // --force: every package's files again from the store, so a copy something wrote into is repaired
                    // (the old copy is moved aside, never written into: its files may be the store's)
                    let old = dest.with_extension(format!("old{}", uuid::Uuid::new_v4().simple()));
                    fs::rename(&dest, &old)?;
                    link_tree(&src, &dest)?;
                    let _ = fs::remove_dir_all(&old);
                } else if !dest.join("package.json").exists() {
                    link_tree(&src, &dest)?;
                }
                Ok(())
            })?;
            // dependency links inside each node
            nodes.par_iter().try_for_each(|n| -> Result<()> {
                if global.contains(n) {
                    return Ok(());
                }
                let base = pnpm.join(node_dir(n)).join("node_modules");
                let pkg_id = n.split('(').next().unwrap_or(n).to_string();
                // links an earlier plan made that this one hasn't (an optional peer nothing provides now): Node would
                // still find them
                let wanted: HashSet<String> = edges.get(n).into_iter().flatten().filter_map(|d| pnpm_lock::link_name(&aliases, n, d)).collect();
                remove_unplanned_links(&base, &wanted);
                for dep in edges.get(n).into_iter().flatten() {
                    let Some((dep_name, dep_ver)) = parse_node_id(dep) else { continue };
                    if foreign.contains(&format!("{dep_name}@{dep_ver}")) {
                        continue;
                    }
                    // an alias links the dependency under the name its dependent asked for
                    let link_name = aliases
                        .get(&(pkg_id.clone(), dep.clone()))
                        .or_else(|| aliases.get(&(n.clone(), dep.clone())))
                        .or_else(|| aliases.get(&(pkg_id.clone(), dep.split('(').next().unwrap_or(dep).to_string())))
                        .cloned()
                        .unwrap_or_else(|| dep_name.clone());
                    let link = base.join(&link_name);
                    // a workspace component's package: its published version when installed for this dependent
                    let target = match ws_packages.get(&dep_name) {
                        Some(_) if !nodes.contains(dep) => nm.join(&dep_name),
                        _ => pnpm.join(node_dir(dep)).join("node_modules").join(&dep_name),
                    };
                    symlink_relative(&target, &link)?;
                }
                Ok(())
            })?;
            // hoisted fallbacks for undeclared ("phantom") dependencies: node_modules/.pnpm/node_modules/<name>.
            // Not a name the root links (pnpm's hoistGraph skips the root importer's own dependencies): a package's
            // phantom lookup walks past .pnpm/node_modules to the root's copy, so every package sees the version the
            // components get - not a second one (two @types/react in one program: "ReactNode is not assignable")
            // Which version, and under which name: public_hoist::plan_hidden
            for n in &nodes {
                if let Some((name, _)) = parse_node_id(n) {
                    // (a publicly hoisted package is at the root, as pnpm hoists a name one way only)
                    if planned_roots.contains(name.as_str()) || public_roots.contains_key(&name) {
                        // (a previous install's hoisted link would still shadow the root's)
                        let stale = pnpm.join("node_modules").join(&name);
                        if fs::symlink_metadata(&stale).is_ok_and(|m| m.file_type().is_symlink()) {
                            crate::platform::remove_link(&stale);
                        }
                    }
                }
            }
            hidden_hoist.par_iter().try_for_each(|(name, n)| -> Result<()> {
                // (an npm alias is hoisted under the alias: its files are under the package's own name)
                let real = parse_node_id(n).map(|(real, _)| real).unwrap_or_else(|| name.clone());
                symlink_relative(&pnpm.join(node_dir(n)).join("node_modules").join(real), &pnpm.join("node_modules").join(name))
            })?;
            // hoist links the plan no longer makes go (a pruned node's dangles; Node would still try it) - not while a
            // running app keeps the pruned nodes
            if report.prune_deferred == 0 {
                remove_unplanned_links(&pnpm.join("node_modules"), &hidden_hoist.keys().cloned().collect());
            }
            // root links: the version most components ask for
            for (name, votes) in &root_votes {
                if !planned_roots.contains(name.as_str()) {
                    continue;
                }
                // (a version the registry didn't have left the plan: no link to it)
                let Some((n, _)) = top_vote(votes).filter(|(n, _)| nodes.contains(*n)) else { continue };
                // the package's own directory in its node: under its real name - an npm alias (`pl-b-alias`:
                // npm:pl-dep-b) is linked at the root under the alias, to the node's `pl-dep-b`
                let real = parse_node_id(n).map(|(real, _)| real).unwrap_or_else(|| name.clone());
                let target = pnpm.join(node_dir(n)).join("node_modules").join(&real);
                symlink_relative(&target, &nm.join(name))?;
                planned_links.lock().unwrap().insert(nm.join(name), target);
                root_choice.insert(name.as_str(), n.as_str());
                root_links += 1;
                link_bins(&nm, name)?;
            }
            // the public hoist: where nothing else is (pnpm never replaces what isn't a link into its virtual store),
            // its commands where no root package has them
            for (name, n) in &public_roots {
                let at = nm.join(name);
                if fs::symlink_metadata(&at).is_ok() && !links_into(&at, &pnpm) {
                    continue;
                }
                let real = parse_node_id(n).map(|(real, _)| real).unwrap_or_else(|| name.clone());
                let target = pnpm.join(node_dir(n)).join("node_modules").join(&real);
                symlink_relative(&target, &at)?;
                planned_links.lock().unwrap().insert(at, target);
                root_links += 1;
                link_free_bins(&nm, name)?;
            }
            let mut at_root = planned_roots.clone();
            at_root.extend(public_roots.keys().map(String::as_str));
            remove_unplanned_root_links(&nm, &at_root);
        }
    }
    report.roots = root_links;
    // Bit's runtime outside the workspace (~/.bitx, as legacy keeps it in its own install): its core aspects linked at
    // the root, where envs, aspects and the packages they use require them without declaring them - not ~3,500
    // packages in the workspace's install, lock and audit (BITX_RUNTIME=full installs it in the workspace)
    let forced_harmony = ws.config()?.is_some_and(|c| harmony_in_policy(&c));
    // a component's own version in its context (own_ctx): the variant built against its own peers, in the node's place
    let link_own_version = |ws_root: &Path, nm: &Path, forced_harmony: bool, c: &WsComponent, name: &str, node: &str, layout: &OwnLayout| -> Result<bool> {
        let variant = own_ctx.get(&(c.root_dir.to_string(), node_dir(node)));
        link_own_version(ws_root, nm, forced_harmony, c, name, variant.map(String::as_str).unwrap_or(node), layout)
    };
    // (never for bitx's own installs in ~/.bitx/runtime: every link of Bit's runtime itself resolves into the runtime,
    // and would be taken for a stale one and removed)
    if !is_bitx_tool_install(&ws.root) {
        let (linked, pending) = link_runtime_core(&nm, &ws_packages, &root_choice, needs_runtime && !full_runtime(), forced_harmony)?;
        report.core_aspects += linked;
        report.core_aspects_pending = pending;
        // (the root links Bit's runtime owns are its links now, not the plan's)
        planned_links.lock().unwrap().retain(|at, _| at.strip_prefix(&nm).ok().and_then(|n| n.to_str()).is_none_or(|n| !bit_owns_root(&n.replace('\\', "/"), forced_harmony)));
    }
    report.stale_global_links = remove_global_bit_links(&nm)?;
    // links left by another install (legacy's, an older plan) whose target is gone: Node can't follow them,
    // and the next install would take them for a broken layout
    remove_dangling_links(&nm)?;
    // workspace components: node_modules/<pkg>/ with links to the source files + generated package.json
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = comps.iter().map(|c| c.root_dir.clone()).collect();
    // legacy's per-component node_modules (in the component's dir): its links outlive the packages a later
    // install removed, and a broken one there shadows nothing but still reads as the component's own copy
    // (each dir once, side by side: two stats per link, tens of thousands of them under rootComponents)
    root_dirs.iter().collect::<BTreeSet<_>>().into_par_iter().try_for_each(|dir| remove_dangling_links(&ws.root.join(dir).join("node_modules")).map(|_| ()))?;
    // components not snapped yet, or snapped without their package.json changes recorded (an older bitx): the env's
    // changes come from the env itself
    let env_pkg: HashMap<ComponentId, Value> = comps
        .iter()
        .filter(|c| c.version.as_ref().is_none_or(|v| !crate::env_aspects::records_package_json(&v.value)))
        .filter_map(|c| {
            let env = status_report.components.iter().find(|st| st.id == c.id)?.issues.env.clone()?;
            Some((c.id.clone(), env_package_json_for_link(ws, c, &env)?))
        })
        .collect();
    comps.par_iter().try_for_each(|c| -> Result<()> { link_component(ws, &nm, &ignore, &root_dirs, c, env_pkg.get(&c.id)) })?;
    remove_renamed_component_dirs(&nm, &comps);
    link_component_bins(ws, &nm, &comps)?;
    // a component whose own graph wants another version than the root's gets it in its own node_modules
    // (node resolves node_modules/<pkg>/node_modules first), like legacy's per-component placement - a real copy there
    // in the hoisted layout (no virtual store to link into)
    let own_placed: std::sync::Mutex<BTreeMap<PathBuf, String>> = Default::default();
    let own_recorded = if flat { read_own_copies(&nm) } else { BTreeMap::new() };
    let own_kept: std::sync::Mutex<Vec<String>> = Default::default();
    let own_layout = if flat { OwnLayout::Hoisted(&store, &versions, &own_placed, &own_recorded, &own_kept) } else { OwnLayout::Isolated(&pnpm, &planned_links) };
    // the components' folders a recorded copy can be in (not the workspace root's: its node_modules is the root's)
    let own_dirs: BTreeSet<String> = comps.iter().map(|c| c.root_dir.to_string()).filter(|d| !d.is_empty() && d != ".").collect();
    // the workspace left the hoisted layout: the copies it placed go before the isolated links are made (a copy left
    // there is "not a link", and the component's own version wouldn't be linked in its place)
    if !flat && nm.join(OWN_COPIES).exists() {
        for (rel, ver) in read_own_copies(&nm) {
            remove_own_copy(&ws.root, &own_dirs, &rel, &ver);
        }
        let _ = fs::remove_file(nm.join(OWN_COPIES));
    }
    let graph_of: HashMap<&ComponentId, &Value> = graphs.iter().map(|(id, g)| (id, g)).collect();
    // what the workspace policy lists is the policy's version in every component (the root's copy), unless a
    // component's own config pins it (legacy: the workspace policy, then component config, decide the version) or it
    // gets it from its env's root (from_env_root)
    let config_pinned: HashSet<(ComponentId, String)> = status_report
        .components
        .iter()
        .flat_map(|st| {
            let config = st.issues.ordered.packages.iter().filter(|p| p.source == "config").map(move |p| (st.id.clone(), p.name.clone()));
            config.chain(env_rooted.entries(st).into_iter().map(move |(n, _)| (st.id.clone(), n)))
        })
        .collect();
    let policy_decides = |c: &ComponentId, name: &str| root_deps.contains_key(name) && !config_pinned.contains(&(c.clone(), name.to_string()));
    // what a component gets from its env's root, at the env's range (EnvRoots)
    let env_root_range: HashMap<(ComponentId, String), range::Range> = status_report
        .components
        .iter()
        .flat_map(|st| env_rooted.entries(st).into_iter().filter_map(move |(n, v)| Some(((st.id.clone(), n), range::Range::parse(&v)?))))
        .collect();
    // links an earlier install made there whose package this one pruned: Node can't follow them
    comps.iter().map(|c| &c.package_name).collect::<BTreeSet<_>>().into_par_iter().try_for_each(|p| remove_dangling_links(&nm.join(p).join("node_modules")).map(|_| ()))?;
    // a version a component gets on its own: the node resolved in its context (see own_starts)
    let own_node = |base: &str| own_starts.get(base).map(|id| follow(id.clone())).filter(|id| nodes.contains(id));
    let mut nested = 0usize;
    // whether a component dir's own-version link changed: its status (which reads them) is taken again for the state
    let mut dirs_relinked = false;
    // legacy's root components (`rootComponents`): every component is a pnpm importer with its whole manifest, and pnpm
    // links into the component's node_modules each dependency whose version isn't the root importer's (dedupeDirectDeps).
    // A component declaring `vue: ^3.0.0` where legacy's root has 3.2.47 gets its own vue - Nuxt resolves its runtime from
    // `<rootDir>/node_modules` only (modulesDir): without it the SSR bundle inlines vue and fails to find
    // `@vue/server-renderer` (HTTP 500). Linked first: the rules below (graphs, pins, apps) decide over these.
    if !flat && !pnpm_mode && ws.config()?.is_some_and(|c| c["teambit.dependencies/dependency-resolver"]["rootComponents"] == true) {
        let integrity_by_id: BTreeMap<String, String> = versions.iter().map(|((n, v), i)| (format!("{n}@{v}"), i.clone())).collect();
        let (projects, _) = legacy_manifests::manifests(&legacy_inputs(ws, &nm, &comps, &status_report, &ws_packages, &integrity_by_id)?);
        let spec_in = |m: &legacy_manifests::Manifest, name: &str| -> Option<String> {
            [&m.dependencies, &m.dev_dependencies, &m.optional_dependencies].iter().find_map(|s| s.get(name).and_then(Value::as_str).map(String::from))
        };
        let root_manifest = projects.iter().find(|p| p.dir == ".").map(|p| p.manifest.clone()).unwrap_or_default();
        // name → (version, node) of every installed version
        let mut installed: HashMap<String, Vec<(crate::semver::Semver, String)>> = HashMap::new();
        for n in nodes.iter().filter(|n| !foreign.contains(peers::split_node_id(n).0)) {
            if let Some((name, v)) = parse_node_id(peers::split_node_id(n).0) {
                if let Some(sv) = crate::semver::Semver::parse(&v) {
                    installed.entry(name).or_default().push((sv, n.clone()));
                }
            }
        }
        let highest = |name: &str, spec: &str| -> Option<(crate::semver::Semver, String)> {
            let r = range::Range::parse(spec)?;
            installed.get(name)?.iter().filter(|(v, _)| r.satisfies(v)).max_by(|a, b| a.0.cmp(&b.0).then(b.1.len().cmp(&a.1.len()))).cloned()
        };
        let version_of = |id: &str| parse_node_id(peers::split_node_id(id).0).and_then(|(_, v)| crate::semver::Semver::parse(&v));
        // the version of `peer` a node links (None: none)
        let peer_version = |node: &str, peer: &str| edges.get(node).into_iter().flatten().find(|d| parse_node_id(d).is_some_and(|(n, _)| n == peer)).and_then(|d| version_of(d));
        for c in &comps {
            let Some(p) = projects.iter().find(|p| p.dir == c.root_dir) else { continue };
            let names: BTreeSet<&String> = p.manifest.dependencies.keys().chain(p.manifest.dev_dependencies.keys()).chain(p.manifest.optional_dependencies.keys()).collect();
            // the component's own versions: name → its node
            let mut own: BTreeMap<String, String> = BTreeMap::new();
            for name in &names {
                if ws_packages.contains_key(name.as_str()) || bit_owns_root(name, forced_harmony) || (aspect_rule.is_aspect(name) && aspect_rule.app_pins(&c.id, name).is_none()) {
                    continue;
                }
                let Some(spec) = spec_in(&p.manifest, name) else { continue };
                let Some((own_v, _)) = highest(name, &spec) else { continue };
                let root_v = spec_in(&root_manifest, name).and_then(|r| highest(name, &r)).map(|(v, _)| v);
                if root_v.as_ref() == Some(&own_v) {
                    continue;
                }
                // its node: the root's when it's that version, else the most complete copy
                let node = root_choice
                    .get(name.as_str())
                    .filter(|r| version_of(r).as_ref() == Some(&own_v))
                    .map(|r| r.to_string())
                    .or_else(|| {
                        installed.get(name.as_str())?.iter().filter(|(v, _)| *v == own_v).map(|(_, n)| n).max_by(|a, b| edges.get(*a).map_or(0, |e| e.len()).cmp(&edges.get(*b).map_or(0, |e| e.len())).then(b.len().cmp(&a.len()))).cloned()
                    });
                if let Some(node) = node {
                    own.insert(name.to_string(), node);
                }
            }
            // pnpm resolves the component's other dependencies' peers against its own versions (per-project peers): a
            // dependency peering on one of them (`@testing-library/react` on react-dom) gets the variant built against it,
            // linked next to it. With no such variant in the install, the component's own version isn't linked either -
            // react-dom 19 next to the root's testing-library built against react-dom 18 is two Reacts in one test
            // ("Objects are not valid as a React child")
            let mut variants: BTreeMap<String, String> = BTreeMap::new();
            loop {
                let mut dropped: Vec<String> = Vec::new();
                for (peer, peer_node) in &own {
                    let Some(want) = version_of(peer_node) else { continue };
                    // (the component's dependencies, and whatever else it finds at the root - its env's test libraries)
                    let candidates: BTreeSet<&str> = names.iter().map(|n| n.as_str()).chain(root_choice.keys().copied()).collect();
                    for dep in candidates.into_iter().filter(|d| *d != peer.as_str()) {
                        // what the component sees for it: its own copy, a variant chosen here, else the root's
                        let Some(seen) = own.get(dep).or_else(|| variants.get(dep)).cloned().or_else(|| root_choice.get(dep).map(|r| r.to_string())) else { continue };
                        let base = peers::split_node_id(&seen).0.to_string();
                        if !recorded_peers.get(&base).is_some_and(|ps| ps.contains(peer.as_str())) {
                            continue;
                        }
                        if peer_version(&seen, peer).is_none_or(|v| v == want) {
                            continue;
                        }
                        let alt = nodes.iter().filter(|n| peers::split_node_id(n).0 == base && peer_version(n, peer).as_ref() == Some(&want)).min_by(|a, b| a.len().cmp(&b.len()).then(a.cmp(b))).cloned();
                        match alt {
                            Some(a) if !own.contains_key(dep) => {
                                variants.insert(dep.to_string(), a);
                            }
                            _ => {
                                dropped.push(peer.clone());
                                break;
                            }
                        }
                    }
                }
                if dropped.is_empty() {
                    break;
                }
                for d in dropped {
                    own.remove(&d);
                }
                // (variants chosen for a dropped version go with it: decided again)
                variants.clear();
            }
            for (name, node) in own.iter().chain(variants.iter()) {
                dirs_relinked |= link_own_version(&ws.root, &nm, forced_harmony, c, name, node, &own_layout)?;
                nested += 1;
            }
            // what an earlier install linked here by this rule and no longer does (the rules below link their own again)
            for name in names.iter().filter(|n| !own.contains_key(n.as_str()) && !variants.contains_key(n.as_str())) {
                if !ws_packages.contains_key(name.as_str()) {
                    dirs_relinked |= unlink_own_version(&ws.root, &nm, c, name, &own_layout);
                }
            }
        }
    }
    for c in &comps {
        let Some(g) = graph_of.get(&c.id) else { continue };
        let direct: Vec<&str> = g["edges"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["id"] == ".")
            .flat_map(|e| e["neighbours"].as_array().into_iter().flatten().filter_map(|n| n["id"].as_str()))
            .collect();
        for raw in direct {
            let canon_id = follow(canonical_full(raw, &peer_plan.chosen));
            let id = canon_id.as_str();
            let Some((name, ver)) = parse_node_id(peers::split_node_id(id).0) else { continue };
            if policy_decides(&c.id, &name) {
                dirs_relinked |= unlink_own_version(&ws.root, &nm, c, &name, &own_layout);
                continue;
            }
            // a version its snap recorded that its env's root no longer gives it (the env moved on): the env's range
            // decides, below (own_ranges)
            // (as recorded: canonical_full takes a peer to the workspace version)
            let recorded = parse_node_id(peers::split_node_id(raw).0).and_then(|(_, v)| crate::semver::Semver::parse(&v));
            if env_root_range.get(&(c.id.clone(), name.clone())).is_some_and(|r| recorded.is_none_or(|v| !r.satisfies(&v))) {
                dirs_relinked |= unlink_own_version(&ws.root, &nm, c, &name, &own_layout);
                continue;
            }
            // peers have one workspace version; only a component's own declared version (its config's or its env's)
            // that the workspace version doesn't satisfy keeps its version
            if peer_plan.chosen.contains_key(&name) {
                match pinned_exceptions.get(&(c.id.clone(), name.clone())) {
                    Some(own) => {
                        dirs_relinked |= link_own_version(&ws.root, &nm, forced_harmony, c, &name, own, &own_layout)?;
                        nested += 1;
                    }
                    None => dirs_relinked |= unlink_own_version(&ws.root, &nm, c, &name, &own_layout),
                }
                continue;
            }
            // (a Harmony app's own context: its pinned aspects and the variants reaching them)
            let app_node = app_nodes.contains(raw);
            if (ws_packages.contains_key(&name) && !app_node) || foreign.contains(&format!("{name}@{ver}")) || !nodes.contains(id) {
                continue;
            }
            let differs = app_node || root_choice.get(name.as_str()).is_none_or(|r| parse_node_id(r).map(|(_, rv)| rv) != Some(ver.clone()));
            if differs {
                dirs_relinked |= link_own_version(&ws.root, &nm, forced_harmony, c, &name, id, &own_layout)?;
                nested += 1;
            } else {
                dirs_relinked |= unlink_own_version(&ws.root, &nm, c, &name, &own_layout);
            }
        }
    }
    // a component changed since its snap (a merge brought newer dependencies) declares component versions its
    // stored graph doesn't have: those that differ from the root's are linked the same way (legacy installs each
    // component's current manifest)
    for c in &comps {
        let Some(st) = status_report.components.iter().find(|s| s.id == c.id) else { continue };
        let in_graph: HashSet<(String, String)> = graph_of
            .get(&c.id)
            .map(|g| {
                g["edges"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|e| e["id"] == ".")
                    .flat_map(|e| e["neighbours"].as_array().into_iter().flatten().filter_map(|n| n["id"].as_str()))
                    .filter_map(|raw| parse_node_id(peers::split_node_id(raw).0))
                    .collect()
            })
            .unwrap_or_default();
        for d in &st.issues.ordered.components {
            // a snap's package version is 0.0.0-<hash> (as resolved, and as own_starts has it)
            let ver = if crate::hash::is_hash(&d.version) { format!("0.0.0-{}", d.version) } else { d.version.clone() };
            let (name, ver) = (&d.package_name, &ver);
            if policy_decides(&c.id, name) {
                continue;
            }
            if in_graph.contains(&(name.clone(), ver.clone())) || peer_plan.chosen.contains_key(name) || ws_packages.contains_key(name) || foreign.contains(&format!("{name}@{ver}")) {
                continue;
            }
            // another version of an aspect is the workspace's copy, except an app's own pin
            if aspect_rule.is_aspect(name) && aspect_rule.app_pins(&c.id, name).is_none() {
                dirs_relinked |= unlink_own_version(&ws.root, &nm, c, name, &own_layout);
                continue;
            }
            let Some(node) = own_node(&format!("{name}@{ver}"))
                .or_else(|| nodes.iter().find(|n| parse_node_id(peers::split_node_id(n).0).is_some_and(|(n2, v2)| n2 == *name && v2 == *ver)).cloned())
            else {
                continue;
            };
            if root_choice.get(name.as_str()).is_none_or(|r| parse_node_id(r).map(|(_, rv)| rv).as_ref() != Some(ver)) {
                dirs_relinked |= link_own_version(&ws.root, &nm, forced_harmony, c, name, &node, &own_layout)?;
                nested += 1;
            }
        }
    }
    // a component's own declared range its stored graph doesn't cover (snapped by bitx: no graph; changed since
    // the snap) and the root's version doesn't satisfy: the newest installed version that does, in its
    // node_modules (legacy installs each component's current manifest)
    for (cid, name, _, r) in own_ranges(&status_report, &comps, &ws_packages, &root_deps, env_rooted) {
        let Some(c) = comps.iter().find(|c| c.id == cid) else { continue };
        if aspect_rule.is_aspect(&name) && aspect_rule.app_pins(&cid, &name).is_none() {
            dirs_relinked |= unlink_own_version(&ws.root, &nm, c, &name, &own_layout);
            continue;
        }
        // a workspace peer's version the range allows is the component's too; one it doesn't allow isn't: the
        // component's own version, in its node_modules (as pnpm installs a component importer's dependency)
        if !policy_decides(&c.id, &name) && peer_plan.chosen.get(&name).and_then(|v| crate::semver::Semver::parse(v)).is_some_and(|v| r.satisfies(&v)) {
            continue;
        }
        let satisfies = |v: &str| crate::semver::Semver::parse(v).is_some_and(|v| r.satisfies(&v));
        let from_graph: Option<String> = graph_of.get(&c.id).and_then(|g| {
            g["edges"]
                .as_array()?
                .iter()
                .filter(|e| e["id"] == ".")
                .flat_map(|e| e["neighbours"].as_array().into_iter().flatten().filter_map(|n| n["id"].as_str()))
                .filter_map(|raw| parse_node_id(peers::split_node_id(raw).0))
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v)
        });
        if from_graph.as_deref().is_some_and(satisfies) {
            continue;
        }
        if root_choice.get(name.as_str()).and_then(|id| parse_node_id(id)).is_some_and(|(_, v)| satisfies(&v)) {
            // the graph's version (linked above) is one its current range no longer allows: the root's
            if from_graph.is_some() {
                dirs_relinked |= unlink_own_version(&ws.root, &nm, c, &name, &own_layout);
            }
            continue;
        }
        let best = nodes
            .iter()
            .filter(|id| !foreign.contains(*id))
            .filter_map(|id| parse_node_id(peers::split_node_id(id).0).filter(|(n, _)| *n == name).and_then(|(_, v)| crate::semver::Semver::parse(&v).filter(|v| r.satisfies(v)).map(|v| (id, v))))
            .max_by(|a, b| a.1.cmp(&b.1));
        if let Some((id, _)) = best {
            let id = own_node(peers::split_node_id(id).0).unwrap_or_else(|| id.clone());
            dirs_relinked |= link_own_version(&ws.root, &nm, forced_harmony, c, &name, &id, &own_layout)?;
            nested += 1;
        }
    }
    // a Harmony app's own versions of aspects (aspects.rs) in its dirs - a workspace aspect's pinned version too, which
    // the component links above leave to the workspace: its node, in the app's context when it has one
    for app in &aspect_rule.apps {
        let Some(c) = comps.iter().find(|c| c.id == app.id) else { continue };
        for (name, base) in &app.pins {
            let in_context = |n: &String| app_nodes.contains(n) || renamed.iter().any(|(old, new)| new == n && app_nodes.contains(old));
            let Some(node) = nodes.iter().filter(|n| peers::split_node_id(n).0 == base.as_str()).max_by_key(|n| (in_context(n), std::cmp::Reverse(n.len()))) else { continue };
            dirs_relinked |= link_own_version(&ws.root, &nm, forced_harmony, c, name, node, &own_layout)?;
            nested += 1;
        }
    }
    // ...and an app without a stored graph: its own dependencies reaching a pinned aspect, at their variants in its context
    for (cid, name, node) in &app_links {
        let Some(c) = comps.iter().find(|c| c.id == *cid) else { continue };
        let node = follow(node.clone());
        if nodes.contains(&node) {
            dirs_relinked |= link_own_version(&ws.root, &nm, forced_harmony, c, name, &node, &own_layout)?;
            nested += 1;
        }
    }
    // the root's versions a component shares, as variants built against its own peers (own_ctx), in its folder
    for (cid, name, variant) in &own_ctx_links {
        let Some(c) = comps.iter().find(|c| c.id == *cid) else { continue };
        if nodes.contains(variant) {
            dirs_relinked |= link_own_version(&ws.root, &nm, forced_harmony, c, name, variant, &own_layout)?;
            nested += 1;
        }
    }
    // nodeLinker "hoisted": a copy an earlier install placed in a component's node_modules (OWN_COPIES) that this one
    // didn't is a version the component no longer gets on its own (it takes the root's now): it goes, as npm removes
    // an extraneous nested package - left there, it shadows the root's. Only bitx's own copies: anything else there
    // (a package placed by hand) stays. The isolated layout's links are the unlink rules' (and dangle when pruned).
    if flat {
        let placed = own_placed.lock().unwrap();
        let now: BTreeMap<String, String> =
            placed.iter().filter_map(|(p, v)| p.strip_prefix(&ws.root).ok().map(|r| (r.to_string_lossy().replace('\\', "/"), v.clone()))).collect();
        for (rel, ver) in read_own_copies(&nm) {
            if !now.contains_key(&rel) && remove_own_copy(&ws.root, &own_dirs, &rel, &ver) {
                dirs_relinked = true;
            }
        }
        write_own_copies(&nm, &now)?;
    }
    report.own_copies_kept = std::mem::take(&mut *own_kept.lock().unwrap());
    report.nested_links = nested;
    report.components_linked = comps.len();
    // a component's own bins whose package went (its own version unlinked, pruned, or an earlier install's that this
    // plan doesn't have): left there, the command fails instead of falling through to the root's (each dir once, side
    // by side)
    comps.iter().map(|c| &c.root_dir).collect::<BTreeSet<_>>().into_par_iter().for_each(|dir| remove_dangling_bins(&ws.root.join(dir).join("node_modules").join(".bin")));
    // legacy's root components: opt-in; a default install removes any (bitx start's preview entries stay - a running
    // dev server watches them) and says when they'd help
    {
        let layout = roots::Layout {
            ws,
            nm: &nm,
            comps: &comps,
            status: &status_report,
            graphs: &graphs,
            nodes: &nodes,
            edges: &edges,
            root_choice: &root_choice,
            integrity: &integrity,
            versions: &versions,
            aliases: &aliases,
            foreign: &foreign,
            store: &store,
            hoisted: hoisted::enabled(ws.config()?.as_ref()),
        };
        let roots_dir = roots::roots_dir(ws);
        // the workspace envs load from their linked packages: each gets injected copies of the workspace components it
        // depends on, as legacy's install injects them (whatever the roots)
        roots::inject_env_dependencies(&layout)?;
        if legacy_roots {
            report.env_roots = roots::link(&layout, &roots_dir)?;
        } else if roots::env_roots_configured(ws.config()?.as_ref()) {
            // envs load from their roots (`bitx run` through Bit's runtime): those roots, as links, and none removed
            report.env_roots = roots::link_env_roots(&layout, &roots_dir, &env_rooted.by_package())?;
            report.roots_hint = roots::hint(&layout)?;
        } else {
            roots::remove_all(&roots_dir)?;
            if roots_dir != nm.join(".bit_roots") {
                roots::remove_all(&nm.join(".bit_roots"))?;
            }
            report.roots_hint = roots::hint(&layout)?;
        }
    }
    // dependencies' install scripts: only those the policy allows (legacy/pnpm 10 block them by default)
    {
        let dr = ws.config()?.map(|c| c["teambit.dependencies/dependency-resolver"].clone()).unwrap_or(Value::Null);
        let policy = scripts::Policy::load(&dr)?;
        let flat = hoisted::enabled(ws.config()?.as_ref());
        let location = |n: &str| -> Vec<PathBuf> {
            if flat {
                // the hoisted layout: every directory the version was placed in
                hoisted_placements.get(n.split('(').next().unwrap_or(n)).cloned().unwrap_or_default()
            } else {
                scripts::isolated_location(&pnpm, n)
            }
        };
        let t_scripts = Instant::now();
        let ran = scripts::run(&nm, &policy, &nodes, &edges, &location);
        crate::progress::log(&format!(
            "install: dependency install scripts: {} in {} ms",
            match &ran { Ok(r) => format!("{} built, {} not allowed", r.built.len(), r.ignored.len() + r.warned.len()), Err(e) => format!("failed: {e:#}") },
            t_scripts.elapsed().as_millis()
        ));
        match ran {
            Ok(r) => {
                report.scripts_built = r.built;
                report.scripts_ignored = r.ignored;
                report.scripts_warned = r.warned;
            }
            Err(e) => report.failures.push(format!("{e:#}")),
        }
    }
    report.link_ms = t2.elapsed().as_millis();
    crate::progress::log(&format!("install: linked in {} ms", report.link_ms));
    // the installed graph, for `bitx why`: packages and their dependencies, what each component uses
    // directly, the root versions, and the workspace's peers
    {
        let mut importers = serde_json::Map::new();
        for c in &comps {
            let direct: BTreeSet<String> = graph_of
                .get(&c.id)
                .map(|g| {
                    g["edges"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|e| e["id"] == ".")
                        .flat_map(|e| e["neighbours"].as_array().into_iter().flatten().filter_map(|n| n["id"].as_str()))
                        .map(|raw| follow(canonical_full(raw, &peer_plan.chosen)))
                        .filter(|id| nodes.contains(id) || edges.contains_key(id))
                        .collect()
                })
                .unwrap_or_default();
            // components without a stored graph (new, or packages install resolved): what they declare
            let mut direct = direct;
            if let Some(st) = status_report.components.iter().find(|st| st.id == c.id) {
                for p in st.issues.ordered.packages.iter().map(|p| &p.name).chain(st.issues.missing_packages.iter()) {
                    if let Some(id) = root_choice.get(p.as_str()) {
                        direct.insert(id.to_string());
                    }
                }
            }
            importers.insert(c.id.to_string(), json!(direct));
        }
        let graph_nodes: serde_json::Map<String, Value> =
            nodes.iter().map(|n| (n.clone(), json!(edges.get(n).map(|d| d.iter().filter(|x| nodes.contains(*x)).collect::<Vec<_>>()).unwrap_or_default()))).collect();
        let conflicts: Vec<Value> = peer_plan.conflicts.iter().map(|c| json!({ "name": c.name, "chosen": c.chosen, "unsatisfied": c.unsatisfied })).collect();
        // each package's integrity, as resolved: a snap records it in the components' dependencies graphs
        let node_integrity: serde_json::Map<String, Value> = versions.iter().map(|((n, v), i)| (format!("{n}@{v}"), Value::String(i.clone()))).collect();
        let graph = json!({ "nodes": graph_nodes, "importers": importers, "roots": root_choice, "peers": peer_plan.chosen, "peerConflicts": conflicts, "integrity": node_integrity });
        fs::write(nm.join(GRAPH_FILE), serde_json::to_vec(&graph)?)?;
    }

    // "lockfile": "pnpm": the same resolution as pnpm-lock.yaml, for pnpm, Renovate and the tools that read it
    if pnpm_lockfile {
        let packages = json!({ "roots": cache_roots, "resolved": cache_pkgs, "overrides": cache_overrides, "integrity": cached_integrity });
        let ws_names: HashSet<String> = ws_packages.keys().cloned().collect();
        let mut lock_integrity = versions.clone();
        for (k, i) in &laid_out_integrity {
            lock_integrity.entry(k.clone()).or_insert_with(|| i.clone());
        }
        let plan = pnpm_lock::Plan { packages: &packages, nodes: &nodes, edges: &edges, aliases: &aliases, integrity: &lock_integrity, bins: &bins, root_choice: &root_choice, ws_packages: &ws_names };
        let (lock, wanted) = if ws.config()?.is_some_and(|c| c["teambit.dependencies/dependency-resolver"]["rootComponents"] == true) {
            // legacy's form (root components): what a legacy `bit install` keeps as is
            let integrity_by_id: BTreeMap<String, String> = versions.iter().map(|((n, v), i)| (format!("{n}@{v}"), i.clone())).collect();
            let (legacy_projects, legacy_overrides) = legacy_manifests::manifests(&legacy_inputs(ws, &nm, &comps, &status_report, &ws_packages, &integrity_by_id)?);
            let comp_dirs: HashMap<String, String> = comps.iter().map(|c| (c.package_name.clone(), c.root_dir.clone())).collect();
            // versions legacy's manifests pin that the plan has none of (an aspect a component pins at another version
            // than the workspace's one copy, aspects.rs): resolved for the lockfile only - legacy installs them, bitx's
            // layout and links stay as they are
            let pins = legacy_pins_missing(&legacy_projects, &nodes, |n| ws_packages.contains_key(n));
            let mut lock_packages = packages.clone();
            let mut lock_nodes = nodes.clone();
            let mut lock_edges = edges.clone();
            let mut lock_aliases = aliases.clone();
            let mut lock_bins = bins.clone();
            if !pins.is_empty() {
                let mut existing: HashMap<String, Vec<(String, String)>> = HashMap::new();
                for id in &nodes {
                    if let Some((n, v)) = parse_node_id(id) {
                        existing.entry(n).or_default().push((v, id.clone()));
                    }
                }
                let resolved = resolve::resolve(&pins, &existing, &HashMap::new(), &regs, &Downloader::new(), &age_policy(ws)?, &overrides, &kept_roots(&root_votes));
                match resolved {
                    Ok(r) if r.unreachable.is_empty() => {
                        for p in r.packages.values().filter(|p| !r.incomplete.contains(&p.id)) {
                            lock_integrity.insert((p.name.clone(), p.version.clone()), p.integrity.clone());
                            lock_nodes.insert(p.id.clone());
                            lock_edges.entry(p.id.clone()).or_default().extend(p.deps.iter().cloned());
                            for (target, alias) in &p.aliases {
                                lock_aliases.insert((p.id.clone(), target.clone()), alias.clone());
                            }
                            if p.has_bin {
                                lock_bins.insert(p.id.clone(), true);
                            }
                            let mut v = json!({ "integrity": p.integrity, "deps": p.deps, "hasBin": p.has_bin });
                            record_peers(&mut v, &p.meta);
                            if !p.aliases.is_empty() {
                                v["aliases"] = json!(p.aliases);
                            }
                            for k in ["os", "cpu", "libc"] {
                                if !p.meta[k].is_null() {
                                    v[k] = p.meta[k].clone();
                                }
                            }
                            lock_packages["resolved"][p.id.as_str()] = v;
                        }
                    }
                    // (offline: the lockfile goes without them, and a legacy install resolves them itself)
                    Ok(r) => crate::progress::log(&format!("install: pnpm-lock.yaml without {}: unreachable", r.unreachable.join(", "))),
                    Err(e) => crate::progress::log(&format!("install: pnpm-lock.yaml without legacy's pinned versions: {e:#}")),
                }
            }
            let plan = pnpm_lock::Plan { packages: &lock_packages, nodes: &lock_nodes, edges: &lock_edges, aliases: &lock_aliases, integrity: &lock_integrity, bins: &lock_bins, root_choice: &root_choice, ws_packages: &ws_names };
            let pick = legacy_picker(&nm, &comps, &lock_nodes, &root_choice);
            let requiring_build: BTreeSet<String> = nodes
                .iter()
                .filter(|n| parse_node_id(n).is_some_and(|(name, _)| !scripts::lifecycle_scripts(&nm.join(".pnpm").join(node_dir(n)).join("node_modules").join(name)).is_empty()))
                .cloned()
                .collect();
            let dr = ws.config()?.map(|c| c["teambit.dependencies/dependency-resolver"].clone()).unwrap_or(Value::Null);
            let form = pnpm_lock::LegacyForm {
                projects: &legacy_projects,
                overrides: &legacy_overrides,
                components: &comp_dirs,
                pick: &pick,
                requiring_build: &requiring_build,
                auto_install_peers: dr["autoInstallPeers"].as_bool().unwrap_or(true),
                dedupe_peers: dr["dedupePeers"].as_bool().unwrap_or(true),
            };
            let lock = pnpm_lock::legacy_lockfile(&plan, &form);
            let wanted = vec![pnpm_lock::legacy_specifiers(&legacy_projects), pnpm_lock::importer_specifiers(&lock["importers"])];
            (lock, wanted)
        } else {
            let projects = pnpm_importers(&nm, &comps, &status_report, &root_deps, &root_choice, &nodes, &ws_packages);
            let lock = pnpm_lock::workspace_lockfile(&plan, &projects);
            let wanted = vec![pnpm_lock::importer_specifiers(&lock["importers"])];
            (lock, wanted)
        };
        // a pnpm-lock.yaml that already says this (legacy's own, an earlier install's) stays as it is
        let kept = pnpm_lock::keeps(&ws.root, &wanted, &packages);
        if frozen {
            // (an edited one was installed from: its versions are what bit.lock adopts next)
            if !kept && pnpm_lock::intact(&ws.root) && fs::read_to_string(ws.root.join(pnpm_lock::PNPM_LOCK))? != pnpm_lock::render(&lock) {
                bail!("pnpm-lock.yaml is out of date: run {BIT} install and commit it");
            }
        } else if kept {
            pnpm_lock::mark(&ws.root)?;
        } else {
            report.pnpm_lock_written = pnpm_lock::write(&ws.root, &lock)?;
        }
    }
    // (nor after packages that didn't resolve - the next install plans again, and resolves them again -, unless the
    // registry said it has no such package at all (404, 410): recorded, and the next install, with nothing else changed,
    // only asks for those again - up to date while they're still not there. A workspace depending on an unpublished
    // package planned everything on every install to get the same answer, never up to date)
    if report.failures.is_empty() && report.unresolved.iter().all(|f| unpublished_package(f).is_some()) {
        let mut recorded = state_with_roots(install_state(&ws.root, &nm, &plan_hash, &nodes, fingerprint_now(&report, dirs_relinked)?, &components_roots));
        if !flat && !pnpm_mode {
            recorded["links"] = planned_links_record(&ws.root, &planned_links.into_inner().unwrap());
            // ...and the commands linked at the root and in the components' dirs
            let bin_dirs: Vec<PathBuf> = std::iter::once(nm.clone()).chain(comps.iter().filter(|c| !is_root_dir(c)).map(|c| ws.root.join(&c.root_dir).join("node_modules"))).collect();
            recorded["bins"] = bin_links_record(&ws.root, &bin_dirs);
        }
        if !report.unresolved.is_empty() {
            recorded["unresolved"] = json!(report.unresolved);
        }
        fs::write(&state_path, serde_json::to_string_pretty(&recorded)?)?;
    }
    Ok(report)
}

/// The package an `unresolved` entry says the registry has no such package as (`name: <url> responded with HTTP 404`,
/// or 410): its metadata, not a version's or a range's, and not a 404 that may be missing credentials.
fn unpublished_package(failure: &str) -> Option<&str> {
    let (name, why) = failure.split_once(": ")?;
    let bare = !name.is_empty() && name.get(1..).is_some_and(|rest| !rest.contains('@'));
    let status = why.split(" responded with HTTP ").nth(1).and_then(|r| r.get(..3));
    (bare && matches!(status, Some("404" | "410")) && !why.contains("missing credentials")).then_some(name)
}

/// Whether every package an install recorded as unpublished (`recorded`: its `unresolved` entries) still is: its
/// metadata asked for again, once each, side by side, and answered 404 or 410. Any other entry, an answer, or no
/// answer, and it isn't (the install plans again).
fn still_unpublished(root: &Path, recorded: &[String]) -> bool {
    if recorded.is_empty() {
        return true;
    }
    let Some(names) = recorded.iter().map(|f| unpublished_package(f)).collect::<Option<Vec<&str>>>() else { return false };
    let regs = Registries::load(root, crate::global_config::GlobalConfig::load().token());
    let dl = Downloader::new();
    names.par_iter().all(|name| match dl.metadata_tries(&regs, name, false, 1, std::time::Duration::from_secs(20)) {
        Ok(_) => false,
        Err(e) => matches!(registry::http_status(&format!("{e:#}")), Some(404 | 410)),
    })
}

/// What legacy's install builds its pnpm manifests from (see `legacy_manifests`): each component's dependency list
/// and env, each env's own peers and package, the workspace policy and overrides.
fn legacy_inputs(ws: &Workspace, nm: &Path, comps: &[WsComponent], status_report: &crate::status::StatusReport, ws_packages: &HashMap<String, &WsComponent>, integrity: &BTreeMap<String, String>) -> Result<legacy_manifests::Inputs> {
    use legacy_manifests::{Comp, CompDep, Env, Inputs, Pkg};
    let mut inp = Inputs::default();
    let cfg = ws.config()?.unwrap_or(Value::Null);
    let dr = &cfg["teambit.dependencies/dependency-resolver"];
    // a .bitmap workspace's root package.json first, over workspace.jsonc's per package and lifecycle (legacy's
    // mergeWorkspacePolices: its entries come before the config's, and the first one is kept); workspace components
    // aren't packages
    let (pj_deps, pj_peers) = crate::workspace::root_package_json_policy(&ws.root);
    for (deps, lifecycle) in [(&pj_deps, "runtime"), (&pj_peers, "peer")] {
        for (name, version) in deps.iter().filter(|(n, _)| !ws_packages.contains_key(*n)) {
            inp.root_policy.push((name.clone(), version.clone(), lifecycle.to_string()));
        }
    }
    for (key, lifecycle) in [("dependencies", "runtime"), ("devDependencies", "dev"), ("peerDependencies", "peer")] {
        for (name, v) in dr["policy"][key].as_object().into_iter().flatten() {
            let from_package_json = if lifecycle == "peer" { pj_peers.contains_key(name) } else { pj_deps.contains_key(name) };
            if from_package_json {
                continue;
            }
            let version = v.as_str().map(String::from).or_else(|| v["version"].as_str().map(String::from)).unwrap_or_default();
            inp.root_policy.push((name.clone(), version, lifecycle.to_string()));
        }
    }
    if let Some(o) = dr["overrides"].as_object() {
        inp.overrides = o.clone();
    }
    let mut env_order: Vec<(String, Option<String>)> = Vec::new();
    // (a package root's directory is the root project's: its packages are the root manifest's already)
    for c in comps.iter().filter(|c| c.root_dir != ".") {
        let Some(st) = status_report.components.iter().find(|st| st.id == c.id) else { continue };
        // the component's env as configured now (its version from the stored one when the config names none)
        let (env, ver) = configured_env(c, Some(st)).unwrap_or_else(|| ("teambit.harmony/node".to_string(), None));
        let env_key = match &ver {
            Some(v) => format!("{env}@{v}"),
            None => env.clone(),
        };
        if !env_order.iter().any(|(e, v)| *e == env && *v == ver) {
            env_order.push((env.clone(), ver.clone()));
        }
        let extensions: HashSet<String> = st.issues.extensions.iter().map(|(id, _, _)| id.split('@').next().unwrap_or(id).to_string()).collect();
        let packages = st.issues.ordered.packages.iter().map(|p| Pkg { name: p.name.clone(), version: p.version.clone(), lifecycle: p.lifecycle.to_string(), optional: p.optional == Some(true) }).collect();
        // the component's aspects (its env among them) are dev component dependencies in legacy's list, after the rest
        let aspect_deps: Vec<CompDep> = st
            .issues
            .extensions
            .iter()
            .filter_map(|(id, _, ver)| {
                let ver = ver.clone()?;
                let bare = id.split('@').next().unwrap_or(id);
                if crate::deps::core_aspects::is_core_aspect_id(bare) || st.issues.ordered.components.iter().any(|d| d.id.to_string() == bare) {
                    return None;
                }
                let pkg = component_package_name(&ComponentId::parse_scoped(bare).0);
                Some(CompDep { in_workspace: ws_packages.contains_key(&pkg), package_name: pkg, version: ver, lifecycle: "dev".to_string(), extension: true })
            })
            .collect();
        let components = st
            .issues
            .ordered
            .components
            .iter()
            .map(|d| {
                let bare = d.id.to_string();
                CompDep {
                    package_name: d.package_name.clone(),
                    version: d.version.clone(),
                    lifecycle: if d.dev { "dev" } else if d.peer_range.is_some() { "peer" } else { "runtime" }.to_string(),
                    in_workspace: ws_packages.contains_key(&d.package_name),
                    extension: extensions.contains(&bare) || bare == env,
                }
            })
            .chain(aspect_deps)
            // env peers that are components (an env.jsonc peer naming a component's package)
            .chain(st.issues.env_peer_components.iter().filter(|(cid, ..)| !st.issues.ordered.components.iter().any(|d| d.id == *cid)).map(|(_, version, _, pkg, _, _)| CompDep {
                package_name: pkg.clone(),
                version: version.clone(),
                lifecycle: "peer".to_string(),
                in_workspace: ws_packages.contains_key(pkg),
                extension: false,
            }))
            .collect();
        let missing = st.issues.missing_packages.iter().map(|m| (m.clone(), false)).collect();
        inp.comps.push(Comp { dir: c.root_dir.clone(), package_name: c.package_name.clone(), env: env_key, packages, components, missing });
    }
    for app in crate::apps::legacy_apps(ws).unwrap_or_default() {
        let Some(c) = comps.iter().find(|c| c.id == app.id) else { continue };
        inp.apps.push(legacy_manifests::App { package_name: c.package_name.clone(), root_dir: format!("node_modules/.bit_roots/{}", app.id.to_string().replace('/', "_")) });
    }
    for (env, ver) in env_order {
        let id = match &ver {
            Some(v) => format!("{env}@{v}"),
            None => env.clone(),
        };
        let (cid, _) = ComponentId::parse_scoped(&env);
        let pkg = component_package_name(&cid);
        let core = crate::deps::core_aspects::is_core_env(&env);
        let in_ws = ws_packages.contains_key(&pkg);
        let mut self_peers = Vec::new();
        if let Some(policy) = env_peer_policy(ws, nm, &env, ver.as_deref().unwrap_or_default(), integrity) {
            match policy["peers"].as_array() {
                Some(peers) => {
                    for p in peers {
                        let (Some(name), Some(version)) = (p["name"].as_str(), p["version"].as_str()) else { continue };
                        if self_peers.iter().any(|(n, ..): &(String, String, bool, bool)| n == name) {
                            continue;
                        }
                        self_peers.push((name.to_string(), version.to_string(), p["workspaceSingleton"] == true, p["override"] == true));
                    }
                }
                // (an env without `peers`: its legacy peerDependencies, as core envs have them)
                None => {
                    for (name, v) in policy["peerDependencies"].as_object().into_iter().flatten() {
                        self_peers.push((name.clone(), v.as_str().unwrap_or("*").to_string(), false, false));
                    }
                }
            }
        }
        let external = !core && !in_ws;
        let dir = match (&ver, external) {
            (Some(v), true) => format!("{}@{v}", env.replace('/', "_")),
            _ => env.replace('/', "_"),
        };
        let package = match (&ver, external) {
            (Some(v), true) => Some((pkg, v.clone())),
            _ => None,
        };
        inp.envs.push(Env { id, self_peers, package, root_dir: format!("node_modules/.bit_roots/{dir}") });
    }
    Ok(inp)
}

/// The (name, specifier) pairs legacy's manifests ask for that no planned node satisfies: registry specifiers (ranges
/// and versions) of packages that aren't workspace components.
fn legacy_pins_missing(projects: &[legacy_manifests::Project], nodes: &BTreeSet<String>, is_component: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    let mut by_name: HashMap<String, Vec<crate::semver::Semver>> = HashMap::new();
    for n in nodes {
        if let Some((name, v)) = parse_node_id(n) {
            if let Some(v) = crate::semver::Semver::parse(&v) {
                by_name.entry(name).or_default().push(v);
            }
        }
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for p in projects {
        for m in [&p.manifest].into_iter().chain(p.raw.as_ref()) {
            for section in [&m.dependencies, &m.optional_dependencies, &m.dev_dependencies, &m.peer_dependencies] {
                for (name, spec) in section {
                    let Some(spec) = spec.as_str() else { continue };
                    if is_component(name) || out.iter().any(|(n, s)| n == name && s == spec) {
                        continue;
                    }
                    let Some(r) = range::Range::parse(spec).filter(|_| spec.starts_with(|c: char| c.is_ascii_digit() || "^~<>=*".contains(c))) else { continue };
                    if by_name.get(name).is_some_and(|vs| vs.iter().any(|v| r.satisfies(v))) {
                        continue;
                    }
                    out.push((name.clone(), spec.to_string()));
                }
            }
        }
    }
    out
}

/// How legacy's importers get bitx's nodes: a component's dependency the node bitx links for it (its own copy, else
/// the root's) when that fits the specifier, else the highest planned version that does (the root's first).
fn legacy_picker<'a>(nm: &'a Path, comps: &'a [WsComponent], nodes: &'a BTreeSet<String>, root_choice: &'a BTreeMap<&'a str, &'a str>) -> impl Fn(&str, &str, &str) -> Option<String> + 'a {
    let by_dir: HashMap<String, &String> = nodes.iter().map(|n| (node_dir(n), n)).collect();
    let mut by_name: HashMap<String, Vec<&String>> = HashMap::new();
    for n in nodes {
        if let Some((name, _)) = parse_node_id(n) {
            by_name.entry(name).or_default().push(n);
        }
    }
    let comp_by_dir: HashMap<&str, &WsComponent> = comps.iter().map(|c| (c.root_dir.as_str(), c)).collect();
    move |dir: &str, name: &str, spec: &str| -> Option<String> {
        // an npm alias: the aliased package at its range
        let (pkg, range) = match spec.strip_prefix("npm:") {
            Some(rest) => match rest[1..].find('@') {
                Some(i) => (rest[..i + 1].to_string(), rest[i + 2..].to_string()),
                None => (rest.to_string(), "*".to_string()),
            },
            None => (name.to_string(), spec.to_string()),
        };
        let parsed = range::Range::parse(&range);
        let fits = |n: &str| -> bool {
            let Some((nname, v)) = parse_node_id(n) else { return false };
            nname == pkg && parsed.as_ref().is_none_or(|r| crate::semver::Semver::parse(&v).is_some_and(|sv| r.satisfies(&sv)))
        };
        let own = comp_by_dir.get(dir).and_then(|c| fs::read_link(nm.join(&c.package_name).join("node_modules").join(name)).ok()).and_then(|t| {
            let parts: Vec<String> = t.components().map(|p| p.as_os_str().to_string_lossy().to_string()).collect();
            let at = parts.iter().position(|p| p == ".pnpm")?;
            by_dir.get(parts.get(at + 1)?).map(|n| n.to_string())
        });
        let root = root_choice.get(name).map(|n| n.to_string());
        for c in [&own, &root].into_iter().flatten() {
            if fits(c) {
                return Some(c.clone());
            }
        }
        let mut best: Option<(&String, crate::semver::Semver)> = None;
        for n in by_name.get(&pkg).into_iter().flatten() {
            if !fits(n) {
                continue;
            }
            let Some(v) = parse_node_id(n).and_then(|(_, v)| crate::semver::Semver::parse(&v)) else { continue };
            let better = match &best {
                None => true,
                Some((b, bv)) => v > *bv || (v == *bv && (n.len(), n.as_str()) < (b.len(), b.as_str())),
            };
            if better {
                best = Some((n, v));
            }
        }
        best.map(|(n, _)| n.clone()).or(own).or(root)
    }
}

/// `BITX_LEGACY_MANIFESTS=<file>`: the manifests legacy would hand pnpm, as bitx computes them (for comparing with
/// legacy's own).
fn dump_legacy_manifests(path: &std::ffi::OsStr, projects: &[legacy_manifests::Project], overrides: &serde_json::Map<String, Value>) -> Result<()> {
    let mut out = serde_json::Map::new();
    for p in projects {
        out.insert(p.dir.clone(), json!({ "manifest": p.manifest.to_json(), "raw": p.raw.as_ref().map(|r| r.to_json()) }));
    }
    fs::write(path, serde_json::to_vec_pretty(&json!({ "projects": out, "overrides": overrides }))?)?;
    Ok(())
}

/// The workspace's projects as pnpm importers: the root with the workspace's own dependencies, and each component with
/// what it declares - resolved to the node it gets (its own copy in `node_modules/<pkg>/node_modules`, else the root's),
/// workspace components as links.
fn pnpm_importers(
    nm: &Path,
    comps: &[WsComponent],
    status_report: &crate::status::StatusReport,
    root_deps: &BTreeMap<String, String>,
    root_choice: &BTreeMap<&str, &str>,
    nodes: &BTreeSet<String>,
    ws_packages: &HashMap<String, &WsComponent>,
) -> Vec<pnpm_lock::Importer> {
    use pnpm_lock::{DepTarget, Importer, ImporterDep};
    let by_dir: HashMap<String, &String> = nodes.iter().map(|n| (node_dir(n), n)).collect();
    let target = |c: Option<&WsComponent>, name: &str| -> Option<DepTarget> {
        if let Some(other) = ws_packages.get(name) {
            return Some(DepTarget::Component(other.root_dir.clone()));
        }
        // a component's own copy: linked into .pnpm/<node>/node_modules/<name>
        let own = c.and_then(|c| fs::read_link(nm.join(&c.package_name).join("node_modules").join(name)).ok()).and_then(|t| {
            let parts: Vec<String> = t.components().map(|p| p.as_os_str().to_string_lossy().to_string()).collect();
            let at = parts.iter().position(|p| p == ".pnpm")?;
            by_dir.get(parts.get(at + 1)?).map(|n| n.to_string())
        });
        own.or_else(|| root_choice.get(name).map(|n| n.to_string())).map(DepTarget::Node)
    };
    let dep = |name: &str, section: &'static str, specifier: &str, target: DepTarget| -> ImporterDep {
        let specifier = match (&target, specifier) {
            (DepTarget::Component(_), _) => "workspace:*".to_string(),
            (DepTarget::Node(n), "") => parse_node_id(n).map(|(_, v)| v).unwrap_or_default(),
            (_, s) => s.to_string(),
        };
        ImporterDep { name: name.to_string(), section, specifier, target }
    };
    let mut out = vec![Importer {
        dir: ".".to_string(),
        deps: root_deps.iter().filter_map(|(name, range)| Some(dep(name, "dependencies", range, target(None, name)?))).collect(),
    }];
    for c in comps {
        let Some(st) = status_report.components.iter().find(|st| st.id == c.id) else { continue };
        let mut seen: HashSet<String> = HashSet::new();
        // a package root's directory is the root importer's: its dependencies join that importer's (pnpm has one per
        // directory)
        let at_root = c.root_dir == ".";
        if at_root {
            seen.extend(out[0].deps.iter().map(|d| d.name.clone()));
        }
        let mut deps = Vec::new();
        for p in &st.issues.ordered.packages {
            let section = if p.optional == Some(true) {
                "optionalDependencies"
            } else if p.lifecycle == "dev" {
                "devDependencies"
            } else {
                // peers too: pnpm installs a project's peers (autoInstallPeers)
                "dependencies"
            };
            if seen.insert(p.name.clone()) {
                if let Some(t) = target(Some(c), &p.name) {
                    deps.push(dep(&p.name, section, &p.version, t));
                }
            }
        }
        for d in &st.issues.ordered.components {
            let version = if crate::hash::is_hash(&d.version) { format!("0.0.0-{}", d.version) } else { d.version.clone() };
            let specifier = d.peer_range.clone().unwrap_or(version);
            if seen.insert(d.package_name.clone()) {
                if let Some(t) = target(Some(c), &d.package_name) {
                    deps.push(dep(&d.package_name, if d.dev { "devDependencies" } else { "dependencies" }, &specifier, t));
                }
            }
        }
        if at_root {
            out[0].deps.extend(deps);
        } else {
            out.push(Importer { dir: c.root_dir.clone(), deps });
        }
    }
    out
}

/// `bitx install <packages>` (legacy `bit install <pkg>`): each package goes into workspace.jsonc's
/// dependency policy - `dependencies`, or `peerDependencies` with `peer` - as given (`name@range`) or as
/// `<prefix><latest>` (`^` by default), comments and formatting kept. Returns (name, range, field).
pub fn add_to_policy(ws: &Workspace, specs: &[String], peer: bool, prefix: &str) -> Result<Vec<(String, String, &'static str)>> {
    let regs = Registries::load(&ws.root, crate::global_config::GlobalConfig::load().token());
    let dl = Downloader::new();
    let age = age_policy(ws)?;
    let field = if peer { "peerDependencies" } else { "dependencies" };
    let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    let mut src = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let mut added = Vec::new();
    for spec in specs {
        // `@scope/name@range`: the version separator is an `@` after the first character
        let (name, range) = match spec[1..].find('@') {
            Some(i) => (spec[..i + 1].to_string(), spec[i + 2..].to_string()),
            None => (spec.clone(), String::new()),
        };
        anyhow::ensure!(!name.is_empty() && !name.contains(' '), "{spec}: not a package name");
        let range = if range.is_empty() || range == "latest" {
            format!("{prefix}{}", resolve::latest_allowed(&dl, &regs, &name, &age)?)
        } else if range.starts_with('~') || range.starts_with('^') || crate::semver::Semver::parse(&range).is_some() {
            range
        } else {
            // another range (`1`, `>=2`): the prefix and the version it resolves to (legacy getVersionWithSavePrefix)
            let meta = dl.metadata(&regs, &name, age.applies(&name, &regs))?;
            match resolve::pick_allowed(&meta, &name, &regs, &range, &age) {
                Some(v) => format!("{prefix}{v}"),
                None => anyhow::bail!("{name}@{range}: no published version satisfies it"),
            }
        };
        src = crate::workspace::jsonc::set_string(&src, &["teambit.dependencies/dependency-resolver", "policy", field, &name], &range)?;
        added.push((name, range, field));
    }
    // valid before it's written
    crate::workspace::jsonc::parse(&src)?;
    fs::write(&path, src)?;
    Ok(added)
}

/// The package names the envs of this install's pending-import components (their versions couldn't be fetched) bring
/// - their policy's dependencies, dev dependencies and peers, and a component env's own package - when there are such
/// components. Their recorded versions aren't there to say which of those they use, so bit.lock's entries for them
/// stay ([`keep_pending_env_entries`]); everything else - an upgrade, a removed dependency - is written as planned.
static PENDING_ENV_PACKAGES: std::sync::Mutex<Option<BTreeSet<String>>> = std::sync::Mutex::new(None);

fn set_pending_env_packages(ws: &Workspace, status: &crate::status::StatusReport) {
    // (no env configured: Bit's default, which the version recorded - as the install's own fallback)
    let envs: BTreeSet<String> = status.components.iter().filter(|st| st.import_pending).map(|st| st.issues.env.clone().unwrap_or_else(|| "teambit.harmony/node".to_string())).collect();
    let mut names = BTreeSet::new();
    if !envs.is_empty() {
        let integrity = lock_integrity(ws);
        let nm = ws.root.join("node_modules");
        for env in &envs {
            let (id, ver) = match env.rsplit_once('@').filter(|(i, v)| !i.is_empty() && !v.contains('/')) {
                Some((i, v)) => (i.to_string(), v.to_string()),
                None => (env.clone(), String::new()),
            };
            if crate::env_policy::core_env_policy(&id).is_none() {
                names.insert(component_package_name(&ComponentId::parse_scoped(&id).0));
            }
            if let Some(p) = env_peer_policy(ws, &nm, &id, &ver, &integrity) {
                for k in ["dependencies", "devDependencies", "peerDependencies"] {
                    names.extend(p[k].as_object().into_iter().flatten().map(|(n, _)| n.clone()));
                }
                names.extend(p["peers"].as_array().into_iter().flatten().filter_map(|x| x["name"].as_str().map(String::from)));
            }
        }
    }
    *PENDING_ENV_PACKAGES.lock().unwrap_or_else(|e| e.into_inner()) = (!envs.is_empty()).then_some(names);
}

/// `new` (a packages section) with `old`'s roots named in `names` that it left out put back, each with the resolved
/// entries it reaches in `old` (and their integrities): what the pending components' envs had. A root `new` has (an
/// upgrade) and anything not named stay as planned.
fn keep_pending_env_entries(old: &Value, mut new: Value, names: &BTreeSet<String>) -> Value {
    let kept: Vec<(String, Value)> = old["roots"].as_object().into_iter().flatten().filter(|(n, _)| names.contains(n.as_str()) && new["roots"].get(n.as_str()).is_none()).map(|(n, v)| (n.clone(), v.clone())).collect();
    if kept.is_empty() {
        return new;
    }
    let mut queue: Vec<String> = kept.iter().filter_map(|(_, v)| v.as_str().map(String::from)).collect();
    let mut seen = BTreeSet::new();
    while let Some(id) = queue.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(entry) = old["resolved"].get(&id) else { continue };
        if new["resolved"].get(&id).is_none() {
            if let Some(o) = new["resolved"].as_object_mut() {
                o.insert(id.clone(), entry.clone());
            } else {
                new["resolved"] = json!({ id.clone(): entry.clone() });
            }
            if let Some(i) = old["integrity"].get(&id) {
                if let Some(o) = new["integrity"].as_object_mut() {
                    o.insert(id.clone(), i.clone());
                }
            }
        }
        queue.extend(entry["deps"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(String::from)));
    }
    crate::progress::log(&format!("install: bit.lock keeps {} package(s) of the envs of components whose versions couldn't be fetched: {}", kept.len(), kept.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")));
    if let Some(o) = new["roots"].as_object_mut() {
        o.extend(kept);
    }
    new
}

/// bit.lock's packages, written when they differ from what's there (or it's missing, or an older version):
/// an install that changes nothing leaves it alone. Returns whether it was written.
/// A packages section's non-empty sections (what a lock records).
fn lock_sections(v: &Value) -> BTreeMap<String, Value> {
    v.as_object().into_iter().flatten().filter(|(_, s)| s.as_object().is_some_and(|o| !o.is_empty())).map(|(k, s)| (k.clone(), s.clone())).collect()
}

fn write_lock_if_changed(root: &Path, packages: Value) -> Result<bool> {
    let lock = crate::workspace::manifest::read_lock_value(root)?;
    let packages = match PENDING_ENV_PACKAGES.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(names) => keep_pending_env_entries(&lock["packages"], packages, names),
        None => packages,
    };
    if lock["lockfileVersion"].as_u64() == Some(2) && lock_sections(&lock["packages"]) == lock_sections(&packages) {
        return Ok(false);
    }
    crate::workspace::manifest::write_packages(root, &packages)?;
    crate::progress::log(&format!("install: bit.lock written ({} packages)", packages["resolved"].as_object().map_or(0, |m| m.len())));
    Ok(true)
}

/// Switching lanes: bit.lock goes with the lane, like a lockfile with its branch. The current one is kept as
/// `from`'s (`node_modules/.bitx-locks/`, never committed) and `to`'s comes back if it has one, so the install that
/// follows starts from the versions that lane had - nothing to resolve unless the lane itself changed. Returns
/// whether a lock was restored.
pub fn swap_lock_for_lane(root: &Path, from: &str, to: &str) -> Result<bool> {
    let dir = root.join("node_modules").join(".bitx-locks");
    let key = |lane: &str| dir.join(format!("{}.lock", lane.replace('/', "+")));
    let lock = root.join(crate::workspace::manifest::LOCK);
    if !root.join("node_modules").is_dir() {
        return Ok(false);
    }
    fs::create_dir_all(&dir)?;
    if lock.exists() {
        fs::copy(&lock, key(from))?;
    }
    // pnpm mode's lockfile (one bitx wrote) goes with the lane the same way
    let pnpm_key = |lane: &str| dir.join(format!("{}.pnpm-lock.yaml", lane.replace('/', "+")));
    let pnpm_lock = root.join(pnpm_lock::PNPM_LOCK);
    if pnpm_lock::written_by_bitx(root) {
        fs::copy(&pnpm_lock, pnpm_key(from))?;
    }
    let mut restored = false;
    if pnpm_key(to).exists() {
        fs::copy(pnpm_key(to), &pnpm_lock)?;
        restored = true;
    }
    if key(to).exists() {
        // the packages install resolved on that lane; the components' versions are the ones the switch just wrote
        // (manifest mode keeps them in bit.lock too): never the copy's, saved before that lane's last snaps
        // (manifest mode only, and only when both copies read: a .bitmap workspace, or a bit.lock that doesn't
        // parse - conflict markers - gets the saved copy as before)
        let manifest = !root.join(crate::workspace::BITMAP).exists();
        let current = if manifest { crate::workspace::manifest::read_lock_value(root).ok() } else { None };
        let saved = fs::read_to_string(key(to)).ok().and_then(|s| crate::workspace::jsonc::parse(&s.lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>().join("\n")).ok());
        match (current.filter(|c| c["components"].is_object()), saved) {
            (Some(_), Some(saved)) => crate::workspace::manifest::write_packages(root, &saved["packages"])?,
            _ => {
                fs::copy(key(to), &lock)?;
            }
        }
        restored = true;
    }
    Ok(restored)
}

/// Marks packages an install left in .pnpm because an app was running: the next install after it stops removes them.
const PRUNE_PENDING: &str = ".bitx-prune-pending";

/// Whether an app of this workspace is running (`bitx run`: a node process whose arguments name the workspace's
/// node_modules).
fn apps_running(nm: &Path) -> bool {
    let Ok(out) = std::process::Command::new("ps").args(["-axo", "args="]).output() else { return false };
    // paths compared resolved (the app may name /tmp/x, the install /private/tmp/x)
    let Ok(target) = nm.canonical() else { return false };
    let root = target.parent().map(Path::to_path_buf);
    let text = String::from_utf8_lossy(&out.stdout);
    // a `bitx run` app (its paths in this node_modules), or one of `bitx start`'s preview servers (this workspace)
    let app = text
        .lines()
        .filter(|l| l.contains("bitx-run-"))
        .flat_map(|l| l.split_whitespace())
        .filter_map(|tok| tok.find("/node_modules").map(|i| &tok[..i + "/node_modules".len()]))
        .any(|p| Path::new(p).canonical().is_ok_and(|c| c == target));
    app || text
        .lines()
        .filter(|l| l.contains("bitx-preview-host"))
        .flat_map(|l| l.split_whitespace())
        .any(|tok| root.as_ref().is_some_and(|r| Path::new(tok).canonical().is_ok_and(|c| &c == r)))
}

/// npm aliases (`"ramda": "npm:@pnpm/ramda@0.28.1"`) of the packages no bit.lock entry describes - a component's stored
/// graph records a dependency by its package id only (legacy's graph keeps no name for a transitive dependency): from
/// the package's manifest in the store, so the dependency is linked under the name its dependent requires
/// (`ramda`, not `@pnpm/ramda`: "Cannot find module 'ramda/src/isEmpty'").
fn manifest_aliases(
    nodes: &BTreeSet<String>,
    edges: &BTreeMap<String, BTreeSet<String>>,
    recorded: &BTreeMap<String, Value>,
    versions: &BTreeMap<(String, String), String>,
    store: &Store,
    aliases: &mut HashMap<(String, String), String>,
) {
    let recorded_bases: HashSet<&str> = recorded.keys().map(|k| peers::split_node_id(k).0).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut candidates: Vec<(&str, &BTreeSet<String>, &String)> = Vec::new();
    for n in nodes {
        let base = peers::split_node_id(n).0;
        if !seen.insert(base) || recorded_bases.contains(base) {
            continue;
        }
        let Some(deps) = edges.get(n).filter(|d| !d.is_empty()) else { continue };
        let Some((name, ver)) = parse_node_id(base) else { continue };
        let Some(i) = versions.get(&(name, ver)) else { continue };
        candidates.push((base, deps, i));
    }
    // (the manifests read in parallel: thousands of them on a workspace's first plan after an edit)
    let manifests: Vec<(&str, &BTreeSet<String>, Value)> = candidates
        .into_par_iter()
        .filter_map(|(base, deps, i)| {
            if !store.has(i) {
                return None;
            }
            let text = store.path_for(i).ok().and_then(|d| fs::read_to_string(d.join("package.json")).ok())?;
            if !text.contains("npm:") {
                return None;
            }
            Some((base, deps, serde_json::from_str::<Value>(&text).ok()?))
        })
        .collect();
    for (base, deps, manifest) in manifests {
        aliases_from_manifest(base, deps, &manifest, aliases);
    }
}

/// A stored graph's package depending on two versions of one name (`@isaacs/cliui` on string-width 5 and, as
/// `string-width-cjs`, string-width 4): one of them is an npm alias, named before anything is planned by name - else
/// the plan keeps one of the two (each dependent links one package per name). From the package's manifest: the store's
/// copy, else the registry's.
///
/// Only two different versions count (peer variants of one version - `x@1(react@17)` and `x@1(react@18)` - are never
/// an alias), and the registry is asked for the packages the store lacks all at once, each name once: asked one at a
/// time, a registry that answers slowly - or not at all, four timeouts per package - kept an install in "loading
/// dependency graphs" for over an hour with nothing in the log. Two tries of at most 30 s each: the lookup is a
/// refinement (a package it can't read is planned without its aliases, as before).
fn duplicate_name_aliases(
    edges: &BTreeMap<String, BTreeSet<String>>,
    integrity: &BTreeMap<String, String>,
    regs: &Registries,
    store: Option<&Store>,
    aliases: &mut HashMap<(String, String), String>,
) {
    let t0 = Instant::now();
    let mut done: HashSet<&str> = HashSet::new();
    // (package base id, its dependencies) to read a manifest for
    let mut candidates: Vec<(&str, &BTreeSet<String>)> = Vec::new();
    for (id, deps) in edges {
        let base = peers::split_node_id(id).0;
        let mut versions: HashMap<String, HashSet<String>> = HashMap::new();
        for d in deps {
            if let Some((n, v)) = parse_node_id(peers::split_node_id(d).0) {
                versions.entry(n).or_default().insert(v);
            }
        }
        if !versions.values().any(|v| v.len() > 1) || !done.insert(base) {
            continue;
        }
        if deps.iter().any(|d| aliases.contains_key(&(base.to_string(), peers::split_node_id(d).0.to_string()))) {
            continue;
        }
        candidates.push((base, deps));
    }
    if candidates.is_empty() {
        return;
    }
    let from_store = |base: &str| {
        store
            .zip(integrity.get(base))
            .filter(|(st, i)| st.has(i))
            .and_then(|(st, i)| st.path_for(i).ok())
            .and_then(|d| fs::read(d.join("package.json")).ok())
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    };
    let mut manifests: Vec<(&str, &BTreeSet<String>, Option<Value>)> = candidates.iter().map(|(base, deps)| (*base, *deps, from_store(base))).collect();
    let names: BTreeSet<String> = manifests.iter().filter(|(_, _, m)| m.is_none()).filter_map(|(base, _, _)| parse_node_id(base).map(|(n, _)| n)).collect();
    let mut failed = 0;
    if !names.is_empty() {
        let dl = Downloader::new();
        let fetched: HashMap<String, Value> = match rayon::ThreadPoolBuilder::new().num_threads(regs.network().metadata_concurrency()).build() {
            Ok(pool) => pool.install(|| names.par_iter().filter_map(|n| dl.metadata_tries(regs, n, false, 2, std::time::Duration::from_secs(30)).ok().map(|m| (n.clone(), m))).collect()),
            Err(_) => HashMap::new(),
        };
        failed = names.len() - fetched.len();
        for (base, _, m) in manifests.iter_mut().filter(|(_, _, m)| m.is_none()) {
            if let Some((n, v)) = parse_node_id(base) {
                *m = fetched.get(&n).map(|meta| meta["versions"][&v].clone()).filter(|m| m.is_object());
            }
        }
    }
    for (base, deps, m) in &manifests {
        if let Some(m) = m {
            aliases_from_manifest(base, deps, m, aliases);
        }
    }
    crate::progress::log(&format!(
        "install: npm aliases: {} packages depend on two versions of one name, {} manifests from the registry ({} failed) in {} ms",
        candidates.len(),
        names.len(),
        failed,
        t0.elapsed().as_millis()
    ));
}

/// The npm aliases `manifest` declares, for the dependencies of `base` among `deps`: (base, dependency) → alias. A
/// dependency on the target under its own name too keeps that one (the alias takes the version its range allows that
/// the other's doesn't).
fn aliases_from_manifest(base: &str, deps: &BTreeSet<String>, manifest: &Value, aliases: &mut HashMap<(String, String), String>) {
    for key in ["dependencies", "optionalDependencies"] {
        for (alias, spec) in manifest[key].as_object().into_iter().flatten() {
            let Some(target_spec) = spec.as_str().and_then(|s| s.trim().strip_prefix("npm:")) else { continue };
            // the version separator is the last `@` past a scope's leading one
            let (target, alias_range) = match target_spec.get(1..).and_then(|r| r.rfind('@')) {
                Some(at) => (&target_spec[..at + 1], &target_spec[at + 2..]),
                None => (target_spec, "*"),
            };
            if target == alias {
                continue;
            }
            let own_range = manifest["dependencies"][target].as_str().or_else(|| manifest["optionalDependencies"][target].as_str());
            let fits = |r: &str, v: &str| range::Range::parse(r).zip(crate::semver::Semver::parse(v)).is_some_and(|(r, v)| r.satisfies(&v));
            let candidates: Vec<&String> = deps.iter().filter(|d| parse_node_id(d).is_some_and(|(dn, _)| dn == target)).collect();
            let pick = candidates.iter().find(|d| {
                let v = parse_node_id(peers::split_node_id(d).0).map(|(_, v)| v).unwrap_or_default();
                fits(alias_range, &v) && own_range.is_none_or(|own| !fits(own, &v))
            });
            // (declared under its own name too, with one copy satisfying both: the plain name keeps it)
            let pick = match (pick, own_range) {
                (Some(p), _) => Some(*p),
                (None, None) if candidates.len() == 1 => Some(candidates[0]),
                _ => None,
            };
            if let Some(d) = pick {
                aliases.entry((base.to_string(), peers::split_node_id(d).0.to_string())).or_insert_with(|| alias.clone());
            }
        }
    }
}

/// A package's non-optional peers (name, range).
fn required_peers(meta: &Value) -> Vec<(String, String)> {
    meta["peerDependencies"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(n, _)| meta["peerDependenciesMeta"][n.as_str()]["optional"].as_bool() != Some(true))
        .filter_map(|(n, r)| r.as_str().map(|r| (n.clone(), range::peer_range(r))))
        .collect()
}

/// The packages (name, version) the plan names as some package's dependency that nothing describes: no edges of their
/// own (a stored graph's, a bit.lock entry's) and no stored graph entry with an integrity (a package
/// without dependencies). Workspace components are linked, never installed: not these.
/// The recorded packages (bit.lock's `resolved` entries) whose manifest - the package's package.json in the store -
/// declares a dependency the entry doesn't record: a registry dependency (not a git / file / link spec), neither
/// optional nor bundled. Packages not in the store aren't judged.
fn entries_missing_dependencies(cache_pkgs: &BTreeMap<String, Value>, manifests: &PlanManifests, decided: &dyn Fn(&str) -> bool) -> Vec<String> {
    manifests.preload(cache_pkgs.values().filter_map(|e| e["integrity"].as_str()));
    let mut out = Vec::new();
    for (id, entry) in cache_pkgs {
        let Some(manifest) = entry["integrity"].as_str().and_then(|i| manifests.known(i)) else { continue };
        if missing_dependencies(&manifest, entry).iter().any(|name| !decided(name)) {
            out.push(id.clone());
        }
    }
    out
}

/// The recorded packages (bit.lock's `resolved` entries) not in the store yet, fetched into it side by side (registry
/// packages built for this platform; a tarball URL's or a git repository's are left to the install). One that can't be
/// fetched is the fetch step's to report: left unjudged here.
fn fetch_locked_into_store(regs: &Registries, store: &Store, cache_pkgs: &BTreeMap<String, Value>, accept_registry_integrity: bool) {
    // (looked up in the store side by side: a stat per bit.lock entry, thousands of them)
    let wanted: Vec<(String, String, &str)> = cache_pkgs
        .par_iter()
        .filter(|(_, p)| platform_supported(p))
        .filter_map(|(id, p)| {
            let (name, version) = parse_node_id(peers::split_node_id(id).0)?;
            let i = p["integrity"].as_str()?;
            (!remote::is_remote_version(&version) && !store.has(i)).then_some((name, version, i))
        })
        .collect();
    if wanted.is_empty() {
        return;
    }
    let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(regs.network().tarball_concurrency()).build() else { return };
    crate::progress::phase("downloading packages", wanted.len());
    let downloader = Downloader::new();
    let t = Instant::now();
    pool.install(|| {
        wanted.par_iter().for_each(|(name, version, i)| {
            let _ = downloader.fetch_into_store(regs, store, name, version, i, accept_registry_integrity);
            crate::progress::tick();
        })
    });
    crate::progress::log(&format!("install: {} bit.lock packages fetched to read their manifests in {} ms", wanted.len(), t.elapsed().as_millis()));
}

/// The dependencies `manifest` declares that a bit.lock `entry` (its `deps`, by name or `aliases`) doesn't record.
fn missing_dependencies(manifest: &Value, entry: &Value) -> Vec<String> {
    let aliases = &entry["aliases"];
    let recorded: HashSet<String> = entry["deps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str())
        .filter_map(|d| aliases[d].as_str().map(String::from).or_else(|| parse_node_id(peers::split_node_id(d).0).map(|(n, _)| n)))
        .collect();
    let bundled: HashSet<&str> = ["bundleDependencies", "bundledDependencies"].iter().flat_map(|k| manifest[*k].as_array().into_iter().flatten().filter_map(|v| v.as_str())).collect();
    manifest["dependencies"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, range)| {
            let range = range.as_str().unwrap_or("*");
            let registry = !(range.contains(':') && !range.starts_with("npm:")) && !range.contains('/') && !range.starts_with("git") && !range.starts_with("http");
            registry && !recorded.contains(name.as_str()) && !bundled.contains(name.as_str()) && manifest["optionalDependencies"][name.as_str()].is_null()
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Packages' manifests, read from the store once each for the whole install pass - the bit.lock entries' check and the
/// plan's heal and invariant check read the same thousands of them (None: not in the store - a plan-only or
/// lockfile-only install, which fetches nothing).
struct PlanManifests {
    store: Option<Store>,
    read: std::sync::Mutex<HashMap<String, Option<std::sync::Arc<Value>>>>,
}

impl PlanManifests {
    fn new(store: Option<Store>) -> Self {
        Self { store, read: Default::default() }
    }

    fn read_one(store: &Store, integrity: &str) -> Option<std::sync::Arc<Value>> {
        let dir = store.path_for(integrity).ok().filter(|d| d.join(".complete").exists())?;
        fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(std::sync::Arc::new)
    }

    /// The manifests of `integrities` not read yet, read side by side (one at a time, thousands of them took seconds).
    /// Only those found are kept: one not in the store yet can be fetched by a later step, and is looked up again then.
    fn preload<'a>(&self, integrities: impl IntoIterator<Item = &'a str>) {
        let Some(store) = self.store.as_ref() else { return };
        let todo: HashSet<&str> = {
            let read = self.read.lock().unwrap();
            integrities.into_iter().filter(|i| !read.contains_key(*i)).collect()
        };
        let found: Vec<(String, std::sync::Arc<Value>)> = todo.into_par_iter().filter_map(|i| Some((i.to_string(), Self::read_one(store, i)?))).collect();
        self.read.lock().unwrap().extend(found.into_iter().map(|(i, m)| (i, Some(m))));
    }

    /// A manifest read elsewhere (the registry's metadata).
    fn add(&self, integrity: String, manifest: Value) {
        self.read.lock().unwrap().insert(integrity, Some(std::sync::Arc::new(manifest)));
    }

    fn has(&self, integrity: &str) -> bool {
        self.known(integrity).is_some()
    }

    /// The manifest as read so far (by [`PlanManifests::preload`] or [`PlanManifests::get`]), without reading it.
    fn known(&self, integrity: &str) -> Option<std::sync::Arc<Value>> {
        self.read.lock().unwrap().get(integrity).cloned().flatten()
    }

    fn get(&self, integrity: &str) -> Option<std::sync::Arc<Value>> {
        if let Some(m) = self.read.lock().unwrap().get(integrity) {
            return m.clone();
        }
        let m = self.store.as_ref().and_then(|st| Self::read_one(st, integrity));
        self.read.lock().unwrap().insert(integrity.to_string(), m.clone());
        m
    }
}

/// Whether a package's bit.lock entry (or what this install resolved for it) says all there is to judge it by, so its
/// manifest isn't needed: its dependencies were resolved from the manifest's ranges, and its peers are the manifest's -
/// the same as `planned`, the peer ranges the plan has for it, unless a stored graph recorded other ones.
fn described_by_lock(entry: Option<&Value>, planned: Option<&Vec<(String, String)>>) -> bool {
    let Some(entry) = entry.filter(|e| e["peers"].is_object()) else { return false };
    let own: BTreeSet<(String, String)> = required_peers(&json!({ "peerDependencies": entry["peers"], "peerDependenciesMeta": optional_meta(entry) })).into_iter().collect();
    planned.into_iter().flatten().cloned().collect::<BTreeSet<_>>() == own
}

/// The manifests of `wanted` (name, version, integrity) from the registry's abbreviated metadata, one request per package
/// name, added to `manifests`: dependencies and peers are all a plan that installs nothing reads. Returns the ones the
/// metadata doesn't answer for - no such version, or another integrity than the one recorded - to read from their
/// tarball. One whose registry gave no answer isn't asked for again: it's left unjudged.
fn manifests_from_metadata(regs: &Registries, downloader: &Downloader, wanted: BTreeSet<(String, String, String)>, manifests: &PlanManifests) -> Result<BTreeSet<(String, String, String)>> {
    let mut by_name: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (name, version, i) in wanted {
        by_name.entry(name).or_default().push((version, i));
    }
    if by_name.is_empty() {
        return Ok(BTreeSet::new());
    }
    crate::progress::phase("reading packages' metadata", by_name.len());
    let t0 = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(regs.network().metadata_concurrency()).build()?;
    let names = by_name.len();
    let unanswered: BTreeSet<(String, String, String)> = pool.install(|| {
        by_name
            .into_par_iter()
            .flat_map_iter(|(name, versions)| {
                let meta = downloader.metadata_tries(regs, &name, false, 3, std::time::Duration::from_secs(60));
                crate::progress::tick();
                let left: Vec<(String, String, String)> = match meta {
                    Err(e) if !registry::definitive(&format!("{e:#}")) => Vec::new(),
                    Err(_) => versions.into_iter().map(|(v, i)| (name.clone(), v, i)).collect(),
                    Ok(meta) => versions
                        .into_iter()
                        .filter_map(|(v, i)| match manifest_in_metadata(&meta, &v, &i) {
                            Some(m) => {
                                manifests.add(i, m);
                                None
                            }
                            None => Some((name.clone(), v, i)),
                        })
                        .collect(),
                };
                left
            })
            .collect()
    });
    crate::progress::log(&format!("install: {names} packages' metadata read, {} versions left to their tarballs, in {} ms", unanswered.len(), t0.elapsed().as_millis()));
    Ok(unanswered)
}

/// What the metadata `meta` says of `version`'s manifest, when it's the tarball recorded (`integrity`).
fn manifest_in_metadata(meta: &Value, version: &str, integrity: &str) -> Option<Value> {
    let m = &meta["versions"][package_version(version).as_ref()];
    // (an old graph's or lock's sha1 is the metadata's `shasum`, also when the registry has a sha512 for it now)
    if m["dist"]["integrity"].as_str() != Some(integrity) && resolve::shasum_integrity(&m["dist"]).as_deref() != Some(integrity) {
        return None;
    }
    let mut out = serde_json::Map::new();
    for k in ["name", "version", "dependencies", "optionalDependencies", "peerDependencies", "peerDependenciesMeta", "bundleDependencies", "bundledDependencies"] {
        if !m[k].is_null() {
            out.insert(k.to_string(), m[k].clone());
        }
    }
    Some(Value::Object(out))
}

/// What the stored graphs record each package version (`name@version`) depending on: the neighbours of its node with
/// the most of them (a version's peer variants share their other dependencies).
fn recorded_graph_deps(graphs: &[(ComponentId, Value)]) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for (_, g) in graphs {
        // (not a workspace component as the graph injected it - `component: {name, scope}`, no resolution: what it
        // depended on in the workspace that snapped it, dev packages included, isn't what its published package declares)
        let injected = |id: &str| [id, peers::split_node_id(id).0].iter().any(|k| g["packages"][*k]["component"].is_object());
        for e in g["edges"].as_array().into_iter().flatten() {
            let Some(id) = e["id"].as_str().filter(|id| *id != "." && !injected(id)) else { continue };
            let nbs: Vec<String> = e["neighbours"].as_array().into_iter().flatten().filter_map(|n| n["id"].as_str().map(String::from)).collect();
            let entry = out.entry(peers::split_node_id(id).0.to_string()).or_default();
            if nbs.len() > entry.len() {
                *entry = nbs;
            }
        }
    }
    out
}

/// The dependencies a manifest declares that aren't among `linked` (link names), as (name, range): registry ranges
/// only (not an npm alias, a tarball, git, `file:`/`link:`/`workspace:`), neither optional nor bundled nor a peer.
fn undeclared_links(manifest: &Value, linked: &HashSet<String>) -> Vec<(String, String)> {
    let bundled: HashSet<&str> = ["bundleDependencies", "bundledDependencies"].iter().flat_map(|k| manifest[*k].as_array().into_iter().flatten().filter_map(|v| v.as_str())).collect();
    manifest["dependencies"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, spec)| Some((name, spec.as_str()?)))
        .filter(|(name, spec)| {
            let registry = !spec.contains(':') && !spec.contains('/') && !spec.starts_with("git") && !spec.starts_with("http");
            registry
                && !linked.contains(name.as_str())
                && !bundled.contains(name.as_str())
                && manifest["optionalDependencies"][name.as_str()].is_null()
                && manifest["peerDependencies"][name.as_str()].is_null()
        })
        .map(|(name, spec)| (name.clone(), spec.to_string()))
        .collect()
}

/// Planned packages laid out without a dependency their manifest declares (see `undeclared_links`), other than those
/// `skip` names: `node: name@range` each.
fn unlinked_dependencies(
    nodes: &BTreeSet<String>,
    edges: &BTreeMap<String, BTreeSet<String>>,
    aliases: &HashMap<(String, String), String>,
    integrity: &BTreeMap<String, String>,
    manifests: &PlanManifests,
    skip: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut out = Vec::new();
    for n in nodes {
        let base = peers::split_node_id(n).0;
        let Some(m) = integrity.get(base).and_then(|i| manifests.get(i)) else { continue };
        let linked: HashSet<String> = edges.get(n).into_iter().flatten().filter_map(|d| pnpm_lock::link_name(aliases, n, d)).collect();
        for (name, spec) in undeclared_links(&m, &linked) {
            if !skip(&name) {
                out.push(format!("{n}: {name}@{spec}"));
            }
        }
    }
    out
}

/// A plan that breaks its invariants fails the install (debug builds, `BITX_STRICT_PLAN=1`: the test suite), else
/// it's a warning.
fn strict_plan() -> bool {
    cfg!(debug_assertions) || std::env::var("BITX_STRICT_PLAN").is_ok_and(|v| !v.is_empty() && v != "0")
}

fn undescribed_dependencies(
    edges: &BTreeMap<String, BTreeSet<String>>,
    described: &HashSet<&str>,
    integrity: &BTreeMap<String, String>,
    ws_packages: &HashMap<String, &WsComponent>,
) -> Vec<(String, String)> {
    let recorded: HashSet<&str> = integrity.keys().map(|k| peers::split_node_id(k).0).collect();
    let mut found: BTreeSet<(String, String)> = BTreeSet::new();
    for dep in edges.values().flatten() {
        let base = peers::split_node_id(dep).0;
        if described.contains(base) || recorded.contains(base) {
            continue;
        }
        // (a workspace component's own version, or a snap, is the workspace's copy; another version is the registry's)
        if let Some((name, ver)) = parse_node_id(base).filter(|(n, v)| ws_packages.get(n).is_none_or(|c| !workspace_provides(c, v))) {
            found.insert((name, ver));
        }
    }
    found.into_iter().collect()
}

/// A locked version nothing records the dependencies of, described from what's already here instead of the registry:
/// its manifest from the store (by a known integrity) or from the `.pnpm` node an earlier install laid out, and its
/// dependencies - none when the manifest declares none, else each one it declares, linked next to it in that node (an
/// optional one may be absent). None when they don't say (a dependency missing there, an npm alias): the registry
/// describes it.
fn describe_installed(nm: &Path, store: Option<&Store>, integrity: Option<&str>, name: &str, ver: &str) -> Option<(Value, Vec<String>)> {
    let siblings = nm.join(".pnpm").join(node_dir(&format!("{name}@{ver}"))).join("node_modules");
    let manifest_at = |dir: &Path| fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let manifest = store
        .zip(integrity)
        .filter(|(st, i)| st.has(i))
        .and_then(|(st, i)| st.path_for(i).ok())
        .and_then(|d| manifest_at(&d))
        .or_else(|| manifest_at(&siblings.join(name)))
        .filter(|m| m["name"] == name && m["version"] == ver)?;
    let mut deps = Vec::new();
    for (key, optional) in [("dependencies", false), ("optionalDependencies", true)] {
        for (dep, spec) in manifest[key].as_object().into_iter().flatten() {
            if spec.as_str().is_some_and(|s| s.starts_with("npm:")) {
                return None;
            }
            // (a sibling the declared range doesn't allow isn't its dependency: a workspace component an earlier install
            // linked in its place)
            let allowed = |v: &str| spec.as_str().and_then(range::Range::parse).zip(crate::semver::Semver::parse(v)).is_none_or(|(r, v)| r.satisfies(&v));
            match manifest_at(&siblings.join(dep)).filter(|m| m["name"] == dep.as_str()).and_then(|m| m["version"].as_str().map(String::from)).filter(|v| allowed(v)) {
                Some(v) => deps.push(format!("{dep}@{v}")),
                None if optional => {}
                None => return None,
            }
        }
    }
    deps.sort();
    deps.dedup();
    Some((manifest, deps))
}

/// Whether node `n` (`name@ver`, with its peers) has its package in `.pnpm`, as an earlier install laid it out.
fn installed_node(nm: &Path, n: &str, name: &str, ver: &str) -> bool {
    let pj = nm.join(".pnpm").join(node_dir(n)).join("node_modules").join(name).join("package.json");
    fs::read(pj).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).is_some_and(|m| m["name"] == name && m["version"] == ver)
}

/// Whether a dependency on version `ver` of a workspace component's package is the component itself: its own
/// version, or a snap (`0.0.0-<hash>`, built where it's linked). Another version - a registry package pinning
/// spinner@1.0.213 while the workspace has 6.2.2 - is installed from the registry, as pnpm links a workspace package
/// only when its version satisfies the range (Bit's linkWorkspacePackages).
fn workspace_provides(c: &WsComponent, ver: &str) -> bool {
    // (a component not snapped yet: `0.0.0`, the version its link node gets - aspect_rule_for's workspace aspects)
    ver == c.bitmap_version || (c.bitmap_version.is_empty() && ver == "0.0.0") || ver.strip_prefix("0.0.0-").is_some_and(crate::hash::is_hash) || c.version.as_ref().and_then(|v| v.value["version"].as_str()).is_some_and(|v| v == ver)
}

/// The aspect rule (aspects.rs) for what the install has merged so far: which packages are aspects - workspace
/// components among them -, the version each gets, and the Harmony apps' own pins.
#[allow(clippy::too_many_arguments)]
fn aspect_rule_for(
    ws: &Workspace,
    detector: &aspects::Detector,
    comps: &[WsComponent],
    report: &crate::status::StatusReport,
    edges: &BTreeMap<String, BTreeSet<String>>,
    root_votes: &BTreeMap<String, BTreeMap<String, usize>>,
    integrity: &BTreeMap<String, String>,
    foreign: &HashSet<String>,
    root_deps: &BTreeMap<String, String>,
    exempt: &HashSet<String>,
) -> aspects::Rule {
    // (`"aspectsAsPeers": false`: every dependent gets the version it pins, as legacy installs them)
    if !aspects::enabled(ws.config().ok().flatten().as_ref()) {
        return aspects::Rule::default();
    }
    let status_of = |c: &WsComponent| report.components.iter().find(|st| st.id == c.id);
    let env_of = |c: &WsComponent| status_of(c).and_then(|st| st.issues.env.clone()).or_else(|| c.version.as_ref().and_then(|v| v.env()));
    let mut ws_aspects: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut app_types: BTreeSet<String> = BTreeSet::new();
    for c in comps {
        let dir = ws.root.join(&c.root_dir);
        app_types.extend(aspects::workspace_app_types(&dir));
        if !aspects::workspace_component_is_aspect(&dir, env_of(c).as_deref()) {
            continue;
        }
        // the node id linked to the component (one no registry version is: never laid out from the store), and the
        // version a range is checked against (a snap's package version is 0.0.0-<hash>; a new component's 0.0.0)
        let at = if c.bitmap_version.is_empty() { "0.0.0" } else { c.bitmap_version.as_str() };
        let version = if crate::hash::is_hash(at) { format!("0.0.0-{at}") } else { at.to_string() };
        ws_aspects.insert(c.package_name.clone(), (format!("{}@{at}", c.package_name), version));
    }
    let declared_by = |c: &WsComponent| -> Vec<(String, String)> {
        let Some(st) = status_of(c) else { return vec![] };
        let packages = st.issues.ordered.packages.iter().filter(|p| p.lifecycle != "peer" && !p.version.is_empty()).map(|p| (p.name.clone(), p.version.clone()));
        let components = st.issues.ordered.components.iter().filter(|d| d.peer_range.is_none() && !d.version.is_empty()).map(|d| {
            let version = if crate::hash::is_hash(&d.version) { format!("0.0.0-{}", d.version) } else { d.version.clone() };
            (d.package_name.clone(), version)
        });
        packages.chain(components).collect()
    };
    // (packages not laid out here - other platforms' - are never read)
    let edges_here: BTreeMap<String, BTreeSet<String>> =
        edges.iter().filter(|(id, _)| !foreign.contains(peers::split_node_id(id).0)).map(|(id, d)| (id.clone(), d.iter().filter(|d| !foreign.contains(peers::split_node_id(d).0)).cloned().collect())).collect();
    let mut inputs = aspects::Inputs { edges: &edges_here, root_votes, integrity, ws_aspects: &ws_aspects, exempt, policy: root_deps, apps: &[] };
    let rule = aspects::plan(detector, &inputs);
    // Harmony apps, once the aspects read have said which application types they register
    app_types.extend(detector.app_types());
    let apps: Vec<(ComponentId, Vec<(String, String)>)> =
        comps.iter().filter(|c| aspects::is_harmony_app(&ws.root.join(&c.root_dir), &app_types)).map(|c| (c.id.clone(), declared_by(c))).collect();
    if apps.is_empty() {
        return rule;
    }
    inputs.apps = &apps;
    aspects::plan(detector, &inputs)
}

/// A locked package's record (a bit.lock `resolved` entry) into the install's state.
#[allow(clippy::too_many_arguments)]
fn adopt_locked(
    id: &str,
    p: &Value,
    integrity: &mut BTreeMap<String, String>,
    bins: &mut HashMap<String, bool>,
    foreign: &mut HashSet<String>,
    edges: &mut BTreeMap<String, BTreeSet<String>>,
    aliases: &mut HashMap<(String, String), String>,
    peer_ranges: &mut HashMap<String, Vec<(String, String)>>,
    recorded_peers: &mut HashMap<String, HashSet<String>>,
) {
    let id = id.to_string();
    if let Some(m) = p["peers"].as_object() {
        recorded_peers.entry(id.clone()).or_default().extend(m.keys().cloned());
        let meta = json!({ "peerDependencies": p["peers"], "peerDependenciesMeta": optional_meta(p) });
        let peers_of = required_peers(&meta);
        if !peers_of.is_empty() {
            peer_ranges.entry(id.clone()).or_insert(peers_of);
        }
    }
    if let Some(i) = p["integrity"].as_str() {
        integrity.insert(id.clone(), i.to_string());
    }
    if p["hasBin"].as_bool() == Some(true) {
        bins.insert(id.clone(), true);
    }
    if !platform_supported(p) {
        foreign.insert(id.clone());
    }
    edges.entry(id.clone()).or_default().extend(p["deps"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(String::from)));
    for (target, alias) in p["aliases"].as_object().into_iter().flatten() {
        if let Some(a) = alias.as_str() {
            aliases.insert((id.clone(), target.clone()), a.to_string());
        }
    }
}

/// `node_modules/.bitx-install.lock` (the owner's pid) for the length of an install. Another live install
/// is waited for; a lock left by a process that died is taken over.
/// Creating and removing it changes node_modules' own mtime, and Bit drops its whole dependencies cache
/// (`.bit/cache/components/deps`) when node_modules is newer than the cache's oldest entry. A `bitx run` after an
/// install that changed nothing then recomputed the dependencies of every component it loaded: minutes, not seconds,
/// in a workspace of hundreds. So an install that leaves node_modules as it was ([`InstallLock::node_modules_unchanged`])
/// gives node_modules its mtime back.
struct InstallLock {
    path: PathBuf,
    mtime: NodeModulesMtime,
    unchanged: bool,
}

impl InstallLock {
    fn acquire(nm: &Path) -> Result<Self> {
        fs::create_dir_all(nm)?;
        let path = nm.join(".bitx-install.lock");
        let started = Instant::now();
        let mut said = false;
        // (the wait in the log: the holder, every 30 s)
        let mut waiter: Option<crate::diag::lock::Waiter> = None;
        loop {
            // (as it is once the install this one waited for is done)
            let mtime = NodeModulesMtime::capture(nm);
            match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    use std::io::Write;
                    let _ = write!(f, "{}", std::process::id());
                    if let Some(w) = waiter {
                        w.acquired();
                    }
                    return Ok(Self { path, mtime, unchanged: false });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let owner: Option<u32> = fs::read_to_string(&path).ok().and_then(|s| s.trim().parse().ok());
                    let alive = owner.is_some_and(process_alive);
                    let old = fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() > 30 * 60);
                    if !alive || old {
                        // the install that held it is gone
                        let _ = fs::remove_file(&path);
                        continue;
                    }
                    if !said {
                        eprintln!("bitx: waiting for another {BIT} install in this workspace (pid {})…", owner.unwrap_or(0));
                        said = true;
                    }
                    waiter.get_or_insert_with(|| crate::diag::lock::Waiter::new("the workspace's install lock", &path)).waiting(owner);
                    if started.elapsed().as_secs() > 15 * 60 {
                        if let Some(w) = waiter.take() {
                            w.gave_up("15 minutes");
                        }
                        return Err(anyhow::anyhow!("another {BIT} install (pid {}) has held this workspace for 15 minutes", owner.unwrap_or(0)));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

impl InstallLock {
    /// This install left node_modules as it was: its mtime is given back once the lock is removed.
    fn node_modules_unchanged(&mut self) {
        self.unchanged = true;
    }
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        if self.unchanged {
            self.mtime.restore();
        }
    }
}

/// node_modules' own mtime and entries, to give the mtime back after bitx's own bookkeeping in it (a lock file
/// created and removed) when nothing else changed: Bit compares it with its dependencies cache ([`InstallLock`]).
pub(crate) struct NodeModulesMtime {
    dir: PathBuf,
    taken: Option<(std::time::SystemTime, std::collections::BTreeSet<std::ffi::OsString>)>,
}

impl NodeModulesMtime {
    pub(crate) fn capture(dir: &Path) -> Self {
        let taken = fs::metadata(dir).and_then(|m| m.modified()).ok().zip(Self::entries(dir));
        Self { dir: dir.to_path_buf(), taken }
    }

    fn entries(dir: &Path) -> Option<std::collections::BTreeSet<std::ffi::OsString>> {
        Some(fs::read_dir(dir).ok()?.filter_map(|e| e.ok().map(|e| e.file_name())).collect())
    }

    /// The mtime as captured, when node_modules has the same entries as then (something else that added or removed
    /// one keeps the mtime it gave it).
    pub(crate) fn restore(&self) {
        let Some((mtime, entries)) = &self.taken else { return };
        if Self::entries(&self.dir).as_ref() != Some(entries) || fs::metadata(&self.dir).and_then(|m| m.modified()).ok() == Some(*mtime) {
            return;
        }
        if let Err(e) = crate::platform::set_dir_mtime(&self.dir, *mtime) {
            crate::progress::log(&format!("install: node_modules' mtime not restored: {e}"));
        }
    }
}

#[cfg(unix)]
pub(crate) fn process_alive(pid: u32) -> bool {
    // signal 0: only checks that the process exists (EPERM: it exists, owned by someone else)
    unsafe { libc::kill(pid as i32, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}

#[cfg(windows)]
pub(crate) fn process_alive(pid: u32) -> bool {
    // a handle to it, and its exit code still STILL_ACTIVE; one it may not open (access denied) exists
    use std::ffi::c_void;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    const ERROR_ACCESS_DENIED: i32 = 5;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return std::io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED);
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        !ok || code == STILL_ACTIVE
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn process_alive(_pid: u32) -> bool {
    // no cheap check: a lock is held until it's 30 minutes old
    true
}

/// Remove broken symlinks at node_modules' top level and in its @scope dirs.
fn remove_dangling_links(nm: &Path) -> Result<usize> {
    let Ok(rd) = fs::read_dir(nm) else { return Ok(0) };
    let mut entries: Vec<PathBuf> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if name.starts_with('@') {
            entries.extend(fs::read_dir(e.path()).into_iter().flatten().flatten().map(|x| x.path()));
        } else {
            entries.push(e.path());
        }
    }
    // (checked side by side: two stats each, a root's thousands of links)
    let dangling: Vec<PathBuf> = entries.into_par_iter().filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) && fs::metadata(p).is_err()).collect();
    for p in &dangling {
        crate::platform::remove_symlink(p)?;
    }
    Ok(dangling.len())
}

/// A `.pnpm` node's `node_modules`: the dependency links whose names `wanted` doesn't have go (the package's own
/// directory is a real one, never a link).
fn remove_unplanned_links(base: &Path, wanted: &HashSet<String>) {
    let Ok(rd) = fs::read_dir(base) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let entries: Vec<(String, PathBuf)> = if name.starts_with('@') {
            fs::read_dir(e.path()).map(|r| r.flatten().map(|x| (format!("{name}/{}", x.file_name().to_string_lossy()), x.path())).collect()).unwrap_or_default()
        } else {
            vec![(name, e.path())]
        };
        for (link, p) in entries {
            if !wanted.contains(&link) && fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
                crate::platform::remove_link(&p);
            }
        }
    }
}

/// Whether `p` is a link into the virtual store `store` (`node_modules/.pnpm`).
fn links_into(p: &Path, store: &Path) -> bool {
    let Ok(target) = fs::read_link(p) else { return false };
    let at = if target.is_absolute() { target } else { p.parent().unwrap_or(p).join(target) };
    crate::build_store::normalize(&at).starts_with(store)
}

/// The root's links into the virtual store (`node_modules/.pnpm`) whose names the plan doesn't link at the root go:
/// an older install's (another version's plan, pnpm's public hoist), which every tool resolving from the root still
/// finds - a stale `@types/*` there becomes an implicit type library of every compile. Only such links, the kind the
/// root-link pass makes: never a directory, Bit's runtime links or a link elsewhere (`npm link`).
fn remove_unplanned_root_links(nm: &Path, planned: &BTreeSet<&str>) {
    let store = nm.join(".pnpm");
    for (name, p) in top_level_entries(nm) {
        let Ok(target) = fs::read_link(&p) else { continue };
        let at = if target.is_absolute() { target } else { p.parent().unwrap_or(nm).join(target) };
        if !planned.contains(name.as_str()) && crate::build_store::normalize(&at).starts_with(&store) {
            crate::platform::remove_link(&p);
        }
    }
}

/// The root's copy of a version is the only one (pnpm's dedupePeerDependents): another node of that version - webpack
/// 5.108.4 recorded with other optional peers (esbuild, postcss), another directory, another module instance - goes to
/// the root's, in the edges and in the root votes.
fn dedupe_to_root_copies(
    edges: &mut BTreeMap<String, BTreeSet<String>>,
    root_votes: &mut BTreeMap<String, BTreeMap<String, usize>>,
    peer_ranges: &HashMap<String, Vec<(String, String)>>,
    exception_ids: &HashSet<String>,
) {
    let mut same: HashMap<String, String> = HashMap::new();
    let mut ids: BTreeSet<&String> = edges.keys().collect();
    ids.extend(edges.values().flatten());
    // (only when the root's copy has peers the package accepts: @rspack/dev-server@2.2.0 wants
    // "@rspack/core": "^2.0.0", so the root's copy resolved with core 1.7.11 isn't its copy)
    let peers_fit = |root: &str| -> bool {
        let (base, groups) = peers::split_node_id(root);
        let Some(ranges) = peer_ranges.get(base) else { return true };
        groups.iter().all(|g| {
            let Some((name, ver)) = parse_node_id(g) else { return true };
            match (ranges.iter().find(|(q, _)| *q == name), crate::semver::Semver::parse(&ver)) {
                (Some((_, range)), Some(v)) => range::Range::parse(range).is_none_or(|r| r.satisfies(&v)),
                _ => true,
            }
        })
    };
    for id in ids {
        let Some((name, _)) = parse_node_id(id) else { continue };
        let Some(root) = root_votes.get(&name).and_then(top_vote).map(|(id, _)| id.clone()) else { continue };
        if *id != root && peers::split_node_id(id).0 == peers::split_node_id(&root).0 && !exception_ids.contains(id) && peers_fit(&root) {
            same.insert(id.clone(), root);
        }
    }
    if !same.is_empty() {
        edges.retain(|id, _| !same.contains_key(id));
        for (id, deps) in edges.iter_mut() {
            let moved: Vec<String> = deps.iter().filter(|d| same.contains_key(*d)).cloned().collect();
            for d in moved {
                deps.remove(&d);
                if same[&d] != *id {
                    deps.insert(same[&d].clone());
                }
            }
        }
        // ...and a root candidate that was such a copy votes for the root's: left as is, it names a node the plan
        // no longer has (laid out as an empty package directory: vitest-tester without its dependencies)
        for votes in root_votes.values_mut() {
            let moved: Vec<(String, usize)> = votes.iter().filter(|(id, _)| same.contains_key(*id)).map(|(id, n)| (id.clone(), *n)).collect();
            for (id, n) in moved {
                votes.remove(&id);
                *votes.entry(same[&id].clone()).or_default() += n;
            }
        }
    }
}

/// A component's own version of a package (`target`, one the root's link isn't), linked under `name` where both its
/// sides resolve it: its package's `node_modules` (the compiled files in `node_modules/<pkg>`) and its dir's (its
/// source files: editors, type checks, the build's capsules) - as pnpm links a component importer's dependencies into
/// `<rootDir>/node_modules`. Something there that isn't a link (a package installed into the dir by hand) stays; in
/// the hoisted layout the version is a real copy there, recorded (OWN_COPIES) so a later install removes only its own.
/// Whether the dir's link changed (what the component's status reads from there).
/// How a component's own version is laid out: linked into the virtual store (isolated), or - nodeLinker "hoisted",
/// which has none - a real copy in the component's node_modules, as npm and Yarn nest a version other than the root's
pub(crate) enum OwnLayout<'a> {
    /// (the virtual store, and the links this install planned - recorded for the fast path, see [`relink_planned`])
    Isolated(&'a Path, &'a PlannedLinks),
    /// (the copies this install placed, with their versions: a recorded one it didn't place again is a stale one; the
    /// record an earlier install left - what's bitx's to replace; the paths left alone, as they aren't bitx's)
    Hoisted(&'a Store, &'a BTreeMap<(String, String), String>, &'a std::sync::Mutex<BTreeMap<PathBuf, String>>, &'a BTreeMap<String, String>, &'a std::sync::Mutex<Vec<String>>),
}

fn link_own_version(ws_root: &Path, nm: &Path, forced_harmony: bool, c: &WsComponent, name: &str, node: &str, layout: &OwnLayout) -> Result<bool> {
    if is_root_dir(c) {
        return Ok(false);
    }
    let dir = ws_root.join(&c.root_dir);
    let at = dir.join("node_modules").join(name);
    let target = match layout {
        OwnLayout::Isolated(pnpm, _) => pnpm.join(node_dir(node)).join("node_modules").join(name),
        OwnLayout::Hoisted(store, versions, placed, recorded, kept) => {
            // (the component's own folder holds the copy; its linked package points at it)
            if !dir.is_dir() || bit_owns_root(name, forced_harmony) {
                return Ok(false);
            }
            let Some((real, ver)) = parse_node_id(node.split('(').next().unwrap_or(node)) else { return Ok(false) };
            let rel = at.strip_prefix(ws_root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            // only what's bitx's is replaced, as the isolated layout leaves what isn't a link alone: nothing reached
            // through a symlink (the component's folder, its node_modules, an @scope folder - linked elsewhere, maybe
            // outside the workspace), and no package there that bitx didn't place (by hand: kept; at this version
            // already: kept as it is, and not recorded as bitx's)
            let mut through_link = false;
            let mut p = ws_root.to_path_buf();
            for part in rel.split('/').take(rel.split('/').count().saturating_sub(1)) {
                p.push(part);
                through_link |= fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink());
            }
            let ours = match fs::symlink_metadata(&at) {
                Err(_) => true,
                // a link an earlier (isolated) install made into the virtual store
                Ok(m) if m.file_type().is_symlink() => fs::read_link(&at)
                    .map(|t| if t.is_absolute() { t } else { at.parent().unwrap_or(&at).join(t) })
                    .is_ok_and(|t| crate::build_store::normalize(&t).starts_with(nm.join(".pnpm"))),
                Ok(m) if m.is_dir() => {
                    let have = installed_version_at(&at);
                    if have.as_deref() == Some(ver.as_str()) && recorded.get(&rel) != Some(&ver) {
                        return Ok(false);
                    }
                    recorded.get(&rel).is_some_and(|v| have.as_ref() == Some(v))
                }
                Ok(_) => false,
            };
            if through_link || !ours {
                kept.lock().unwrap().push(format!("{rel}: {} - {}'s own {real}@{ver} isn't installed there", if through_link { "reached through a symlink" } else { "not placed by bitx" }, c.package_name));
                return Ok(false);
            }
            let before = installed_version_at(&at);
            hoisted::place(store, versions, &real, &ver, &at)?;
            placed.lock().unwrap().insert(at.clone(), ver.clone());
            symlink_relative(&at, &nm.join(&c.package_name).join("node_modules").join(name))?;
            link_bins(&dir.join("node_modules"), name)?;
            return Ok(installed_version_at(&at) != before);
        }
    };
    let target = target.as_path();
    let in_package = nm.join(&c.package_name).join("node_modules").join(name);
    symlink_relative(target, &in_package)?;
    let planned = match layout {
        OwnLayout::Isolated(_, planned) => Some(*planned),
        OwnLayout::Hoisted(..) => None,
    };
    if let Some(p) = planned {
        p.lock().unwrap().insert(in_package, target.to_path_buf());
    }
    let not_a_link = fs::symlink_metadata(&at).is_ok_and(|m| !m.file_type().is_symlink());
    // (Bit's own harmony and legacy stay the root's: legacy never installs them for a component)
    if !dir.is_dir() || not_a_link || bit_owns_root(name, forced_harmony) {
        if let Some(p) = planned {
            p.lock().unwrap().remove(&at);
        }
        return Ok(false);
    }
    let before = fs::read_link(&at).ok();
    symlink_relative(target, &at)?;
    if let Some(p) = planned {
        p.lock().unwrap().insert(at.clone(), target.to_path_buf());
    }
    // its commands too, in the dir's `node_modules/.bin`: a package script there runs its own version's (`next build`
    // in a package pinning next 15 runs 15), where it would otherwise find the root's on PATH - as pnpm links an
    // importer's bins
    link_bins(&dir.join("node_modules"), name)?;
    Ok(fs::read_link(&at).ok() != before)
}

/// A `node_modules/.bin`'s commands whose script is gone: a dangling link (Unix), or a shim whose script isn't
/// there (Windows: `<cmd>`, `<cmd>.cmd`, `<cmd>.ps1`).
fn remove_dangling_bins(bin_dir: &Path) {
    let Ok(rd) = fs::read_dir(bin_dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let is_link = fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink());
        if is_link && fs::metadata(&p).is_err() {
            crate::platform::remove_link(&p);
            continue;
        }
        // a shim: `exec node "$(dirname "$0")/<script>" "$@"`
        if is_link || p.extension().is_some() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&p) else { continue };
        let Some(rel) = text.split("$(dirname \"$0\")/").nth(1).and_then(|r| r.split('"').next()) else { continue };
        if !text.starts_with("#!/bin/sh\nexec node ") || bin_dir.join(rel).exists() {
            continue;
        }
        for f in [p.clone(), p.with_extension("cmd"), p.with_extension("ps1")] {
            let _ = fs::remove_file(f);
        }
    }
    // (left empty: gone too)
    let _ = fs::remove_dir(bin_dir);
}

/// node_modules' record of the copies of components' own versions the hoisted layout placed (workspace-relative paths:
/// `packages/a/node_modules/depish`)
const OWN_COPIES: &str = ".bitx-own-copies.json";

/// path → the version placed there (anything else in the file: nothing recorded)
fn read_own_copies(nm: &Path) -> BTreeMap<String, String> {
    fs::read(nm.join(OWN_COPIES)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_own_copies(nm: &Path, copies: &BTreeMap<String, String>) -> Result<()> {
    let path = nm.join(OWN_COPIES);
    if copies.is_empty() {
        let _ = fs::remove_file(path);
        return Ok(());
    }
    fs::write(path, serde_json::to_string_pretty(copies)?)?;
    Ok(())
}

/// A recorded copy removed (`rel`: workspace-relative, `<component dir>/node_modules/<name>`), only when all of it
/// holds: its component folder is a current component's (`dirs`, never the workspace root - a record naming another
/// folder, a deleted component's now kept by hand, is ignored); every part is a plain name (no `..`, root or drive,
/// on any platform); no part of the path is a symlink (nothing outside the workspace is reached through one); it's a
/// real package directory still at the version placed there.
fn remove_own_copy(ws_root: &Path, dirs: &BTreeSet<String>, rel: &str, version: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    let Some(nm_at) = parts.iter().position(|p| *p == "node_modules") else { return false };
    let name_parts = parts.len() - nm_at - 1;
    let scoped = name_parts == 2 && parts[nm_at + 1].starts_with('@');
    if nm_at == 0 || !(name_parts == 1 || scoped) || !dirs.contains(&parts[..nm_at].join("/")) {
        return false;
    }
    let plain = |p: &str| {
        let mut c = Path::new(p).components();
        matches!((c.next(), c.next()), (Some(std::path::Component::Normal(n)), None) if n == std::ffi::OsStr::new(p)) && !p.contains(['\\', ':'])
    };
    // (and named exactly as on disk: Windows drops a trailing dot or space, and a case-insensitive file system takes
    // another case for the same entry)
    if !parts.iter().all(|p| plain(p) && !p.ends_with(['.', ' '])) {
        return false;
    }
    let mut at = ws_root.to_path_buf();
    for part in &parts {
        let listed = fs::read_dir(&at).into_iter().flatten().flatten().any(|e| e.file_name() == std::ffi::OsStr::new(part));
        if !listed {
            return false;
        }
        at.push(part);
        if fs::symlink_metadata(&at).map_or(true, |m| m.file_type().is_symlink()) {
            return false;
        }
    }
    fs::symlink_metadata(&at).is_ok_and(|m| m.is_dir()) && installed_version_at(&at).as_deref() == Some(version) && fs::remove_dir_all(&at).is_ok()
}

/// The version of the package installed at `dir` (its package.json), if any
fn installed_version_at(dir: &Path) -> Option<String> {
    fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v["version"].as_str().map(String::from))
}

/// The component at the workspace's root (a single-package repo's app, kept as a component when a second one is
/// created): it has no folder of its own - its node_modules is the workspace's, whose links are the root's (the root
/// package.json's versions). No own-version rule links or unlinks there: an unlink would take the root's own link
/// (react, next) away.
fn is_root_dir(c: &WsComponent) -> bool {
    let d = c.root_dir.to_string();
    d.is_empty() || d == "."
}

/// A component's own version of `name` unlinked (the root's is its version now): from its package's `node_modules`,
/// and from its dir's when it's a link into the virtual store (bitx's, or an earlier pnpm install's) - or, in the
/// hoisted layout, a copy it placed there goes with the record of them (OWN_COPIES, after linking). Whether the dir's
/// went.
fn unlink_own_version(ws_root: &Path, nm: &Path, c: &WsComponent, name: &str, layout: &OwnLayout) -> bool {
    if is_root_dir(c) {
        return false;
    }
    let in_package = nm.join(&c.package_name).join("node_modules").join(name);
    crate::platform::remove_link(&in_package);
    let at = ws_root.join(&c.root_dir).join("node_modules").join(name);
    if let OwnLayout::Isolated(_, planned) = layout {
        let mut p = planned.lock().unwrap();
        p.remove(&in_package);
        p.remove(&at);
    }
    // (hoisted: a copy this install placed earlier, by another rule, goes now - out of the placed ones, so the record
    // drops it too; a copy an earlier install placed goes with the record, after linking)
    if let OwnLayout::Hoisted(_, _, placed, _, _) = layout {
        if let Some(ver) = placed.lock().unwrap().remove(&at) {
            let rel = at.strip_prefix(ws_root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let dirs: BTreeSet<String> = [c.root_dir.to_string()].into_iter().filter(|d| !d.is_empty() && d != ".").collect();
            return remove_own_copy(ws_root, &dirs, &rel, &ver);
        }
    }
    let Ok(target) = fs::read_link(&at) else { return false };
    let real = if target.is_absolute() { target } else { at.parent().unwrap_or(&at).join(target) };
    let ours = crate::build_store::normalize(&real).starts_with(nm.join(".pnpm"));
    if ours {
        crate::platform::remove_link(&at);
    }
    ours
}

/// A `node_modules`' top-level entries (`name`, `@scope/name`) with their paths; hidden ones (`.pnpm`, `.bin`) left out.
/// A linked component's package under a name it has no more (its package was renamed): the directory an earlier link
/// wrote (`_bit_local`, the component's id) goes, as pnpm drops a workspace package's old link - left there, its old
/// name still resolves to the component's files, and tools find the component twice.
fn remove_renamed_component_dirs(nm: &Path, comps: &[WsComponent]) {
    let current: HashMap<(&str, &str), &str> = comps.iter().map(|c| ((c.id.scope.as_str(), c.id.name.as_str()), c.package_name.as_str())).collect();
    for (name, p) in top_level_entries(nm) {
        if !fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let Some(pj) = fs::read_to_string(p.join("package.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { continue };
        let (Some(scope), Some(cname)) = (pj["componentId"]["scope"].as_str(), pj["componentId"]["name"].as_str()) else { continue };
        if pj["_bit_local"].as_bool() != Some(true) || current.get(&(scope, cname)).is_none_or(|now| *now == name) {
            continue;
        }
        if fs::remove_dir_all(&p).is_ok() {
            // (its `@scope` directory too, when it was the last package there)
            if let Some(parent) = p.parent().filter(|d| d != &nm) {
                let _ = fs::remove_dir(parent);
            }
        }
    }
}

fn top_level_entries(nm: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for e in fs::read_dir(nm).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if name.starts_with('@') {
            out.extend(fs::read_dir(e.path()).into_iter().flatten().flatten().map(|s| (format!("{name}/{}", s.file_name().to_string_lossy()), s.path())));
        } else {
            out.push((name, e.path()));
        }
    }
    out
}

/// A bit.lock entry lists one version of each dependency (by the name it's linked under). Locks seeded from a
/// pnpm-lock.yaml by an older bitx merged a package's peer variants into one entry (`typescript@5.5.3` …
/// `typescript@6.0.3` side by side), and the linker linked whichever came last. A name listed more than once goes -
/// install resolves peers per dependent - unless `manifest` (the package's package.json, when the store has it)
/// declares it a dependency: then the highest version its range allows stays (read only for such an entry). Whether
/// the entry changed.
fn heal_lock_entry(entry: &mut Value, manifest: impl FnOnce() -> Option<Value>) -> bool {
    let Some(deps) = entry["deps"].as_array() else { return false };
    let link_of = |d: &str| -> String { entry["aliases"][d].as_str().map(String::from).or_else(|| parse_node_id(d).map(|(n, _)| n)).unwrap_or_default() };
    let mut by_link: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for d in deps.iter().filter_map(|d| d.as_str()) {
        by_link.entry(link_of(d)).or_default().push(d.to_string());
    }
    if by_link.values().all(|ids| ids.len() == 1) {
        return false;
    }
    let manifest = manifest();
    let mut drop: HashSet<String> = HashSet::new();
    for (link, ids) in by_link.iter().filter(|(_, ids)| ids.len() > 1) {
        let declared = manifest.as_ref().and_then(|m| m["dependencies"][link.as_str()].as_str().or_else(|| m["optionalDependencies"][link.as_str()].as_str())).and_then(range::Range::parse);
        let keep = declared.and_then(|r| {
            ids.iter()
                .filter_map(|id| parse_node_id(id).and_then(|(_, v)| crate::semver::Semver::parse(&v)).filter(|v| r.satisfies(v)).map(|v| (v, id)))
                .max_by(|a, b| a.0.cmp(&b.0))
                .map(|(_, id)| id.clone())
        });
        drop.extend(ids.iter().filter(|id| Some(*id) != keep.as_ref()).cloned());
    }
    let kept: Vec<Value> = deps.iter().filter(|d| d.as_str().is_none_or(|d| !drop.contains(d))).cloned().collect();
    entry["deps"] = Value::Array(kept);
    true
}

/// A link into a global Bit install outside bitx (`~/.bvm/...`): how older installs (legacy's `bit link`, an earlier
/// bitx) linked Bit's core aspects. Read from the link itself - the install it points into is never looked at.
fn is_global_bit_link(p: &Path) -> bool {
    fs::read_link(p).is_ok_and(|t| t.components().any(|c| c.as_os_str() == ".bvm"))
}

/// Whether node_modules/@teambit (where Bit's core aspects are) has a link into a global Bit install
/// ([`is_global_bit_link`])
fn has_global_bit_links(nm: &Path) -> bool {
    fs::read_dir(nm.join("@teambit")).into_iter().flatten().flatten().any(|e| is_global_bit_link(&e.path()))
}

/// Older installs linked Bit's core aspects from a global Bit install ([`is_global_bit_link`]); bitx links them from
/// its own runtime instead (or the workspace waits for it), so links pointing there are removed - whether the install
/// they point into is on this machine or not.
fn remove_global_bit_links(nm: &Path) -> Result<usize> {
    let mut removed = 0;
    for dir in [nm.to_path_buf(), nm.join("@teambit")] {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if is_global_bit_link(&p) {
                crate::platform::remove_symlink(&p)?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// A node id with converged peers applied: its suffix, and its own version when it is a peer.
/// A bit.lock package entry's `peers` (name → range, `{}` when it has none) and `optionalPeers`, from the
/// package's manifest.
fn record_peers(entry: &mut Value, manifest: &Value) {
    entry["peers"] = manifest["peerDependencies"].as_object().map(|m| Value::Object(m.clone())).unwrap_or_else(|| json!({}));
    let optional: Vec<&String> = manifest["peerDependenciesMeta"].as_object().into_iter().flatten().filter(|(_, m)| m["optional"].as_bool() == Some(true)).map(|(n, _)| n).collect();
    if !optional.is_empty() {
        entry["optionalPeers"] = json!(optional);
    }
}

/// `peerDependenciesMeta` for a bit.lock entry's `optionalPeers`.
fn optional_meta(entry: &Value) -> Value {
    let mut meta = serde_json::Map::new();
    for n in entry["optionalPeers"].as_array().into_iter().flatten().filter_map(|n| n.as_str()) {
        meta.insert(n.to_string(), json!({ "optional": true }));
    }
    Value::Object(meta)
}

fn canonical_full(id: &str, chosen: &BTreeMap<String, String>) -> String {
    let c = peers::canonical_id(id, chosen);
    let (base, groups) = peers::split_node_id(&c);
    match parse_node_id(base) {
        Some((name, ver)) => match chosen.get(&name) {
            Some(v) if *v != ver => {
                let mut out = format!("{name}@{v}");
                for g in groups {
                    out.push_str(&format!("({g})"));
                }
                out
            }
            _ => c,
        },
        None => c,
    }
}

/// An env's `env.jsonc` policy: a workspace env component's, the installed or stored package's, or a core env's.
fn env_peer_policy(ws: &Workspace, nm: &Path, env: &str, ver: &str, integrity: &BTreeMap<String, String>) -> Option<Value> {
    if let Some(p) = crate::env_policy::core_env_policy(env) {
        return Some(p);
    }
    let (id, _) = ComponentId::parse_scoped(env);
    let pkg = component_package_name(&id);
    if let Ok(bitmap) = ws.bitmap() {
        if let Some(e) = bitmap.entries.iter().find(|e| e.id() == id) {
            if let Some(p) = crate::env_policy::env_jsonc_policy(&ws.root.join(e.root_dir())) {
                return Some(p);
            }
        }
    }
    // the stored package (content-addressed by the recorded integrity), then an installed copy
    if let Some(dir) = integrity.get(&format!("{pkg}@{ver}")).and_then(|i| Store::open().ok()?.path_for(i).ok()).filter(|d| d.join(".complete").exists()) {
        if let Some(p) = crate::env_policy::env_jsonc_policy(&dir) {
            return Some(p);
        }
    }
    let dir = crate::node_resolve::find_package_version(nm, &pkg, ver)?;
    crate::env_policy::env_jsonc_policy(&dir)
}

/// Whether an env's package is there to read (a workspace component, the stored package bit.lock records, an installed
/// copy at that version) - where [`env_peer_policy`] looks.
fn env_package_present(ws: &Workspace, nm: &Path, env: &str, ver: &str, integrity: &BTreeMap<String, String>) -> bool {
    let (id, _) = ComponentId::parse_scoped(env);
    // (no version to install it at: another pass wouldn't read it either)
    if ver.is_empty() || ws.bitmap().is_ok_and(|b| b.entries.iter().any(|e| e.id() == id)) {
        return true;
    }
    let pkg = component_package_name(&id);
    integrity.get(&format!("{pkg}@{ver}")).and_then(|i| Store::open().ok()?.path_for(i).ok()).is_some_and(|d| d.join(".complete").exists())
        || crate::node_resolve::find_package_version(nm, &pkg, ver).is_some()
}

/// bit.lock's recorded integrities (`name@version` → integrity).
fn lock_integrity(ws: &Workspace) -> BTreeMap<String, String> {
    let Ok(p) = crate::workspace::manifest::read_packages(&ws.root) else { return BTreeMap::new() };
    let mut out: BTreeMap<String, String> = p["resolved"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v["integrity"].as_str()?.to_string()))).collect();
    out.extend(p["integrity"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))));
    out
}

/// The peers an env makes its components' (env.jsonc `policy.peers`, a core env's built-in policy): (name, version).
/// A snap records them in a component's dependencies graph, as legacy's env root has them.
/// None when the env's policy can't be found (not installed, not in the store): no peers known, not "no peers".
pub(crate) fn env_peers(ws: &Workspace, env: &str, ver: &str) -> Option<Vec<(String, String)>> {
    let integrity: BTreeMap<String, String> = crate::workspace::manifest::read_packages(&ws.root)
        .ok()
        .map(|p| p["integrity"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    let policy = env_peer_policy(ws, &ws.root.join("node_modules"), env, ver, &integrity)?;
    Some(
        policy["peers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p["name"].as_str()?.to_string(), p["version"].as_str().or(p["supportedRange"].as_str()).unwrap_or("*").to_string())))
            .collect(),
    )
}

/// The installed graph (`bitx why` reads it).
pub const GRAPH_FILE: &str = ".bitx-graph.json";

/// The release-age policy: `minimumReleaseAge` (minutes, as in legacy; default one day here) and
/// `minimumReleaseAgeExclude` from the dependency-resolver config; `BITX_MIN_RELEASE_AGE` overrides.
/// The workspace's own scope owners are exempt (Bit components are your snaps).
pub(crate) fn age_policy(ws: &Workspace) -> Result<resolve::AgePolicy> {
    let cfg = ws.config()?.unwrap_or(Value::Null);
    let dr = &cfg["teambit.dependencies/dependency-resolver"];
    let minutes = std::env::var("BITX_MIN_RELEASE_AGE").ok().and_then(|v| v.parse().ok()).or_else(|| dr["minimumReleaseAge"].as_u64()).unwrap_or(1440);
    let exclude = dr["minimumReleaseAgeExclude"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    let mut exempt_scopes: BTreeSet<String> = BTreeSet::new();
    let owner_of = |scope: &str| scope.split_once('.').map(|(o, _)| format!("@{o}/"));
    if let Some(s) = ws.default_scope()?.as_deref().and_then(owner_of) {
        exempt_scopes.insert(s);
    }
    for e in ws.bitmap()?.entries {
        if let Some(s) = owner_of(&e.id().scope) {
            exempt_scopes.insert(s);
        }
    }
    // bitx's own installs in ~/.bitx (Bit's runtime, the default preview, the core templates): Bit's own packages as a
    // Bit release pins them, freshly published ones too - those installs must be complete, and a range held back there
    // is a package missing. Everything else keeps the guard (a generator env's npm dependencies at latest), and an
    // explicit BITX_MIN_RELEASE_AGE is the user's choice for all of them
    if is_bitx_own_install(&ws.root) && std::env::var_os("BITX_MIN_RELEASE_AGE").is_none() {
        exempt_scopes.extend(registry::BIT_CLOUD_SCOPES.iter().map(|s| format!("{s}/")));
    }
    Ok(resolve::AgePolicy { minutes, exempt_scopes: exempt_scopes.into_iter().collect(), exclude })
}

/// What an install records in `node_modules/.bitx-install.json` for the next one: the plan and the fingerprint of its
/// inputs, the roots it linked, where the workspace was (`root`) and every package directory it laid out in `.pnpm`
/// (`nodes`, relative to node_modules) - see [`links_intact`].
fn install_state(root: &Path, nm: &Path, plan: &str, nodes: &BTreeSet<String>, fingerprint: String, roots: &Option<BTreeSet<&str>>) -> Value {
    json!({ "plan": plan, "packages": nodes.len(), "fingerprint": fingerprint, "roots": roots, "root": state_root(root), "nodes": laid_out_nodes(nm, nodes) })
}

/// The links into the virtual store an install makes (the link → its target): the root's, and the components' own
/// versions (in their dirs and in their packages' node_modules).
pub(crate) type PlannedLinks = std::sync::Mutex<BTreeMap<PathBuf, PathBuf>>;

/// Where the link at `at` points, as a path (a relative target joined to the link's directory, `..` resolved without
/// touching the file system); None: not a link.
fn link_target(at: &Path) -> Option<PathBuf> {
    let t = fs::read_link(at).ok()?;
    Some(crate::build_store::normalize(&if t.is_absolute() { t } else { at.parent()?.join(t) }))
}

/// Whether the link at `at` resolves to `target`: by its recorded path (no file system walk), else - a junction's
/// absolute target, a path through another link - by both real paths.
fn links_to(at: &Path, target: &Path) -> bool {
    match link_target(at) {
        Some(t) if t == crate::build_store::normalize(target) => true,
        Some(_) => matches!((at.canonicalize(), target.canonicalize()), (Ok(a), Ok(b)) if a == b),
        None => false,
    }
}

/// The planned links as the install state records them, workspace-relative (`/`-separated): only those that are in
/// place now - a later step that removed one (a prune, the roots' layout) decided over the plan.
fn planned_links_record(root: &Path, planned: &BTreeMap<PathBuf, PathBuf>) -> Value {
    let rel = |p: &Path| p.strip_prefix(root).ok().map(|r| r.to_string_lossy().replace('\\', "/"));
    let links: Vec<(String, Value)> = planned
        .par_iter()
        .filter(|(at, target)| links_to(at, target))
        .filter_map(|(at, target)| Some((rel(at)?, Value::String(rel(target)?))))
        .collect();
    Value::Object(links.into_iter().collect())
}

/// The fast path's check of the links the last install recorded (`state`'s `links`, see [`planned_links_record`]):
/// each that's missing, or points elsewhere than the plan's target (deleted by hand, replaced by another tool), is
/// linked again - with its commands, in a component's dir or the root. Something there that isn't a link (a package
/// copied in by hand) stays, as the install leaves it. Returns how many were linked again; None when one can't be (its
/// target is gone): the full install lays it out. The commands the install linked (`state`'s `bins`, see
/// [`bin_links_record`]) are checked the same way: one deleted or repointed on its own is linked again.
fn relink_planned(root: &Path, state: &Value) -> Option<usize> {
    let t = Instant::now();
    // (only what an install records: plain workspace-relative paths in a node_modules, each package link's target in the
    // virtual store - never a path out of the workspace, whatever the file says)
    let plain = |p: &str| Path::new(p).components().all(|c| matches!(c, std::path::Component::Normal(_)));
    let entries = |key: &str| -> Vec<(PathBuf, PathBuf)> {
        state[key]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(at, target)| Some((at.as_str(), target.as_str()?)))
            .filter(|(at, target)| plain(at) && plain(target))
            .filter(|(at, target)| match key {
                "bins" => at.contains("node_modules/.bin/") && target.contains("node_modules/"),
                _ => at.contains("node_modules/") && target.starts_with("node_modules/.pnpm/"),
            })
            .map(|(at, target)| (root.join(at), root.join(target)))
            .collect()
    };
    let out_of_place = |links: Vec<(PathBuf, PathBuf)>| -> (usize, Vec<(PathBuf, PathBuf)>) {
        let n = links.len();
        let wrong = links
            .into_par_iter()
            .filter(|(at, target)| {
                let is_link = fs::symlink_metadata(at).is_ok_and(|m| m.file_type().is_symlink());
                !(if is_link { links_to(at, target) } else { fs::symlink_metadata(at).is_ok() })
            })
            .collect();
        (n, wrong)
    };
    let (n_links, wrong) = out_of_place(entries("links"));
    let (n_bins, wrong_bins) = out_of_place(entries("bins"));
    crate::progress::log(&format!(
        "install: {n_links} planned links and {n_bins} commands checked ({} to link again) in {} ms",
        wrong.len() + wrong_bins.len(),
        t.elapsed().as_millis()
    ));
    let mut relinked = 0;
    for (at, target) in &wrong {
        if !target.join("package.json").is_file() {
            return None;
        }
        symlink_relative(target, at).ok()?;
        crate::progress::log(&format!("install: relinked {}", at.strip_prefix(root).unwrap_or(at).display()));
        // its commands: the root's, or a component dir's own (not inside a package's node_modules)
        let rel = at.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
        if let Some((dir, name)) = rel.rsplit_once("node_modules/").filter(|(dir, _)| !dir.starts_with("node_modules/")) {
            let _ = link_bins(&root.join(dir).join("node_modules"), name);
        }
        relinked += 1;
    }
    // a command whose link went on its own (its package's link in place): linked again to the same script
    for (at, target) in &wrong_bins {
        // (already linked again with its package above)
        if links_to(at, target) {
            continue;
        }
        let (Some(bin_dir), Some(cmd)) = (at.parent(), at.file_name().and_then(|n| n.to_str())) else { return None };
        if !target.is_file() {
            return None;
        }
        crate::platform::link_bin(target, bin_dir, cmd).ok()?;
        crate::progress::log(&format!("install: relinked {}", at.strip_prefix(root).unwrap_or(at).display()));
        relinked += 1;
    }
    Some(relinked)
}

/// The commands an install linked into the root's `node_modules/.bin` and each component dir's (`dirs`: those
/// `node_modules` folders), as the install state records them (workspace-relative link → its script): the links that
/// resolve to a file in the workspace. (Windows' command shims are files, not links: not recorded.)
fn bin_links_record(root: &Path, dirs: &[PathBuf]) -> Value {
    let rel = |p: &Path| p.strip_prefix(root).ok().map(|r| r.to_string_lossy().replace('\\', "/"));
    let links: Vec<(String, Value)> = dirs
        .par_iter()
        .flat_map_iter(|nm| fs::read_dir(nm.join(".bin")).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>())
        .filter_map(|at| {
            let target = link_target(&at)?;
            if !target.is_file() || !target.starts_with(root) {
                return None;
            }
            Some((rel(&at)?, Value::String(rel(&target)?)))
        })
        .collect();
    Value::Object(links.into_iter().collect())
}

/// The workspace's directory as an install records it: its real path (a workspace reached through a link isn't moved).
fn state_root(root: &Path) -> String {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf()).to_string_lossy().to_string()
}

/// The package directories the plan's nodes have in `.pnpm` (`.pnpm/<node>/node_modules/<name>`) that are laid out
/// now. Not a hoisted layout's (no `.pnpm`), nor pnpm's own names (pnpm mode): those aren't recorded, nor checked.
fn laid_out_nodes(nm: &Path, nodes: &BTreeSet<String>) -> Vec<String> {
    nodes
        .par_iter()
        .filter_map(|n| {
            let (name, _) = parse_node_id(n)?;
            let rel = format!(".pnpm/{}/node_modules/{name}", node_dir(n));
            nm.join(&rel).join("package.json").is_file().then_some(rel)
        })
        .collect()
}

/// Every component's package in node_modules links its files in this workspace: a workspace moved or copied elsewhere
/// (an install before it recorded where it was, see [`links_intact`]) links the files where it was - dangling, or
/// another copy's. One file link per component is looked at.
/// Each package that builds itself is linked by its own entry points (an earlier bitx linked it by the env layout's,
/// `dist/src/index.js`): one that isn't is linked again
fn own_links_current(ws: &Workspace, nm: &Path, comps: &[WsComponent]) -> bool {
    comps.iter().filter(|c| crate::package_script::builds_itself(&ws.root, &c.root_dir)).all(|c| {
        let read = |p: &Path| fs::read(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null);
        let (own, linked) = (read(&ws.root.join(&c.root_dir).join("package.json")), read(&nm.join(&c.package_name).join("package.json")));
        ["main", "types", "exports"].iter().all(|k| own[*k] == linked[*k])
    })
}

fn components_linked_here(root: &Path, nm: &Path, comps: &[WsComponent]) -> bool {
    let Ok(here) = root.canonicalize() else { return true };
    comps.par_iter().all(|c| {
        let Ok(rd) = fs::read_dir(nm.join(&c.package_name)) else { return true };
        let Some(link) = rd.flatten().find(|e| e.file_type().is_ok_and(|t| t.is_symlink())) else { return true };
        // (a link of its own, inside the package - not one an installed package brought - points into the workspace)
        match fs::read_link(link.path()) {
            Ok(t) if t.is_absolute() => t.starts_with(root) || t.starts_with(&here) || link.path().canonicalize().is_ok_and(|real| real.starts_with(&here)),
            _ => true,
        }
    })
}

/// Every package the plan lays out in `.pnpm` (one with a recorded integrity, for this platform, not a workspace
/// component) has its directory there: one deleted before the last install recorded what it laid out is laid out again
/// too, not only one deleted since (see [`links_intact`]).
fn nodes_laid_out(nm: &Path, nodes: &BTreeSet<String>, integrity: &BTreeMap<String, String>, foreign: &HashSet<String>, ws_packages: &HashMap<String, &WsComponent>) -> bool {
    nodes.par_iter().all(|n| {
        let base = peers::split_node_id(n).0;
        let Some((name, _)) = parse_node_id(base) else { return true };
        if foreign.contains(base) || !integrity.contains_key(base) || ws_packages.contains_key(&name) {
            return true;
        }
        nm.join(".pnpm").join(node_dir(n)).join("node_modules").join(&name).join("package.json").is_file()
    })
}

/// Every top-level link in node_modules still resolves (nothing deleted the packages under it, like
/// another tool's install or a removed store entry), every root the last install recorded (`state`'s `roots`) is
/// still there (nothing removed the link itself), every package directory it laid out in `.pnpm` (`nodes`) still has
/// its package.json (nothing deleted a dependency's package), and the workspace is where it was installed (`root`: a
/// moved or copied workspace's component links point into the old directory): otherwise "up to date" would be a lie.
fn links_intact(root: &Path, nm: &Path, state: &Value) -> bool {
    if state["root"].as_str().is_some_and(|r| r != state_root(root)) {
        return false;
    }
    if state["roots"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|name| fs::metadata(nm.join(name)).is_err()) {
        return false;
    }
    if let Some(nodes) = state["nodes"].as_array() {
        if !nodes.par_iter().all(|rel| rel.as_str().is_some_and(|rel| nm.join(rel).join("package.json").is_file())) {
            return false;
        }
    }
    let Ok(rd) = fs::read_dir(nm) else { return false };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let entries: Vec<PathBuf> = if name.starts_with('@') {
            fs::read_dir(e.path()).map(|r| r.flatten().map(|x| x.path()).collect()).unwrap_or_default()
        } else {
            vec![e.path()]
        };
        for p in entries {
            // (a link into a global Bit install outside bitx: replaced by a full pass)
            if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) && (fs::metadata(&p).is_err() || is_global_bit_link(&p)) {
                return false;
            }
        }
    }
    true
}

/// Whether a package in `cached` (bit.lock's packages section), as installed, depends on an npm alias.
fn uses_npm_aliases(nm: &Path, cached: &Value) -> bool {
    cached["resolved"].as_object().into_iter().flatten().any(|(id, _)| {
        let Some((name, _)) = parse_node_id(id) else { return false };
        let pj = nm.join(".pnpm").join(node_dir(id)).join("node_modules").join(&name).join("package.json");
        let Ok(bytes) = fs::read(&pj) else { return false };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { return false };
        ["dependencies", "optionalDependencies"].iter().any(|k| v[*k].as_object().is_some_and(|m| m.values().any(|r| r.as_str().is_some_and(|r| r.starts_with("npm:")))))
    })
}

/// Packages resolved from the registry by earlier installs (roots + what they reach).
pub(crate) const RESOLVED_CACHE: &str = ".bitx-resolved.json";

/// Bit's runtime package: its dependencies are the core aspects.
pub const BIT_RUNTIME: &str = "@teambit/bit";

/// `BITX_RUNTIME=full`: Bit's runtime installed in the workspace (its packages in bit.lock), else linked from ~/.bitx
/// BITX_INSTALL_CAPSULES=1 (bitx sign's build workspace): installed as legacy installs its capsules - Bit's core
/// aspects linked for every component, the components' own peers installed, a recorded edge its package doesn't
/// declare resolved from the root.
/// `name@version`'s package directory in the store (`~/.bitx/store`), fetched into it when it isn't there: a package read
/// before any install laid it out (an env's env.jsonc and dependencies, while the install that installs it plans).
/// `integrity`: the one recorded for it, else the registry's.
fn store_package_dir(regs: &Registries, downloader: &Downloader, store: &Store, name: &str, version: &str, integrity: Option<&str>) -> Option<PathBuf> {
    // (a component's snap, `<hash>`, is the package version `0.0.0-<hash>`)
    let snap_version;
    let version = if crate::hash::is_hash(version) {
        snap_version = format!("0.0.0-{version}");
        snap_version.as_str()
    } else {
        version
    };
    let integrity = match integrity {
        Some(i) => i.to_string(),
        None => match downloader.dist_integrity(regs, name, version) {
            Ok(i) => i,
            Err(e) => {
                crate::progress::log(&format!("install: reading {name}@{version} before it's installed: {e:#}"));
                return None;
            }
        },
    };
    if !store.has(&integrity) {
        if let Err(e) = downloader.fetch_into_store(regs, store, name, version, &integrity, true) {
            crate::progress::log(&format!("install: reading {name}@{version} before it's installed: {e:#}"));
            return None;
        }
    }
    store.path_for(&integrity).ok().filter(|d| d.join("package.json").is_file())
}

/// The directory of the package `name@version` before the workspace's install lays it out (`bitx sign` reads its
/// components' envs before installing): node_modules' copy at that version when there is one, else the package store's,
/// fetched from the workspace's registries.
pub fn package_dir_before_install(ws: &Workspace, name: &str, version: &str) -> Option<PathBuf> {
    let at = if crate::hash::is_hash(version) { format!("0.0.0-{version}") } else { version.to_string() };
    if let Some(d) = crate::node_resolve::find_package_version(&ws.root.join("node_modules"), name, &at) {
        return Some(d);
    }
    let regs = Registries::load(&ws.root, crate::global_config::GlobalConfig::load().token());
    store_package_dir(&regs, &Downloader::new(), &Store::open().ok()?, name, version, None)
}

/// An env.jsonc read from the package store (`dir`): the parent env it `extends` found next to it in node_modules, else
/// at the version the env's package.json pins, from the store too (`dir_of`: name, version → its directory).
pub fn env_jsonc_from_store(dir: &Path, dir_of: &dyn Fn(&str, &str) -> Option<PathBuf>) -> Option<Value> {
    crate::env_policy::resolved_env_jsonc_with(dir, &|from: &Path, pkg: &str| {
        let mut d = Some(from);
        while let Some(cur) = d {
            let p = cur.join("node_modules").join(pkg);
            if p.join("package.json").is_file() {
                return Some(p);
            }
            d = cur.parent();
        }
        crate::env_policy::pinned_dependency(from, pkg).and_then(|v| dir_of(pkg, &v))
    })
}

/// The envs' own peers for the workspace root, as legacy merges them (WorkspaceManifestFactory.mergeEnvPeersToRoot):
/// each env.jsonc `peers` entry at its `version` - what the env installs and runs with (a component gets the
/// `supportedRange` as its peer). One version across the envs goes to the root; envs disagreeing: a peer marked
/// `workspaceSingleton` or `overrides` gets the version most envs ask for, any other stays off the root. Not a
/// workspace component's package (linked, not installed), the workspace policy's (it decides), Bit's own, nor a
/// `+`/`-` version. Also: whether an env a component uses wasn't installed yet (its env.jsonc unread).
/// `env_dir`: an env package that isn't in node_modules yet (name, version) → its directory in the store, so the
/// install that installs the env plans its peers in the same planning; None: the env is planned once it's installed.
fn env_peers_to_root(
    ws: &Workspace,
    report: &crate::status::StatusReport,
    comps: &[WsComponent],
    ws_packages: &HashMap<String, &WsComponent>,
    root_deps: &BTreeMap<String, String>,
    env_dir: Option<&dyn Fn(&str, &str) -> Option<PathBuf>>,
) -> EnvRootPeers {
    let ids: HashSet<&ComponentId> = comps.iter().map(|c| &c.id).collect();
    // (each env with the version its components use: an env not installed yet is read from the store at it)
    // (the version status reads, else the one the component's Version records on its env's extension entry)
    let mut env_versions: BTreeMap<String, String> = comps.iter().filter_map(|c| c.version.as_ref().and_then(env_with_version)).collect();
    env_versions.extend(
        report.components.iter().filter(|st| ids.contains(&st.id)).filter_map(|st| st.issues.env.clone()).filter_map(|e| e.rsplit_once('@').map(|(id, v)| (id.to_string(), v.to_string()))),
    );
    let envs: BTreeSet<String> = report.components.iter().filter(|st| ids.contains(&st.id)).filter_map(|st| st.issues.env.clone()).map(|e| e.split('@').next().unwrap_or(&e).to_string()).collect();
    // package → version → the envs asking for it; and the flags any env sets
    let mut versions: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    let mut singleton: HashSet<String> = HashSet::new();
    let mut supported: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut unplanned = false;
    // the peers an env marks `override` (whatever the workspace policy has), each version with the envs asking for it
    let mut overriding: HashSet<String> = HashSet::new();
    let mut asked: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    for env in &envs {
        // (core envs are Bit's: their peers come with its runtime)
        if crate::deps::core_aspects::is_core_env(env) {
            continue;
        }
        // (scoped: a scope without a dot, `my-scope/env`, is the scope's, as the env's package is named)
        let pkg = crate::deps::detect::component_package_name(&ComponentId::parse_scoped(env).0);
        let dir = match ws_packages.get(&pkg) {
            Some(c) => ws.root.join(&c.root_dir),
            None => ws.root.join("node_modules").join(&pkg),
        };
        // (a workspace component's env is linked, never installed: its env.jsonc is the workspace's - its directory has
        // no package.json, and its published version, fetched from a registry, isn't what the workspace has)
        let policy = if ws_packages.contains_key(&pkg) && !dir.join("package.json").exists() {
            // (one it extends that isn't installed yet: planned again once it is)
            crate::env_policy::workspace_env_jsonc(&dir).map(|(v, complete)| {
                unplanned |= !complete;
                v["policy"].clone()
            })
        } else if dir.join("package.json").exists() {
            crate::env_policy::env_jsonc_policy(&dir)
        } else {
            // not installed yet: the store's copy, else planned once the install laid it out
            let from_store = env_dir.zip(env_versions.get(env.as_str())).and_then(|(f, v)| f(&pkg, v).map(|d| (d, f)));
            match from_store {
                Some((d, f)) => env_jsonc_from_store(&d, f).map(|v| v["policy"].clone()),
                None => {
                    unplanned = true;
                    None
                }
            }
        };
        let Some(policy) = policy else { continue };
        for p in policy["peers"].as_array().into_iter().flatten() {
            let (Some(name), Some(version)) = (p["name"].as_str(), p["version"].as_str()) else { continue };
            if version.is_empty() || version.starts_with('+') || version == "-" || ws_packages.contains_key(name) {
                continue;
            }
            asked.entry(name.to_string()).or_default().entry(version.to_string()).or_default().insert(env.clone());
            if p["override"] == true {
                overriding.insert(name.to_string());
            }
            if root_deps.contains_key(name) || bit_owns_root(name, false) {
                continue;
            }
            versions.entry(name.to_string()).or_default().entry(version.to_string()).or_default().insert(env.clone());
            // (what the env supports: its supportedRange, else its version - a plain range is both)
            supported.entry(name.to_string()).or_default().push(p["supportedRange"].as_str().filter(|r| !r.is_empty()).unwrap_or(version).to_string());
            if p["workspaceSingleton"] == true || p["override"] == true || p["overrides"] == true {
                singleton.insert(name.to_string());
            }
        }
    }
    let mut out = Vec::new();
    // the version most envs ask for (ties: the higher one)
    let most_asked = |by_version: &BTreeMap<String, BTreeSet<String>>| {
        by_version.iter().max_by(|a, b| a.1.len().cmp(&b.1.len()).then_with(|| crate::semver::Semver::parse(a.0).cmp(&crate::semver::Semver::parse(b.0)))).map(|(v, _)| v.clone())
    };
    // (legacy's peerOverrides)
    let overrides = asked.iter().filter(|(name, _)| overriding.contains(*name)).filter_map(|(name, by_version)| Some((name.clone(), most_asked(by_version)?))).collect();
    for (name, by_version) in versions {
        let chosen = if by_version.len() == 1 {
            by_version.keys().next().cloned()
        } else if singleton.contains(&name) {
            most_asked(&by_version)
        } else {
            None
        };
        if let Some(v) = chosen {
            out.push((name, v));
        }
    }
    supported.retain(|name, _| out.iter().any(|(n, _)| n == name));
    EnvRootPeers { peers: out, supported, overrides, unplanned }
}

/// [`env_peers_to_root`]'s result.
struct EnvRootPeers {
    /// (name, version) for the root
    peers: Vec<(String, String)>,
    /// each of those peers → what every env declaring it supports (its `supportedRange`, else its `version`)
    supported: BTreeMap<String, Vec<String>>,
    /// the peers an env marks `override: true` → the version every package gets, as legacy passes them to pnpm's
    /// `overrides` (mergeEnvPeersToRoot's peerOverrides)
    overrides: BTreeMap<String, String>,
    /// an env a component uses wasn't installed yet (its env.jsonc unread)
    unplanned: bool,
}

/// The roots kept from recorded graphs, the most voted version of each (name → [(version, node id)]): what a
/// transitive range prefers when it allows them, as pnpm prefers its direct dependencies' versions
fn kept_roots(root_votes: &BTreeMap<String, BTreeMap<String, usize>>) -> HashMap<String, Vec<(String, String)>> {
    root_votes
        .iter()
        .filter_map(|(name, votes)| {
            let id = votes.iter().max_by_key(|(_, n)| **n).map(|(id, _)| id.clone())?;
            let (_, version) = parse_node_id(peers::split_node_id(&id).0)?;
            Some((name.clone(), vec![(version, id)]))
        })
        .collect()
}

fn capsule_install() -> bool {
    std::env::var("BITX_INSTALL_CAPSULES").is_ok_and(|v| v != "0")
}

fn full_runtime() -> bool {
    std::env::var("BITX_RUNTIME").is_ok_and(|v| v == "full")
}

/// A project bitx installs for itself in ~/.bitx/runtime (Bit's runtime, the core templates, the default preview): an
/// install of packages, as Bit's release bundle is installed with pnpm - not a Bit workspace, whose core dependencies are
/// Bit's own.
/// Whether `root` is one of bitx's own installs in ~/.bitx (Bit's runtime, the default preview, a tool): an install
/// that must be complete - a package it can't fetch fails it, nothing is left out.
fn is_bitx_own_install(root: &Path) -> bool {
    let base = crate::platform::bitx_dir();
    root.starts_with(&base) || root.canonical().is_ok_and(|r| base.canonical().is_ok_and(|b| r.starts_with(b)))
}

pub fn is_bitx_tool_install(root: &Path) -> bool {
    let runtime = crate::platform::bitx_dir().join("runtime");
    root.starts_with(&runtime) || root.canonical().is_ok_and(|r| runtime.canonical().is_ok_and(|rt| r.starts_with(rt)))
}

/// Links `node_modules/@teambit/<core aspect>` (and Bit itself) to Bit's runtime in ~/.bitx when `wanted`; a package
/// this install puts at the root (or a workspace component) of that name stays. Links into another runtime version
/// (or any, when not wanted) go.
/// A link into bitx's shared runtime (`~/.bitx/runtime/…`) - by where it resolves (a dangling one: by its target's
/// path components), on any platform (symlink or junction).
fn points_into_runtime(p: &Path) -> bool {
    let base = crate::platform::bitx_dir().join("runtime");
    let base = base.canonical().unwrap_or(base);
    let is_link = fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) || (cfg!(windows) && fs::read_link(p).is_ok());
    if !is_link {
        return false;
    }
    match p.canonical() {
        Ok(resolved) => resolved.starts_with(&base),
        Err(_) => fs::read_link(p).is_ok_and(|t| t.components().zip(t.components().skip(1)).any(|(a, b)| a.as_os_str() == ".bitx" && b.as_os_str() == "runtime")),
    }
}

/// Whether the workspace policy pins `@teambit/harmony` (legacy's harmonyVersionInRootPolicy: the workspace's version
/// is installed then, not Bit's).
fn harmony_in_policy(config: &Value) -> bool {
    let policy = &config["teambit.dependencies/dependency-resolver"]["policy"];
    ["dependencies", "devDependencies", "peerDependencies"].iter().any(|k| !policy[*k]["@teambit/harmony"].is_null())
}

/// `@teambit/harmony` and `@teambit/legacy` at the root are always Bit's own, whatever version a component declares
/// (legacy never installs them - removedCoreDependencies - and links the running Bit's: DependencyLinker's
/// harmonyLink), unless the workspace policy pins harmony: an aspect typed against another harmony than the core
/// aspects' fails to compile ("Types have separate declarations of a private property 'registerFn'").
fn bit_owns_root(name: &str, forced_harmony: bool) -> bool {
    name == "@teambit/legacy" || (name == "@teambit/harmony" && !forced_harmony)
}

/// [`bit_owns_root`] for the workspace's own policy, read once: what a component's own node_modules (the build's
/// capsules) never gets a version of - legacy installs neither into a capsule and links the running Bit's.
pub(crate) fn bit_owns_checker(ws: &Workspace) -> impl Fn(&str) -> bool {
    let forced = ws.config().ok().flatten().is_some_and(|c| harmony_in_policy(&c));
    move |name: &str| bit_owns_root(name, forced)
}

/// Never installs the runtime: when it isn't on the machine, the workspace is marked as waiting for its core aspects
/// ([`crate::ui::runtime::want_core_aspects`]) and they're linked by the first command that installs it (a build,
/// a test, `bitx link`). Returns (links made, whether they're pending).
fn link_runtime_core(nm: &Path, ws_packages: &HashMap<String, &WsComponent>, planned_roots: &BTreeMap<&str, &str>, wanted: bool, forced_harmony: bool) -> Result<(usize, bool)> {
    let scope_dir = nm.join("@teambit");
    let rt = if wanted { crate::ui::runtime::bit_core_if_installed() } else { None };
    // stale links: another runtime version's, or all of them when the runtime isn't wanted - never the workspace's
    // own (a link into its own node_modules: the projects bitx installs for itself live in ~/.bitx/runtime too, and
    // their every root link points there - pruning those emptied Bit's runtime on its first install)
    let current = rt.as_ref().map(|r| r.canonical().unwrap_or_else(|_| r.clone()));
    let own = nm.canonical().unwrap_or_else(|_| nm.to_path_buf());
    for e in fs::read_dir(&scope_dir).into_iter().flatten().flatten() {
        let p = e.path();
        let target = p.canonical().ok();
        if target.as_ref().is_some_and(|t| t.starts_with(&own)) {
            continue;
        }
        if points_into_runtime(&p) && current.as_ref().is_none_or(|c| !target.as_ref().is_some_and(|t| t.starts_with(c))) {
            crate::platform::remove_link(&p);
        }
    }
    let Some(rt) = rt else {
        if wanted {
            crate::ui::runtime::want_core_aspects(nm)?;
        } else {
            let _ = fs::remove_file(nm.join(crate::ui::runtime::CORE_ASPECTS_PENDING));
        }
        return Ok((0, wanted));
    };
    let _ = fs::remove_file(nm.join(crate::ui::runtime::CORE_ASPECTS_PENDING));
    let core: HashSet<&str> = crate::deps::core_aspects::CORE_ASPECT_PACKAGES.iter().copied().chain(["@teambit/harmony", "@teambit/legacy", BIT_RUNTIME]).collect();
    fs::create_dir_all(&scope_dir)?;
    let mut linked = 0;
    for e in fs::read_dir(rt.join("@teambit"))?.flatten() {
        let name = format!("@teambit/{}", e.file_name().to_string_lossy());
        if !core.contains(name.as_str()) || ws_packages.contains_key(&name) || (planned_roots.contains_key(name.as_str()) && !bit_owns_root(&name, forced_harmony)) {
            continue; // the workspace's own package
        }
        let at = nm.join(&name);
        // whatever an earlier install left there (the runtime's copy when it was installed in the workspace)
        if at.symlink_metadata().is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            let _ = fs::remove_dir_all(&at);
        }
        // a symlink on Unix, a junction on Windows (no privileges needed), like every other link bitx makes - by its
        // absolute path: the runtime is outside the workspace, and a relative link breaks when the workspace is moved
        // or copied (a CI cache, a copy at another depth)
        let target = e.path().canonical().unwrap_or_else(|_| e.path());
        crate::platform::link_dir_absolute(&target, &at)?;
        linked += 1;
    }
    if linked > 0 {
        crate::env_aspects::core_aspects_linked();
    }
    Ok((linked, false))
}

/// Bit's core aspects (and Bit itself) from `rt` (a runtime's node_modules) linked into `nm`, a workspace's
/// node_modules whose install found no runtime ([`link_runtime_core`]), each where nothing is in its place: what an
/// install put there (a workspace component, a package it resolved) is the workspace's own. A link into a Bit install
/// outside bitx's runtime ([`is_global_bit_link`]), one whose target is gone, and one into the runtime to another copy
/// than the runtime's own (an update of the runtime replaced it) are replaced. Returns the links made.
pub(crate) fn link_missing_core_aspects(nm: &Path, rt: &Path) -> Result<usize> {
    let core: HashSet<&str> = crate::deps::core_aspects::CORE_ASPECT_PACKAGES.iter().copied().chain(["@teambit/harmony", "@teambit/legacy", BIT_RUNTIME]).collect();
    fs::create_dir_all(nm.join("@teambit"))?;
    let mut linked = 0;
    for e in fs::read_dir(rt.join("@teambit"))?.flatten() {
        let name = format!("@teambit/{}", e.file_name().to_string_lossy());
        let at = nm.join(&name);
        let target = e.path().canonical().unwrap_or_else(|_| e.path());
        // (a link into the runtime to another copy than its own now: one an update of the runtime replaced)
        let stale = points_into_runtime(&at) && at.canonical().is_ok_and(|t| t != target);
        let foreign = is_global_bit_link(&at) || (at.symlink_metadata().is_ok() && fs::metadata(&at).is_err());
        if !core.contains(name.as_str()) || (at.symlink_metadata().is_ok() && !foreign && !stale) {
            continue;
        }
        crate::platform::link_dir_absolute(&target, &at)?;
        linked += 1;
    }
    if linked > 0 {
        crate::env_aspects::core_aspects_linked();
    }
    Ok(linked)
}

/// What [`relink_dangling_runtime_links`] did with the workspace's dangling links into bitx's runtimes
#[derive(Debug, Default, PartialEq)]
pub struct RuntimeRelink {
    /// links re-pointed at the runtime's own copy
    pub relinked: usize,
    /// links into another bitx runtime than the one this bitx uses: its Bit version → the packages
    pub other_runtime: BTreeMap<String, Vec<String>>,
    /// links into this bitx's runtime with no copy of the package at that version there (or no runtime installed)
    pub unresolved: Vec<String>,
}

/// The workspace's links to Bit's core aspects whose target in bitx's runtime is gone, re-pointed as an install links
/// them ([`link_missing_core_aspects`]): at the runtime's own copy of the package (what its root links), when it's the
/// version the link named. The runtime's layout changed under them - an in-place update to Bit's release lockfile
/// names a package's directory by its peers (`@teambit+compiler@1.0.1258_@teambit+legacy@2.1.0_…` where the earlier
/// install had `@teambit+compiler@1.0.1258`), and another workspace's links are only relinked by its own next install
/// - or node_modules came from another home whose runtime is laid out the other way. Never another copy than the
/// root's: one built against other peers (`@teambit/legacy`, harmony) loads a second instance, and the next install
/// takes it for a stale link. Links into another runtime version, or naming a version the runtime doesn't have, stay
/// as they are (reported: `bitx install` relinks them).
pub fn relink_dangling_runtime_links(root: &Path) -> RuntimeRelink {
    let mut out = RuntimeRelink::default();
    let Ok(rd) = fs::read_dir(root.join("node_modules").join("@teambit")) else { return out };
    let mut dangling: Vec<(PathBuf, RuntimeLink)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| fs::symlink_metadata(p).is_ok() && fs::metadata(p).is_err())
        .filter_map(|p| fs::read_link(&p).ok().and_then(|t| parse_runtime_link(&t.to_string_lossy())).map(|l| (p, l)))
        .collect();
    if dangling.is_empty() {
        return out;
    }
    dangling.sort_by(|a, b| a.0.cmp(&b.0));
    let current = format!("bit-{}", bit_runtime_version());
    let mut rt: Option<Option<PathBuf>> = None;
    for (at, link) in dangling {
        if link.project != current {
            let bit = link.project.strip_prefix("bit-").unwrap_or(&link.project).to_string();
            out.other_runtime.entry(bit).or_default().push(link.name);
            continue;
        }
        let rt = rt.get_or_insert_with(crate::ui::runtime::bit_core_if_installed);
        match rt.as_deref().and_then(|rt| runtime_root_copy(rt, &link)) {
            Some(found) if crate::platform::link_dir_absolute(&found, &at).is_ok() => out.relinked += 1,
            _ => out.unresolved.push(link.name),
        }
    }
    if out.relinked > 0 {
        crate::env_aspects::core_aspects_linked();
    }
    out
}

/// [`relink_dangling_runtime_links`] where loading Bit or the workspace's envs begins (a build, lint, test, start,
/// compile, run, `env get`): once per workspace per process, silent but for the log line. None when it ran already.
pub fn heal_runtime_links(root: &Path) -> Option<RuntimeRelink> {
    static DONE: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    {
        let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
        if done.iter().any(|d| d == root) {
            return None;
        }
        done.push(root.to_path_buf());
    }
    // the runtime's own packages first: one copy of each (checked once, by its markers)
    crate::ui::runtime::heal_installed_bit_core();
    let r = relink_dangling_runtime_links(root);
    if r.relinked > 0 {
        crate::progress::log(&format!("Bit's runtime: {} core aspect links re-pointed at the runtime's own copies in {}", r.relinked, root.display()));
    }
    Some(r)
}

/// A link's target in a bitx runtime: `…/.bitx/runtime/<project>/node_modules/.pnpm/<dir>/node_modules/<name>` (the
/// version from `<dir>`) or `…/node_modules/<name>` (the runtime's root link; no version), on whatever home and
/// whichever separators (a Windows junction's `C:\…`).
#[derive(Debug, PartialEq)]
struct RuntimeLink {
    /// `bit-<version>`
    project: String,
    name: String,
    version: Option<String>,
}

fn parse_runtime_link(target: &str) -> Option<RuntimeLink> {
    let parts: Vec<&str> = target.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let at = parts.windows(4).position(|w| w[0] == ".bitx" && w[1] == "runtime" && w[2].starts_with("bit-") && w[3] == "node_modules")?;
    let project = parts[at + 2].to_string();
    // a package name: `name` or `@scope/name`, and nothing after it
    let name_of = |p: &[&str]| -> Option<String> {
        match p {
            [n] if !n.starts_with('@') && !n.starts_with('.') => Some(n.to_string()),
            [scope, n] if scope.starts_with('@') => Some(format!("{scope}/{n}")),
            _ => None,
        }
    };
    let rest = &parts[at + 4..];
    if rest.first() != Some(&".pnpm") {
        return Some(RuntimeLink { project, name: name_of(rest)?, version: None });
    }
    if rest.len() < 4 || rest[2] != "node_modules" {
        return None;
    }
    let (dir, name) = (rest[1], name_of(&rest[3..])?);
    // `<name, / → +>@<version>`, then `_<peers>` when it has them
    let version = dir.strip_prefix(&format!("{}@", node_dir(&name))).and_then(|v| v.split('_').next()).filter(|v| !v.is_empty())?.to_string();
    Some(RuntimeLink { project, name, version: Some(version) })
}

/// The runtime `rt`'s own copy (what its root links) of the package `link` named, when it's that version
fn runtime_root_copy(rt: &Path, link: &RuntimeLink) -> Option<PathBuf> {
    let own = rt.join(&link.name).canonical().ok()?;
    let version = fs::read(own.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v["version"].as_str().map(String::from))?;
    link.version.as_ref().is_none_or(|v| *v == version).then_some(own)
}

/// The pinned runtime version (`BITX_BIT_RUNTIME` overrides).
pub fn bit_runtime_version() -> String {
    std::env::var("BITX_BIT_RUNTIME").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "2.2.164".to_string())
}

/// Envs whose components run on Bit's framework: anything but the plain core node/react envs.
fn uses_bit_framework(env: &str) -> bool {
    let bare = env.split('@').next().unwrap_or(env);
    !matches!(bare, "teambit.harmony/node" | "teambit.react/react")
}

/// A component's env as the workspace configures it now (`scope/name`, its version when known): status's - .bitmap's
/// config, variants, component.json over the stored Version's, as legacy loads it (`bitx env set x env@1.0.0` before a
/// snap is that version) - its version from the stored Version when the config names that env without one; the stored
/// Version's env when status has none. A component on another version of an env than the rest has its own env root
/// and its own peer policy by this, as legacy loads and installs each env version a component uses.
fn configured_env(c: &WsComponent, st: Option<&crate::status::ComponentStatus>) -> Option<(String, Option<String>)> {
    let stored = c.version.as_ref().and_then(env_with_version);
    match st.and_then(|st| st.issues.env.as_deref()) {
        Some(e) => {
            let (id, ver) = ComponentId::parse_scoped(e);
            let id = id.to_string();
            let ver = ver.filter(|v| !v.is_empty()).or_else(|| stored.filter(|(s, _)| *s == id).map(|(_, v)| v));
            Some((id, ver))
        }
        None => stored.map(|(e, v)| (e, Some(v))),
    }
}

/// The component's env as (`scope/name`, version), from the envs aspect data and the env's extension entry.
pub fn env_with_version(v: &Version) -> Option<(String, String)> {
    let env = v.env()?.split('@').next()?.to_string();
    let ext = v.value["extensions"].as_array()?.iter().find(|e| ext_id(e).as_deref() == Some(env.as_str()))?;
    let ver = ext["extensionId"]["version"].as_str()?;
    Some((env, ver.to_string()))
}

/// What needs resolving: each component's declared packages (name, range) that nothing installed
/// provides, and imports with no version anywhere (`latest`; also returned per component dir, to record).
#[allow(clippy::type_complexity)]
/// Dependencies of the workspace itself: workspace.jsonc's dependency-resolver policy and the root package.json
/// (in a .bitmap workspace as legacy's root policy, [`root_package_json_policy`]; in manifest mode the repo's tools,
/// like typescript or eslint). Components and workspace links aren't packages to install.
fn workspace_root_deps(ws: &Workspace, ws_packages: &HashMap<String, &WsComponent>) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if let Some(cfg) = ws.config()? {
        for (name, range) in cfg["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"].as_object().into_iter().flatten() {
            if let Some(r) = range.as_str() {
                out.insert(name.clone(), r.to_string());
            }
        }
        // the generator's envs, as legacy's addConfiguredGeneratorEnvsToWorkspacePolicy adds them (the policy's own
        // range wins): core envs and workspace components aside
        for (name, range) in generator_env_packages(ws, &cfg) {
            if !ws_packages.contains_key(&name) {
                out.entry(name).or_insert(range);
            }
        }
    }
    // a .bitmap workspace's root package.json is policy too, over workspace.jsonc's (legacy's root policy)
    for (name, range) in root_package_json_policy(ws) {
        if !ws_packages.contains_key(&name) {
            out.insert(name, range);
        }
    }
    if ws.is_manifest_mode() {
        if let Some(pj) = fs::read_to_string(ws.root.join("package.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            for key in ["dependencies", "devDependencies", "optionalDependencies"] {
                for (name, range) in pj[key].as_object().into_iter().flatten() {
                    let Some(r) = range.as_str() else { continue };
                    if ["workspace:", "link:", "file:"].iter().any(|p| r.starts_with(p)) || ws_packages.contains_key(name) {
                        continue;
                    }
                    out.entry(name.clone()).or_insert_with(|| crate::workspace::manifest::resolve_catalog(&ws.root, name, r));
                }
            }
        }
    }
    Ok(out)
}

/// A .bitmap workspace's root package.json dependencies, as legacy's root policy has them
/// ([`crate::workspace::root_package_json_policy`]): installed at the root whether a component imports them or not,
/// as legacy's install does.
pub(crate) fn root_package_json_policy(ws: &Workspace) -> BTreeMap<String, String> {
    crate::workspace::root_package_json_policy(&ws.root).0
}

/// [`root_package_json_policy`]'s peerDependencies (legacy's root peer policy).
fn root_package_json_peers(ws: &Workspace) -> BTreeMap<String, String> {
    crate::workspace::root_package_json_policy(&ws.root).1
}

/// The packages of the envs workspace.jsonc configures for the generator (`teambit.generator/generator.envs`) and
/// their versions: the one the id carries, else one the config gives that env elsewhere (`<env>@<version>` as an
/// aspect / variant key), else the latest (legacy resolveEnvIdWithPotentialVersionForConfig). Core envs aside.
fn generator_env_packages(ws: &Workspace, cfg: &Value) -> Vec<(String, String)> {
    let own: HashSet<String> = ws.bitmap().map(|b| b.entries.iter().map(|e| e.id().to_string()).collect()).unwrap_or_default();
    let mut keys: Vec<String> = Vec::new();
    let mut walk = vec![cfg];
    while let Some(v) = walk.pop() {
        if let Some(o) = v.as_object() {
            for (k, child) in o {
                keys.push(k.clone());
                walk.push(child);
            }
        }
    }
    crate::generator::configured_envs(Some(cfg))
        .into_iter()
        .filter_map(|env| {
            let (id, ver) = match env.rsplit_once('@').filter(|(i, _)| !i.is_empty()) {
                Some((i, v)) => (i.to_string(), v.to_string()),
                None => (env.clone(), String::new()),
            };
            if crate::deps::core_aspects::is_core_env(&id) || own.contains(&id) {
                return None;
            }
            let ver = if ver.is_empty() { keys.iter().find_map(|k| k.strip_prefix(&format!("{id}@")).map(String::from)).unwrap_or_else(|| "*".into()) } else { ver };
            Some((crate::deps::detect::component_package_name(&ComponentId::parse_scoped(&id).0), ver))
        })
        .collect()
}

/// `id` with `peers` (name → version) added to its peer groups, each name once: a group it already has for one of
/// those names gives way (`jest@29.7.0(@types/node@12.20.4)` with @mdx-js/react and @types/node →
/// `jest@29.7.0(@mdx-js/react@1.6.22)(@types/node@12.20.4)`, never @types/node twice, which pnpm never names). The
/// groups are sorted, as pnpm sorts a suffix's peers (and optional_peers names its variants): the same peers name the
/// same variant whatever the id it started from - `x(@types/node@22)` given @babel/core and `x(@babel/core@7)` given
/// @types/node are both `x(@babel/core@7)(@types/node@22)`, one node, not two.
fn with_peer_groups(id: &str, peers: &BTreeMap<String, String>) -> String {
    let (base, groups) = peers::split_node_id(id);
    let kept = groups.into_iter().filter(|g| parse_node_id(peers::split_node_id(g).0).is_none_or(|(n, _)| !peers.contains_key(&n))).map(String::from);
    let sorted: BTreeSet<String> = kept.chain(peers.iter().map(|(q, v)| format!("{q}@{v}"))).collect();
    let mut out = base.to_string();
    for g in sorted {
        out.push_str(&format!("({g})"));
    }
    out
}

/// A component's own dependencies on components outside the workspace (runtime and dev - a peer is the workspace's):
/// (package name, the version as a package: a snap's is `0.0.0-<hash>`). As pinned as a package it declares at an exact
/// version - the workspace policy's version aside, unless the component's config sets one.
fn own_component_pins<'a>(
    st: &'a crate::status::ComponentStatus,
    ws_packages: &'a HashMap<String, &WsComponent>,
    root_deps: &'a BTreeMap<String, String>,
) -> impl Iterator<Item = (String, String)> + 'a {
    st.issues
        .ordered
        .components
        .iter()
        .filter(|d| d.peer_range.is_none() && !d.version.is_empty() && !ws_packages.contains_key(&d.package_name))
        .filter(|d| !root_deps.contains_key(&d.package_name) || st.issues.ordered.policy.iter().any(|p| p.name == d.package_name && p.source == "config"))
        .map(|d| (d.package_name.clone(), if crate::hash::is_hash(&d.version) { format!("0.0.0-{}", d.version) } else { d.version.clone() }))
}

/// Whether a component gets this package from its env's root in a `rootComponents` workspace ([`EnvRoots`]): legacy
/// installs each env's root (`.bit_roots/<env>`, install.main.runtime `_getEnvManifests`) with the env's own peers at
/// their `version` - not the workspace policy's - and injects the components there, so a component's env peers and
/// what an env's own policy gives it are the env's, whatever the workspace root has: an env peering user-event ^13.5.0
/// gives its components 13.5.0 beside a policy's ^14.6.1 at the root, and a stock env peering react ^18 gives its
/// components react 18 beside another env's ~19.2 at the root.
fn from_env_root(p: &crate::workspace::manifest_deps::OrderedPackageDep, env_roots: bool) -> bool {
    env_roots && ((p.source == "env" && p.lifecycle == "peer") || p.source == "env-own")
}

/// `rootComponents` (an installer bitx lays out itself - pnpm's engine resolves its importers on its own): components get
/// their env peers from their env's root ([`from_env_root`]), at the env's `version` for them - what the root installs
/// (`_getEnvDependencies`), not the `supportedRange` the component records as its peer.
struct EnvRoots {
    on: bool,
    /// the component's env (status' `env@version`) → its env.jsonc peers' `version`s that are ranges (not `+`/`-`);
    /// None: not installed yet (nor in bit.lock's store entries) - unread. Ordered maps: a component's peer set
    /// ([`EnvRoots::peer_set`]) is walked in its order, and the variants that walk names depend on that order (a
    /// HashMap's changes from run to run: the same install planned `x(@types/node@22)(@babel/core@7)` once and
    /// `x(@babel/core@7)(@types/node@22)` the next, two nodes for one package)
    versions: BTreeMap<String, Option<BTreeMap<String, String>>>,
}

/// An env.jsonc policy's peers at their `version`, where it's a range (not `+`/`-`): name → version.
fn env_peer_versions(policy: &Value) -> BTreeMap<String, String> {
    policy["peers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some((e["name"].as_str()?.to_string(), e["version"].as_str()?.to_string())))
        .filter(|(_, v)| range::Range::parse(v).is_some())
        .collect()
}

impl EnvRoots {
    fn read(ws: &Workspace, report: &crate::status::StatusReport) -> Result<EnvRoots> {
        let on = !pnpm_lock::enabled(ws.config()?.as_ref()) && ws.config()?.is_some_and(|c| c["teambit.dependencies/dependency-resolver"]["rootComponents"] == true);
        let mut versions: BTreeMap<String, Option<BTreeMap<String, String>>> = BTreeMap::new();
        if on {
            let nm = ws.root.join("node_modules");
            let integrity = lock_integrity(ws);
            for env in report.components.iter().filter_map(|st| st.issues.env.as_deref()) {
                let (id, ver) = env.rsplit_once('@').unwrap_or((env, ""));
                // (core envs' peers come with Bit's runtime)
                if versions.contains_key(env) || crate::deps::core_aspects::is_core_env(id) {
                    continue;
                }
                // (an env that's there without an env.jsonc - one configured in code - gives no peers this way: read,
                // with none; only one not installed yet is unread)
                let peers = env_peer_policy(ws, &nm, id, ver, &integrity).map(|p| env_peer_versions(&p)).or_else(|| env_package_present(ws, &nm, id, ver, &integrity).then(BTreeMap::new));
                versions.insert(env.to_string(), peers);
            }
        }
        Ok(EnvRoots { on, versions })
    }

    /// The envs not installed yet, read from the package store (fetched there by `dir_of`: (package, version) → its
    /// directory), so the install that installs them plans their components' peers in the same pass (as
    /// env_peers_to_root does for the root's).
    fn read_from_store(&mut self, dir_of: &dyn Fn(&str, &str) -> Option<PathBuf>) {
        for (env, peers) in self.versions.iter_mut().filter(|(_, p)| p.is_none()) {
            let Some((id, ver)) = env.rsplit_once('@') else { continue };
            let pkg = component_package_name(&ComponentId::parse_scoped(id).0);
            let Some(dir) = dir_of(&pkg, ver) else { continue };
            *peers = Some(env_jsonc_from_store(&dir, dir_of).map(|v| env_peer_versions(&v["policy"])).unwrap_or_default());
        }
    }

    /// Every peer a component's env gives it, at the env's `version` (its env's root has them all): what the packages
    /// it uses peer on resolve to in its context - `@testing-library/react`'s react-dom is its env's 18 beside its react
    /// 18, though the component imports only react.
    fn peer_set(&self, st: &crate::status::ComponentStatus) -> Vec<(String, String)> {
        if !self.on {
            return Vec::new();
        }
        let Some(Some(peers)) = st.issues.env.as_deref().and_then(|e| self.versions.get(e)) else { return Vec::new() };
        peers.iter().map(|(n, v)| (n.clone(), v.clone())).collect()
    }

    /// Each env's peer set by its package (name, version): what its root (`.bit_roots/<env>`) links.
    fn by_package(&self) -> HashMap<(String, String), Vec<(String, String)>> {
        self.versions
            .iter()
            .filter_map(|(env, peers)| {
                let (id, ver) = env.rsplit_once('@')?;
                let pkg = component_package_name(&ComponentId::parse_scoped(id).0);
                Some(((pkg, ver.to_string()), peers.as_ref()?.iter().map(|(n, v)| (n.clone(), v.clone())).collect()))
            })
            .collect()
    }

    /// An env a component uses that couldn't be read (not installed yet): its components are planned as without env
    /// roots, and the install plans once more after installing it (InstallReport::envs_unplanned).
    fn unplanned(&self) -> bool {
        self.versions.values().any(Option::is_none)
    }

    /// The range a component gets `p` at from its env's root (None: not from there, or its env unread): an env peer at
    /// the env's `version`, else (a `+` version) as the component records it.
    fn range(&self, st: &crate::status::ComponentStatus, p: &crate::workspace::manifest_deps::OrderedPackageDep) -> Option<String> {
        if !from_env_root(p, self.on) || p.version.is_empty() || self.unread(st) {
            return None;
        }
        Some(if p.lifecycle == "peer" { self.env_version(st, &p.name).unwrap_or_else(|| p.version.clone()) } else { p.version.clone() })
    }

    fn unread(&self, st: &crate::status::ComponentStatus) -> bool {
        st.issues.env.as_deref().is_some_and(|e| matches!(self.versions.get(e), Some(None)))
    }

    fn env_version(&self, st: &crate::status::ComponentStatus, name: &str) -> Option<String> {
        self.versions.get(st.issues.env.as_deref()?)?.as_ref()?.get(name).cloned()
    }

    /// What a component gets from its env's root: (name, range) - its dependencies that come from there, and a peer its
    /// env gives it that it imports but that isn't installed yet (a missing package has no dependency entry - legacy
    /// leaves it out - yet legacy's env root installs it all the same).
    fn entries(&self, st: &crate::status::ComponentStatus) -> Vec<(String, String)> {
        if !self.on || self.unread(st) {
            return Vec::new();
        }
        let mut out: Vec<(String, String)> = st.issues.ordered.packages.iter().filter_map(|p| Some((p.name.clone(), self.range(st, p)?))).collect();
        for name in &st.issues.missing_packages {
            if st.issues.ordered.packages.iter().any(|p| p.name == *name) {
                continue;
            }
            if let Some(p) = st.issues.ordered.policy.iter().find(|p| p.name == *name && p.source == "env" && p.lifecycle == "peer" && range::Range::parse(&p.version).is_some()) {
                out.push((name.clone(), self.env_version(st, name).unwrap_or_else(|| p.version.clone())));
            }
        }
        out
    }
}

/// Each component's own declared package ranges (component, name, range as declared, parsed), for what the workspace policy doesn't
/// decide (its range, unless the component's config pins one) - peers, workspace components and specs that aren't
/// semver ranges (tags, urls, aliases) left out. With `env_roots`, what it gets from its env's root ([`from_env_root`])
/// is its own too, peers and policy-listed packages included.
fn own_ranges(
    report: &crate::status::StatusReport,
    comps: &[WsComponent],
    ws_packages: &HashMap<String, &WsComponent>,
    root_deps: &BTreeMap<String, String>,
    env_roots: &EnvRoots,
) -> Vec<(ComponentId, String, String, range::Range)> {
    let ids: HashSet<&ComponentId> = comps.iter().map(|c| &c.id).collect();
    let mut out = Vec::new();
    for st in report.components.iter().filter(|st| ids.contains(&st.id)) {
        let mut seen: HashSet<&str> = HashSet::new();
        for p in &st.issues.ordered.packages {
            let env_root = env_roots.range(st, p);
            if p.version.is_empty() || (p.lifecycle == "peer" && env_root.is_none()) || ws_packages.contains_key(&p.name) || (root_deps.contains_key(&p.name) && p.source != "config" && env_root.is_none()) {
                continue;
            }
            let version = env_root.unwrap_or_else(|| p.version.clone());
            if let Some(r) = range::Range::parse(&version) {
                seen.insert(p.name.as_str());
                out.push((st.id.clone(), p.name.clone(), version, r));
            }
        }
        // (and an env peer it imports that isn't installed yet: its env's root has it all the same)
        let mut late: Vec<(String, String)> = Vec::new();
        for (name, raw) in env_roots.entries(st) {
            if !seen.contains(name.as_str()) && !ws_packages.contains_key(&name) {
                late.push((name, raw));
            }
        }
        // (its component dependencies outside the workspace: exact versions, as its packages' pins)
        for (name, version) in own_component_pins(st, ws_packages, root_deps) {
            if seen.contains(name.as_str()) {
                continue;
            }
            if let Some(r) = range::Range::parse(&version) {
                out.push((st.id.clone(), name, version, r));
            }
        }
        for (name, raw) in late {
            if let Some(r) = range::Range::parse(&raw) {
                out.push((st.id.clone(), name, raw, r));
            }
        }
    }
    out
}

/// Per package the components declare with different ranges (dependencies, dev and peer, as legacy's component
/// manifests have them): the range legacy's root manifest gives it (legacy_manifests::root_range). Not a package the
/// workspace policy declares: legacy's root keeps the policy's range (dedupe's preserved root policy), and a component
/// pinning another version gets its own copy (root components: react 16 in one app's root, the policy's 17 in another's).
fn legacy_root_ranges(
    report: &crate::status::StatusReport,
    comps: &[WsComponent],
    ws_packages: &HashMap<String, &WsComponent>,
    root_deps: &BTreeMap<String, String>,
) -> HashMap<String, String> {
    let ids: HashSet<&ComponentId> = comps.iter().map(|c| &c.id).collect();
    let mut by_name: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for st in report.components.iter().filter(|st| ids.contains(&st.id)) {
        for p in st.issues.ordered.packages.iter().filter(|p| !p.version.is_empty() && !ws_packages.contains_key(&p.name) && !root_deps.contains_key(&p.name)) {
            by_name.entry(p.name.as_str()).or_default().push(p.version.as_str());
        }
    }
    by_name
        .into_iter()
        .filter(|(_, ranges)| ranges.iter().any(|r| *r != ranges[0]) && ranges.iter().all(|r| range::Range::parse(r).is_some()))
        .map(|(name, ranges)| (name.to_string(), legacy_manifests::root_range(&ranges)))
        .filter(|(_, r)| range::Range::parse(r).is_some() && r != "0.0.0")
        .collect()
}

/// A component whose env isn't loaded or installed yet: its policy (peers, dev dependencies, hidden tooling) and its
/// dev-file patterns aren't known, so what belongs in its package.json can't be told
pub(crate) fn env_unknown(ws: &Workspace, st: &crate::status::ComponentStatus, is_ws_component: &dyn Fn(&str) -> bool) -> bool {
    st.env_not_loaded.is_some()
        || st.issues.env.as_deref().is_some_and(|env| {
            let (id, ver) = ComponentId::parse_scoped(env);
            let bare = id.to_string();
            !crate::deps::core_aspects::is_core_env(&bare)
                && !is_ws_component(&bare)
                && crate::node_resolve::find_package_version(&ws.root.join("node_modules"), &crate::deps::detect::component_package_name(&id), ver.as_deref().unwrap_or("")).is_none()
        })
}

/// Manifest mode: the imports nothing in a component's package.json declares, added in the field each belongs in
/// (`manifest_deps::add_missing`: React the env's peer, a test-only import a dev dependency) - nothing already there
/// touched; the changes, as `install` reports them (`+ clsx ^2.1.1 → packages/button/package.json`)
fn sync_manifest_deps(ws: &Workspace, report: &crate::status::StatusReport, comps: &[WsComponent], resolved: &HashMap<String, String>) -> Result<Vec<String>> {
    use crate::workspace::manifest_deps as md;
    let mut out = Vec::new();
    for st in &report.components {
        let Some(c) = comps.iter().find(|c| c.id == st.id) else { continue };
        // its env not installed yet (the first round of a fresh install): its policy - peers, dev dependencies, what's
        // hidden - isn't known, so nothing is added for it until the round that has it
        if env_unknown(ws, st, &|bare| comps.iter().any(|c| c.id.to_string() == bare)) {
            continue;
        }
        let pj_path = ws.root.join(&c.root_dir).join("package.json");
        let Some(pj) = fs::read(&pj_path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
        // no dependency fields: Bit manages them - computed, installed, recorded; never written here
        if md::bit_managed(&pj) {
            continue;
        }
        let mut wanted = md::wanted(&st.issues.ordered.packages, &st.issues.ordered.imported, &st.issues.ordered.imported_runtime, &|n| resolved.get(n).cloned());
        md::without_ancestor_provided(&mut wanted, &pj, &md::ancestor_package_jsons(&ws.root, &ws.root.join(&c.root_dir)));
        let (new_pj, changes) = md::add_missing(&pj, &wanted);
        if !changes.is_empty() {
            fs::write(&pj_path, format!("{}\n", crate::json::stringify_indent(&new_pj, 2)?))?;
            out.extend(changes.iter().map(|ch| format!("{} → {}/package.json", md::describe(ch), c.root_dir)));
        }
    }
    Ok(out)
}

fn wanted_packages(
    report: &crate::status::StatusReport,
    comps: &[WsComponent],
    root_votes: &BTreeMap<String, BTreeMap<String, usize>>,
    ws_packages: &HashMap<String, &WsComponent>,
    root_deps: &BTreeMap<String, String>,
    known: &[&String],
    legacy_root_ranges: &HashMap<String, String>,
    repo_locked: &HashMap<String, String>,
    env_rooted: &EnvRoots,
) -> (Vec<(String, String)>, BTreeMap<String, Vec<String>>, HashSet<(String, String)>, HashSet<(String, String)>) {
    let dirs: HashMap<&ComponentId, &str> = comps.iter().map(|c| (&c.id, c.root_dir.as_str())).collect();
    let mut wanted: BTreeMap<String, String> = BTreeMap::new();
    // a component's own range no root version and nothing installed satisfies (the root holds another major a
    // stored graph voted for): resolved for it, linked in its node_modules
    let mut extras: BTreeSet<(String, String)> = BTreeSet::new();
    // (the known versions by name, read once: a large workspace has thousands of known ids and of components' ranges -
    // and many components declaring the same range, judged once)
    let mut known_versions: HashMap<String, Vec<String>> = HashMap::new();
    for id in known {
        if let Some((n, v)) = parse_node_id(id) {
            known_versions.entry(n).or_default().push(v);
        }
    }
    let mut judged: HashSet<(String, String)> = HashSet::new();
    for (_, name, raw, r) in own_ranges(report, comps, ws_packages, root_deps, env_rooted) {
        let Some(votes) = root_votes.get(&name) else { continue };
        if !judged.insert((name.clone(), raw.clone())) {
            continue;
        }
        let fits = |v: &str| crate::semver::Semver::parse(v).is_some_and(|v| r.satisfies(&v));
        if votes.keys().any(|id| parse_node_id(id).is_some_and(|(n, v)| n == name && fits(&v))) || known_versions.get(&name).is_some_and(|vs| vs.iter().any(|v| fits(v))) {
            continue;
        }
        extras.insert((name.clone(), raw));
    }
    // ...and every peer a component's env root gives it (EnvRoots::peer_set) where its env's version can differ from
    // the root's - envs disagreeing on it (no env version goes to the root then: mergeEnvPeersToRoot), or the workspace
    // policy listing another range - resolved for it: what the packages it uses peer on resolve to in its context
    // (always, not only when nothing installed satisfies it: a version only bit.lock has, nothing else wanting it, is
    // pruned)
    let ids: HashSet<&ComponentId> = comps.iter().map(|c| &c.id).collect();
    let mut env_versions_of: HashMap<&str, HashSet<&str>> = HashMap::new();
    for peers in env_rooted.versions.values().flatten() {
        for (n, v) in peers {
            env_versions_of.entry(n.as_str()).or_default().insert(v.as_str());
        }
    }
    // (never the root's: an env's root is its components', the workspace root's versions are the workspace's - added
    // last, so a pair the root wants itself stays the root's)
    let mut env_set_extras: BTreeSet<(String, String)> = BTreeSet::new();
    for st in report.components.iter().filter(|st| ids.contains(&st.id)) {
        for (name, raw) in env_rooted.peer_set(st) {
            let disagree = env_versions_of.get(name.as_str()).is_some_and(|vs| vs.len() > 1);
            let beside_policy = root_deps.get(&name).is_some_and(|r| *r != raw);
            if !ws_packages.contains_key(&name) && (disagree || beside_policy) {
                env_set_extras.insert((name, raw));
            }
        }
    }
    let mut missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // a capsule install (bitx sign): a component's own peers installed too, as legacy's capsule install has them
    // (pnpm's auto-install-peers for the capsule's package) - its spec importing a peer compiles
    let peers_too = capsule_install();
    // a component's peer nothing else provides (no root version, no policy, no env, no component depending on it):
    // installed at the root at the component's range, as legacy's pnpm install does it (auto-install-peers) -
    // a design system whose components all peer @emotion/styled gets it, else none of them compiles
    let mut unprovided_peers: BTreeMap<String, String> = BTreeMap::new();
    for st in &report.components {
        let Some(dir) = dirs.get(&st.id) else { continue };
        for p in &st.issues.ordered.packages {
            if p.version.is_empty() || ws_packages.contains_key(&p.name) || root_votes.contains_key(&p.name) {
                continue;
            }
            if p.lifecycle == "peer" && !peers_too {
                if !root_deps.contains_key(&p.name) {
                    unprovided_peers.entry(p.name.clone()).or_insert_with(|| p.version.clone());
                }
                continue;
            }
            wanted.entry(p.name.clone()).or_insert_with(|| legacy_root_ranges.get(&p.name).cloned().unwrap_or_else(|| p.version.clone()));
        }
        // dependencies on components outside the workspace, as their packages (a component without a
        // stored graph has them nowhere else): a tag as is, a snap as 0.0.0-<hash>
        for c in st.issues.ordered.components.iter().filter(|c| c.peer_range.is_none() && !c.version.is_empty()) {
            if ws_packages.contains_key(&c.package_name) {
                continue;
            }
            let version = if crate::hash::is_hash(&c.version) { format!("0.0.0-{}", c.version) } else { c.version.clone() };
            // the root has (or another component wants) another version: this one is the component's own, resolved
            // for its node_modules - as legacy's capsule installs it from the component's dependencies (a block built
            // against merge-button@0.0.31 when its Version records 0.0.33)
            if root_votes.contains_key(&c.package_name) || wanted.get(&c.package_name).is_some_and(|v| *v != version) {
                let installed = |id: &&String| parse_node_id(peers::split_node_id(id).0).is_some_and(|(n, v)| n == c.package_name && v == version);
                if !known_versions.get(&c.package_name).is_some_and(|vs| vs.contains(&version)) && !root_votes.get(&c.package_name).is_some_and(|votes| votes.keys().any(|id| installed(&id))) {
                    extras.insert((c.package_name.clone(), version));
                }
                continue;
            }
            wanted.entry(c.package_name.clone()).or_insert(version);
        }
        // (missing: not installed - declared ones have their version already)
        for name in &st.issues.missing_packages {
            if ws_packages.contains_key(name) || root_votes.contains_key(name) || st.issues.ordered.packages.iter().any(|p| p.name == *name && !p.version.is_empty()) {
                continue;
            }
            missing.entry(dir.to_string()).or_default().push(name.clone());
            // rootComponents: a peer its env gives it comes from the env's root at the env's range (from_env_root) - not
            // the latest, which envs disagreeing on it (react ^18 in one, ~19.2 in another) would all get
            let env_peer = env_rooted.entries(st).into_iter().find(|(n, _)| n == name).map(|(_, v)| v);
            if let Some(v) = env_peer {
                match wanted.get(name) {
                    None => {
                        wanted.insert(name.clone(), v);
                    }
                    Some(w) if *w != v => {
                        extras.insert((name.clone(), v));
                    }
                    Some(_) => {}
                }
                continue;
            }
            // the version the repo's own lockfile resolves it to (hoisted there: what it runs on), else the latest
            wanted.entry(name.clone()).or_insert_with(|| repo_locked.get(name).map(|v| format!("^{v}")).unwrap_or_else(|| "latest".to_string()));
        }
    }
    // (a component depending on it decides its version; an env's peer or the policy overrides it after)
    for (name, range) in unprovided_peers {
        wanted.entry(name).or_insert(range);
    }
    // a first install (no root version yet): a component's own range the root's wanted one may not give it (its pin
    // 0.0.29, the other components' 2.0.0) is resolved too, for its node_modules - else only the next install has it.
    // (Not one the workspace policy declares: the policy's range is the root's, and a config pin beside it is resolved
    // with it, in install_settled)
    // (what a component gets from its env's root is its own beside the policy's too, and resolved for it when nothing
    // else wants that package yet: from_env_root)
    let from_env: HashSet<(String, String)> = report.components.iter().flat_map(|st| env_rooted.entries(st)).collect();
    for (_, name, raw, r) in own_ranges(report, comps, ws_packages, root_deps, env_rooted) {
        let env_root = from_env.contains(&(name.clone(), raw.clone()));
        if root_votes.contains_key(&name) || (root_deps.contains_key(&name) && !env_root) {
            continue;
        }
        let Some(w) = wanted.get(&name).or_else(|| root_deps.get(&name)) else {
            if env_root {
                extras.insert((name, raw));
            }
            continue;
        };
        if *w == raw || crate::semver::Semver::parse(w).is_some_and(|v| r.satisfies(&v)) {
            continue;
        }
        extras.insert((name, raw));
    }
    let env_only: HashSet<(String, String)> = env_set_extras.into_iter().filter(|(n, raw)| wanted.get(n) != Some(raw) && !extras.contains(&(n.clone(), raw.clone()))).collect();
    extras.extend(env_only.iter().cloned());
    let own_extras: HashSet<(String, String)> = extras.iter().cloned().collect();
    let mut out: Vec<(String, String)> = wanted.into_iter().collect();
    out.extend(extras);
    (out, missing, own_extras, env_only)
}

/// npm's `os` / `cpu` / `libc` fields against the current machine (`!x` excludes). `BITX_PLATFORM=<os>-<cpu>[-<libc>]`
/// (npm's names: `linux-x64-glibc`, `darwin-arm64`) installs as on that platform: a lockfile's stability across
/// machines checked on one.
fn platform_supported(p: &Value) -> bool {
    if let Some(over) = std::env::var("BITX_PLATFORM").ok().filter(|v| !v.is_empty()) {
        let mut parts = over.splitn(3, '-');
        let (os, cpu) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let libc = parts.next().unwrap_or(if os == "linux" { "glibc" } else { "" });
        return platform_matches(p, os, cpu, libc);
    }
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let cpu = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        other => other,
    };
    let libc = if os == "linux" {
        // (the libc the host's Node runs on, never a file's presence: see `host_libc`)
        host_libc::host()
    } else {
        ""
    };
    platform_matches(p, os, cpu, libc)
}

fn platform_matches(p: &Value, os: &str, cpu: &str, libc: &str) -> bool {
    let matches = |field: &str, current: &str| -> bool {
        let Some(list) = p[field].as_array() else { return true };
        let list: Vec<&str> = list.iter().filter_map(|v| v.as_str()).collect();
        if list.is_empty() {
            return true;
        }
        if list.iter().any(|v| v.strip_prefix('!') == Some(current)) {
            return false;
        }
        let positives: Vec<&&str> = list.iter().filter(|v| !v.starts_with('!')).collect();
        positives.is_empty() || (!current.is_empty() && positives.iter().any(|v| **v == current))
    };
    matches("os", os) && matches("cpu", cpu) && matches("libc", libc)
}

pub(crate) fn recorded_package_name(v: &Version) -> Option<String> {
    v.value["extensions"]
        .as_array()?
        .iter()
        .find(|e| ext_id(e).as_deref() == Some("teambit.dependencies/dependency-resolver"))
        .and_then(|e| e["data"]["packageName"].as_str().map(String::from))
}

/// Materialize a stored package at `dest`: one APFS clonefile of the whole tree on macOS (copy-on-write,
/// instant, no extra disk), else hard links per file.
fn link_tree(src: &Path, dest: &Path) -> Result<()> {
    if let Some(p) = dest.parent() {
        fs::create_dir_all(p)?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let (s, d) = (CString::new(src.as_os_str().as_bytes())?, CString::new(dest.as_os_str().as_bytes())?);
        // CLONE_NOFOLLOW | CLONE_NOOWNERCOPY
        if unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0x0001 | 0x0002) } == 0 {
            let _ = fs::remove_file(dest.join(".complete"));
            return Ok(());
        }
        if dest.join("package.json").exists() {
            return Ok(()); // raced with another node of the same package
        }
    }
    let tmp = dest.with_extension(format!("tmp{}", uuid::Uuid::new_v4().simple()));
    link_files(src, &tmp, true)?;
    fs::create_dir_all(&tmp)?;
    if let Some(p) = dest.parent() {
        fs::create_dir_all(p)?;
    }
    if fs::rename(&tmp, dest).is_err() {
        let _ = fs::remove_dir_all(&tmp);
    }
    Ok(())
}

/// `src`'s files hard-linked (copied where a hard link fails) at the same paths under `out`; the store's `.complete`
/// marker left out. A directory is made once, before its first file (one with no files isn't made): a
/// `create_dir_all` per file cost two more system calls per file, which on Windows added up across a store's
/// hundreds of thousands of files.
fn link_files(src: &Path, out: &Path, top: bool) -> Result<()> {
    let mut made = false;
    for e in fs::read_dir(src).with_context(|| src.display().to_string())? {
        let e = e?;
        let ft = e.file_type()?;
        let name = e.file_name();
        if ft.is_dir() {
            link_files(&e.path(), &out.join(&name), false)?;
        } else if ft.is_file() {
            if top && name == ".complete" {
                continue;
            }
            if !made {
                fs::create_dir_all(out)?;
                made = true;
            }
            let (from, to) = (e.path(), out.join(&name));
            if fs::hard_link(&from, &to).is_err() {
                fs::copy(&from, &to)?;
            }
        }
    }
    Ok(())
}

/// The proxies bitx resolved (npm's config, the environment, workspace.jsonc, Bit's config), for pnpm's engine;
/// None leaves it its own.
#[cfg(feature = "pnpm")]
fn pnpm_proxy_config(n: &network::Network) -> Value {
    if n.https_proxy.is_none() && n.http_proxy.is_none() {
        return Value::Null;
    }
    json!({
        "httpsProxy": n.https_proxy.as_ref().map(|(p, _)| p),
        "httpProxy": n.http_proxy.as_ref().map(|(p, _)| p),
        "noProxy": n.no_proxy.as_ref().map(|(l, _)| l.join(",")),
    })
}

/// TLS and concurrency settings bitx resolved, for pnpm's engine (its TLS is replaced as a whole: all of them, or
/// none to leave it its own).
#[cfg(feature = "pnpm")]
fn pnpm_network_config(n: &network::Network) -> Value {
    if n.strict_ssl.is_none() && n.ca.is_empty() && n.concurrency.is_none() {
        return Value::Null;
    }
    let ca: Vec<String> = n.ca.iter().map(|(pem, _)| String::from_utf8_lossy(pem).into_owned()).collect();
    json!({
        "strictSsl": n.strict_ssl.as_ref().map(|(b, _)| *b),
        "ca": if ca.is_empty() { Value::Null } else { json!(ca) },
        "networkConcurrency": n.concurrency.as_ref().map(|(c, _)| *c),
    })
}

/// Without pnpm's engine (built without the `pnpm` feature): install stops before planning (above), so never reached.
#[cfg(not(feature = "pnpm"))]
fn pnpm_layout(_ws: &Workspace, _nm: &Path, _regs: &Registries, _plan: &pnpm_lock::Plan, _frozen: bool) -> Result<bool> {
    bail!("this bitx build doesn't include pnpm's engine (build with --features pnpm)")
}

/// pnpm mode's fetch and layout: the plan as the workspace's pnpm-lock.yaml, installed by pnpm's engine as it is
/// (frozen). Where pnpm names a .pnpm entry differently, bitx's name links to it: the paths the rest of the install
/// and bitx's tools use. Returns whether pnpm-lock.yaml changed.
#[cfg(feature = "pnpm")]
fn pnpm_layout(ws: &Workspace, nm: &Path, regs: &Registries, plan: &pnpm_lock::Plan, frozen: bool) -> Result<bool> {
    let (lock, manifests) = pnpm_lock::lockfile(plan);
    // BITX_PNPM_GVS=1 (experiment): pnpm's global virtual store - each package once per machine, linked from here
    let gvs = std::env::var_os("BITX_PNPM_GVS").is_some();
    let extra_links = lock["importers"][pnpm_lock::EXTRA_IMPORTER]["dependencies"].clone();
    // BITX_DEBUG_PNPM_LOCK=1: each pass's bitx packages, to check what pnpm-lock.yaml reads back
    if std::env::var_os("BITX_DEBUG_PNPM_LOCK").is_some() {
        let n = (0..).find(|i| !nm.join(format!(".bitx-pnpm-packages-{i}.json")).exists()).unwrap_or(0);
        fs::write(nm.join(format!(".bitx-pnpm-packages-{n}.json")), serde_json::to_vec(&json!({ "packages": plan.packages }))?)?;
    }
    let written = if frozen {
        let want = bit_pnpm::lockfile_yaml(lock).map_err(|e| anyhow::anyhow!("{e}"))?;
        if fs::read_to_string(ws.root.join(pnpm_lock::PNPM_LOCK)).ok().as_deref() != Some(want.as_str()) {
            bail!("pnpm-lock.yaml is out of date: run {BIT} install and commit it");
        }
        false
    } else {
        let written = bit_pnpm::write_lockfile(&ws.root, lock).map_err(|e| anyhow::anyhow!("{e}"))?;
        if std::env::var_os("BITX_DEBUG_PNPM_LOCK").is_some() {
            let n = (0..).find(|i| !nm.join(format!(".bitx-pnpm-lock-{i}")).exists()).unwrap_or(0);
            fs::create_dir_all(nm.join(format!(".bitx-pnpm-lock-{n}")))?;
            fs::copy(ws.root.join(pnpm_lock::PNPM_LOCK), nm.join(format!(".bitx-pnpm-lock-{n}")).join(pnpm_lock::PNPM_LOCK))?;
        }
        crate::workspace::manifest::drop_packages(&ws.root)?;
        written
    };
    let pnpm = nm.join(".pnpm");
    // bitx's names from the last install go (pnpm's engine keeps .pnpm by its own records)
    for e in fs::read_dir(&pnpm).into_iter().flatten().flatten() {
        if e.file_type().is_ok_and(|t| t.is_symlink()) {
            crate::platform::remove_link(&e.path());
        }
    }
    let (registries, auth) = regs.pnpm_config();
    let root = ws.root.display().to_string();
    let projects: Vec<Value> = manifests
        .into_iter()
        .map(|(dir, manifest)| json!({ "rootDir": if dir == "." { root.clone() } else { ws.root.join(dir).display().to_string() }, "manifest": manifest }))
        .collect();
    let options: bit_pnpm::InstallOptions = serde_json::from_value(json!({
        "dir": root,
        "projects": projects,
        "registries": registries,
        "authHeaderByUri": auth,
        "nodeLinker": "isolated",
        "hoistPattern": ["*"],
        // legacy's (see public_hoist)
        "publicHoistPattern": public_hoist::patterns(&ws.root),
        "autoInstallPeers": true,
        "excludeLinksFromLockfile": false,
        // like bitx's installer: no package scripts
        "ignoreScripts": true,
        "enableGlobalVirtualStore": gvs,
        "proxyConfig": pnpm_proxy_config(regs.network()),
        "networkConfig": pnpm_network_config(regs.network()),
    }))?;
    bit_pnpm::install_frozen(options).map_err(|e| anyhow::anyhow!("pnpm: {e}"))?;
    if gvs {
        // where each node landed in the global store: followed from the importers' links along the plan's edges,
        // then bitx's .pnpm names link there (the paths the rest of the install and bitx's tools use)
        fs::create_dir_all(&pnpm)?;
        let nm_of = |pkg_dir: &Path, name: &str| -> PathBuf {
            let mut d = pkg_dir.to_path_buf();
            for _ in name.split('/') {
                d.pop();
            }
            d
        };
        let mut queue: Vec<(String, PathBuf)> = Vec::new();
        for (name, n) in plan.root_choice {
            if let Ok(p) = nm.join(name).canonical() {
                queue.push((n.to_string(), p));
            }
        }
        for (alias, dep) in extra_links.as_object().into_iter().flatten() {
            if let (Some(n), Ok(p)) = (dep["version"].as_str(), nm.join(".bitx-pnpm/node_modules").join(alias).canonical()) {
                queue.push((n.to_string(), p));
            }
        }
        let mut dir_of: HashMap<String, PathBuf> = HashMap::new();
        while let Some((n, pkg_dir)) = queue.pop() {
            if dir_of.contains_key(&n) {
                continue;
            }
            let Some((name, _)) = parse_node_id(&n) else { continue };
            let deps_dir = nm_of(&pkg_dir, &name);
            for dep in plan.edges.get(&n).into_iter().flatten() {
                if !plan.nodes.contains(dep) || dir_of.contains_key(dep) {
                    continue;
                }
                let Some(link) = pnpm_lock::link_name(plan.aliases, &n, dep) else { continue };
                if let Ok(p) = deps_dir.join(&link).canonical() {
                    queue.push((dep.clone(), p));
                }
            }
            dir_of.insert(n, pkg_dir);
        }
        for (n, pkg_dir) in &dir_of {
            let Some((name, _)) = parse_node_id(n) else { continue };
            if let Some(container) = nm_of(pkg_dir, &name).parent() {
                symlink_relative(container, &pnpm.join(node_dir(n)))?;
            }
        }
        if std::env::var_os("BITX_DEBUG").is_some() {
            eprintln!("global virtual store: {} of {} nodes located", dir_of.len(), plan.nodes.len());
        }
        // the global store is shared by every project: bitx writes nothing into it (packages there can't link a
        // workspace component)
        return Ok(written);
    }
    for n in plan.nodes {
        let (ours, theirs) = (node_dir(n), bit_pnpm::virtual_store_name(n));
        if ours != theirs && pnpm.join(&theirs).is_dir() {
            symlink_relative(&pnpm.join(&theirs), &pnpm.join(&ours))?;
        }
    }
    // a package's dependency on a workspace component: the component's link (the lockfile leaves it out)
    for n in plan.nodes {
        for dep in plan.edges.get(n).into_iter().flatten() {
            let Some((dep_name, _)) = parse_node_id(dep) else { continue };
            if plan.ws_packages.contains(&dep_name) && !plan.nodes.contains(dep) {
                let link = pnpm_lock::link_name(plan.aliases, n, dep).unwrap_or(dep_name.clone());
                symlink_relative(&nm.join(&dep_name), &pnpm.join(node_dir(n)).join("node_modules").join(link))?;
            }
        }
    }
    Ok(written)
}

/// Where the global virtual store is, when it's on: `BITX_VIRTUAL_STORE`, else `virtual` inside the package store
/// (`BITX_STORE`, `~/.bitx/store`). Its files are hard links into the package store, and hard links don't cross
/// filesystems (two mounts of one NFS export are two filesystems too): inside the store they share one by default.
/// On with `BITX_GVS=1` or a `BITX_VIRTUAL_STORE`; `BITX_GVS=0` turns it off either way. CI sets
/// `BITX_VIRTUAL_STORE` on its shared cache volume, so every job reuses what any job built.
pub fn global_virtual_store_root() -> Option<PathBuf> {
    let flag = std::env::var_os("BITX_GVS");
    if flag.as_deref() == Some(std::ffi::OsStr::new("0")) {
        return None;
    }
    if let Some(dir) = std::env::var_os("BITX_VIRTUAL_STORE").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    flag?;
    let store = crate::platform::store_dir();
    Some(store.join("virtual"))
}

/// The global virtual store: each node, wired to its exact dependencies, built once in
/// `<root>/<hash>/node_modules/<name>` - keyed by its whole dependency subtree, so projects (and CI jobs sharing the
/// root) share it - and the workspace's `.pnpm/<node>` links there. Nodes that reach a workspace component (linked
/// per workspace), a package not in the store, or one in `built` (its install scripts run: they write into its
/// directory) stay local. Returns the nodes made global.
///
/// Many processes may build into one root at once (CI pods on a shared volume): a node is built in a temporary
/// sibling and renamed into place whole, so a node directory that exists is complete; whoever loses the rename uses
/// the winner's.
#[allow(clippy::too_many_arguments)]
fn global_virtual_store(
    root: &Path,
    nm: &Path,
    nodes: &BTreeSet<String>,
    edges: &BTreeMap<String, BTreeSet<String>>,
    aliases: &HashMap<(String, String), String>,
    versions: &BTreeMap<(String, String), String>,
    store: &Store,
    ws_packages: &HashMap<String, &WsComponent>,
    foreign: &HashSet<String>,
    built: &HashSet<&str>,
) -> Result<HashSet<String>> {
    let pnpm = nm.join(".pnpm");
    // each node's links: (link name, dependency node), as the per-workspace layout makes them
    let link_name = |n: &str, dep: &str| -> Option<String> {
        let pkg_id = n.split('(').next().unwrap_or(n);
        let (dep_name, _) = parse_node_id(dep)?;
        Some(
            aliases
                .get(&(pkg_id.to_string(), dep.to_string()))
                .or_else(|| aliases.get(&(n.to_string(), dep.to_string())))
                .or_else(|| aliases.get(&(pkg_id.to_string(), dep.split('(').next().unwrap_or(dep).to_string())))
                .cloned()
                .unwrap_or(dep_name),
        )
    };
    let mut links: HashMap<&str, Vec<(String, &str)>> = HashMap::new();
    let mut local: HashSet<&str> = HashSet::new();
    for n in nodes {
        let (name, ver) = parse_node_id(n).unwrap_or_default();
        let in_store = versions.get(&(name, ver)).and_then(|i| store.path_for(i).ok()).is_some_and(|p| p.join(".complete").exists());
        if !in_store || built.contains(n.as_str()) {
            local.insert(n);
        }
        let mut l = Vec::new();
        for dep in edges.get(n).into_iter().flatten() {
            let Some((dep_name, dep_ver)) = parse_node_id(dep) else { continue };
            if foreign.contains(&format!("{dep_name}@{dep_ver}")) {
                continue;
            }
            if nodes.contains(dep) {
                if let Some(link) = link_name(n, dep) {
                    l.push((link, dep.as_str()));
                }
            } else if ws_packages.contains_key(&dep_name) {
                local.insert(n);
            }
        }
        l.sort();
        links.insert(n, l);
    }
    // whatever reaches a local node is local too
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for (n, l) in &links {
        for (_, d) in l {
            dependents.entry(*d).or_default().push(*n);
        }
    }
    let mut stack: Vec<&str> = local.iter().copied().collect();
    while let Some(n) = stack.pop() {
        for d in dependents.get(n).into_iter().flatten() {
            if local.insert(*d) {
                stack.push(*d);
            }
        }
    }
    // a node's key: its subtree, hashed over strongly connected components (dependency cycles) bottom-up
    let ids: Vec<&str> = nodes.iter().map(String::as_str).filter(|n| !local.contains(n)).collect();
    let index: HashMap<&str, usize> = ids.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let succ: Vec<Vec<usize>> = ids.iter().map(|n| links[n].iter().filter_map(|(_, d)| index.get(d).copied()).collect()).collect();
    let comps = tarjan(&succ);
    let mut comp_of = vec![0usize; ids.len()];
    for (c, members) in comps.iter().enumerate() {
        for &m in members {
            comp_of[m] = c;
        }
    }
    // tarjan yields components dependencies-first: each component's successors are already hashed
    let mut comp_hash: Vec<String> = vec![String::new(); comps.len()];
    for (c, members) in comps.iter().enumerate() {
        let mut lines: Vec<String> = Vec::new();
        for &m in members {
            let mut line = ids[m].to_string();
            for (link, d) in &links[ids[m]] {
                line.push_str(&format!(" {link}={d}"));
                if let Some(&j) = index.get(d) {
                    if comp_of[j] != c {
                        line.push_str(&format!("#{}", comp_hash[comp_of[j]]));
                    }
                }
            }
            lines.push(line);
        }
        lines.sort();
        comp_hash[c] = crate::hash::sha1_hex(lines.join("\n").as_bytes());
    }
    let dir_of = |i: usize| -> PathBuf {
        let h = crate::hash::sha1_hex(format!("{}#{}", ids[i], comp_hash[comp_of[i]]).as_bytes());
        root.join(&h[..2]).join(&h[2..24])
    };
    // build what the machine doesn't have yet: files cloned from the store, links within the virtual store
    (0..ids.len()).into_par_iter().try_for_each(|i| -> Result<()> {
        let dir = dir_of(i);
        if dir.join(".complete").exists() {
            return Ok(());
        }
        let n = ids[i];
        let (name, ver) = parse_node_id(n).unwrap_or_default();
        let src = store.path_for(&versions[&(name.clone(), ver)])?;
        let tmp = dir.with_extension(format!("tmp{}", uuid::Uuid::new_v4().simple()));
        link_tree(&src, &tmp.join("node_modules").join(&name))?;
        for (link, d) in &links[n] {
            let (dep_name, _) = parse_node_id(d).unwrap_or_default();
            if let Some(&j) = index.get(d) {
                symlink_relative(&dir_of(j).join("node_modules").join(&dep_name), &tmp.join("node_modules").join(link))?;
            }
        }
        fs::write(tmp.join(".complete"), "")?;
        publish_virtual_node(&tmp, &dir)
    })?;
    // the workspace's .pnpm names link into it
    (0..ids.len()).into_par_iter().try_for_each(|i| -> Result<()> {
        let at = pnpm.join(node_dir(ids[i]));
        if fs::symlink_metadata(&at).is_ok_and(|m| m.is_dir()) {
            fs::remove_dir_all(&at)?;
        }
        symlink_relative(&dir_of(i), &at)
    })?;
    if std::env::var_os("BITX_DEBUG").is_some() {
        eprintln!("global virtual store: {} of {} nodes shared, {} local", ids.len(), nodes.len(), local.len());
    }
    Ok(ids.iter().map(|n| n.to_string()).collect())
}

/// Moves a built virtual-store node from `tmp` to `dir`. A rename onto a directory that has entries fails, so when
/// another process got there first its copy stays and this one goes. Nothing here ever removes or replaces a `dir`
/// that exists: other processes may be reading it, and on a network filesystem a complete one can briefly look
/// otherwise (cached attributes). A failure that leaves no complete `dir` - permissions, a full disk, a `dir` no
/// rename made - is an error, never a link to nothing.
fn publish_virtual_node(tmp: &Path, dir: &Path) -> Result<()> {
    let e = match fs::rename(tmp, dir) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    let _ = fs::remove_dir_all(tmp);
    // (on NFS a rename whose reply was lost is retried and fails though it happened: dir is there, complete)
    if dir.join(".complete").exists() {
        return Ok(());
    }
    anyhow::bail!("global virtual store: placing {}: {e} (remove it if it's left from an interrupted copy)", dir.display())
}

/// Strongly connected components (Tarjan), dependencies before dependents.
fn tarjan(succ: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = succ.len();
    let (mut index, mut low, mut on) = (vec![usize::MAX; n], vec![0; n], vec![false; n]);
    let (mut stack, mut comps, mut next) = (Vec::new(), Vec::new(), 0);
    for start in 0..n {
        if index[start] != usize::MAX {
            continue;
        }
        // iterative DFS: (node, next successor position)
        let mut work: Vec<(usize, usize)> = vec![(start, 0)];
        index[start] = next;
        low[start] = next;
        next += 1;
        stack.push(start);
        on[start] = true;
        while let Some(&mut (v, ref mut pos)) = work.last_mut() {
            if *pos < succ[v].len() {
                let w = succ[v][*pos];
                *pos += 1;
                if index[w] == usize::MAX {
                    index[w] = next;
                    low[w] = next;
                    next += 1;
                    stack.push(w);
                    on[w] = true;
                    work.push((w, 0));
                } else if on[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                work.pop();
                if let Some(&(u, _)) = work.last() {
                    low[u] = low[u].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut comp = Vec::new();
                    while let Some(w) = stack.pop() {
                        on[w] = false;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    comps.push(comp);
                }
            }
        }
    }
    comps
}

/// A directory link (symlink on Unix, junction on Windows).
fn symlink_relative(target: &Path, link: &Path) -> Result<()> {
    crate::platform::link_dir(target, link)
}


/// Manifest mode: `node_modules/.bin/<cmd>` for each workspace package's own `bin` (a repo's build tool kept as a
/// package - radix's `radix-build` -, run by its other packages' scripts), its source file linked, as pnpm links a
/// workspace package's bins
fn link_component_bins(ws: &Workspace, nm: &Path, comps: &[WsComponent]) -> Result<()> {
    if !ws.is_manifest_mode() {
        return Ok(());
    }
    for c in comps {
        let dir = ws.root.join(&c.root_dir);
        let Some(pj) = fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
        let leaf = c.package_name.rsplit('/').next().unwrap_or(&c.package_name).to_string();
        let bins: Vec<(String, String)> = match &pj["bin"] {
            Value::String(s) => vec![(leaf, s.clone())],
            Value::Object(m) => m.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect(),
            _ => Vec::new(),
        };
        for (cmd, rel) in bins {
            let target = dir.join(rel.trim_start_matches("./"));
            if target.is_file() {
                crate::platform::link_bin(&target, &nm.join(".bin"), &cmd)?;
            }
        }
    }
    Ok(())
}

/// `node_modules/.bin/<cmd>` for a root package's `bin` entries.
fn link_bins(nm: &Path, name: &str) -> Result<()> {
    link_bins_with(nm, name, false)
}

/// [`link_bins`] for a publicly hoisted package: only the commands no other package at the root has (pnpm links the
/// root's own dependencies' commands over the hoisted ones).
fn link_free_bins(nm: &Path, name: &str) -> Result<()> {
    link_bins_with(nm, name, true)
}

fn link_bins_with(nm: &Path, name: &str, keep_taken: bool) -> Result<()> {
    let pkg_dir = nm.join(name);
    let Ok(src) = fs::read(pkg_dir.join("package.json")) else { return Ok(()) };
    let Ok(pj) = serde_json::from_slice::<Value>(&src) else { return Ok(()) };
    let mut bins: Vec<(String, String)> = Vec::new();
    match &pj["bin"] {
        Value::String(s) => bins.push((name.rsplit('/').next().unwrap_or(name).to_string(), s.clone())),
        Value::Object(m) => bins.extend(m.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))),
        _ => {}
    }
    // an npm alias (`typescript71`: npm:typescript@7.1) never takes a command another package already has: the
    // workspace's `typescript` keeps `tsc`, as pnpm keeps it
    let alias = pj["name"].as_str().is_some_and(|real| real != name);
    for (cmd, rel) in bins {
        let target = pkg_dir.join(rel.trim_start_matches("./"));
        // (a command whose package is gone - a dangling link - is nobody's)
        let taken = fs::metadata(nm.join(".bin").join(&cmd)).is_ok() || fs::metadata(nm.join(".bin").join(format!("{cmd}.cmd"))).is_ok();
        if (alias || keep_taken) && taken {
            continue;
        }
        crate::platform::link_bin(&target, &nm.join(".bin"), &cmd)?;
    }
    Ok(())
}

/// The top-level folders a package.json's path fields point into (`main`, `module`, `types`, `exports`, `files`,
/// `bin`): `build/legacy/index.cjs` → `build`. Not `.`, `..`, `node_modules` or a pattern's wildcard part.
pub(crate) fn manifest_output_dirs(pj: &Value) -> Vec<String> {
    fn paths(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => out.push(s.clone()),
            Value::Array(a) => a.iter().for_each(|x| paths(x, out)),
            Value::Object(m) => m.values().for_each(|x| paths(x, out)),
            _ => {}
        }
    }
    let mut all = Vec::new();
    for k in ["main", "module", "types", "typings", "exports", "files", "bin", "browser"] {
        paths(&pj[k], &mut all);
    }
    let mut out: Vec<String> = Vec::new();
    for p in all {
        let p = p.trim_start_matches('!').trim_start_matches("./");
        let Some((top, _)) = p.split_once('/') else { continue };
        if top.is_empty() || top == "." || top == ".." || top == "node_modules" || top.contains('*') || out.iter().any(|o| o == top) {
            continue;
        }
        out.push(top.to_string());
    }
    out
}

/// The legacy layout for a workspace component: a directory of symlinks to its source files, its
/// compiled `dist` (kept if present) and a generated package.json.
fn link_component(ws: &Workspace, nm: &Path, ignore: &WorkspaceIgnore, root_dirs: &[String], c: &WsComponent, env_pkg: Option<&Value>) -> Result<()> {
    let dir = nm.join(&c.package_name);
    let prefix = format!("{}/", c.root_dir);
    let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
    let files = component_files(ignore, &c.root_dir, &nested)?;
    // the installed package where the component's link goes (a link into .pnpm, a hoisted install's copy) goes
    // first, never linked or written into: its files are the installed package's, on Linux hard links into the
    // machine's package store
    // (another bitx linking it at the same time - a watcher compiling what an import just brought - may have removed
    // it already: gone is what's wanted)
    let removed = match fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_symlink() => crate::platform::remove_symlink(&dir),
        Ok(m) if m.is_dir() && is_installed_package_dir(&dir) => fs::remove_dir_all(&dir),
        _ => Ok(()),
    };
    if let Err(e) = removed.or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
        return Err(e).with_context(|| format!("linking {}", dir.display()));
    }
    fs::create_dir_all(&dir)?;
    // a package.json the component tracks (trackAllFiles) stays its source file: the package gets the generated one
    // (legacy), written as a real file - a link from an earlier install goes first, never written through
    // a package root's link has the package's files, not the workspace's own beside them (bit.lock may not mark the
    // root a package yet, before its first tag, and the file list then has them)
    let at_root = c.root_dir == crate::workspace::files::WORKSPACE_ROOT_DIR;
    for f in files.iter().filter(|f| f.relative_path != "package.json" && !(at_root && crate::workspace::files::WORKSPACE_OWN_FILES.contains(&f.relative_path.as_str()))) {
        symlink_absolute(&f.abs, &dir.join(&f.relative_path))?;
    }
    // manifest mode: the build output the package's own manifest points at (`build/modern/index.js`, `lib/`),
    // ignored by git and so not among its files, linked from its folder - before the build makes it too - as npm
    // links the whole folder: a workspace package importing it finds what its build script produced (a .bitmap
    // component building itself as well)
    if ws.is_manifest_mode() || crate::package_script::builds_itself(&ws.root, &c.root_dir) {
        let src_dir = ws.root.join(&c.root_dir);
        if let Some(own) = fs::read(src_dir.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            for top in manifest_output_dirs(&own) {
                let link = dir.join(&top);
                // dist/ too when the package builds itself (its build script's output, never bitx's compile): what
                // bitx compiled there before goes
                let own_build = crate::package_script::script(&src_dir, "build").is_some();
                // (Windows: a junction to a folder that exists - the next install links one the build made since. A
                // package building itself gets its output folder made now: the junction, by path, finds what the
                // build writes there, a build after it in the same run resolving it - as a symlink does elsewhere)
                if cfg!(windows) && own_build && !src_dir.join(&top).exists() {
                    let _ = fs::create_dir_all(src_dir.join(&top));
                }
                let ready = cfg!(unix) || src_dir.join(&top).is_dir();
                if top == "dist" && own_build {
                    if let Ok(m) = fs::symlink_metadata(&link) {
                        if m.is_dir() && !m.file_type().is_symlink() {
                            fs::remove_dir_all(&link)?;
                        }
                    }
                }
                if (top != "dist" || own_build) && ready && fs::symlink_metadata(&link).is_err() && !src_dir.join(&top).is_file() {
                    crate::platform::link_dir_absolute(&src_dir.join(&top), &link)?;
                }
            }
        }
    }
    let pj_path = dir.join("package.json");
    let mut pj = component_package_json(c, env_pkg);
    // manifest mode, a package that builds itself: its types are what its build emits, as its own package.json says
    // (pointed at the source, TypeScript compiles a dependency's .tsx under the importer's options)
    let own_build = crate::package_script::builds_itself(&ws.root, &c.root_dir);
    // a package that builds itself resolves as pnpm links a `workspace:*` dependency: by its own package.json - its
    // own entry points into its own build output (`dist/index.js`, not the env layout's `dist/src/index.js`), its own
    // version and module type
    if own_build {
        if let Some(own) = fs::read(ws.root.join(&c.root_dir).join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            own_entry_fields(&mut pj, &own);
        }
    }
    if !own_build {
        // declarations the local compile doesn't emit (the build does): editors resolve types from the source
        for key in ["types", "typings"] {
            if pj[key].as_str().is_some_and(|t| !c.main_file.is_empty() && !ws.root.join(&c.root_dir).join(t).exists() && !dir.join(t).exists()) {
                pj[key] = json!(c.main_file);
            }
        }
        add_types_condition(&mut pj);
    }
    // renamed into place: a link from an earlier install is replaced, never written through, and a compile reading it
    // at the same time (is it the component's own package?) never sees it half written
    crate::platform::write_replacing(&pj_path, format!("{}\n", crate::json::stringify_indent(&pj, 2)?).as_bytes())?;
    let _ = ws;
    Ok(())
}

/// The fields a package resolves by, taken from its own package.json into its workspace link's: each of them as the
/// package has it, or none when it has none (the generated one's env-layout paths never stay)
pub(crate) fn own_entry_fields(pj: &mut Value, own: &Value) {
    const FIELDS: &[&str] = &["main", "module", "types", "typings", "exports", "imports", "browser", "bin", "type", "version"];
    let Some(o) = pj.as_object_mut() else { return };
    for k in FIELDS {
        match own.get(*k).filter(|v| !v.is_null()) {
            Some(v) => {
                o.insert((*k).to_string(), v.clone());
            }
            None if *k != "version" => {
                o.shift_remove(*k);
            }
            None => {}
        }
    }
}

/// With `exports`, TypeScript's node16/nodenext/bundler resolution ignores the top-level `types` and only looks for
/// a `types` condition (or a .d.ts next to the export's file, which the local compile doesn't write): editors then
/// report "could not be resolved when respecting package.json exports" (TS7016). The workspace link's package.json
/// gets a `types` condition first in each condition object, pointing at the same file as `types` (the source). Only
/// the linked package is touched - the published package.json is the pipeline's.
fn add_types_condition(pj: &mut Value) {
    let Some(types) = pj["types"].as_str().or_else(|| pj["typings"].as_str()).map(|t| if t.starts_with('.') { t.to_string() } else { format!("./{t}") }) else { return };
    fn walk(v: &mut Value, types: &str) {
        let Some(obj) = v.as_object_mut() else { return };
        // a subpath map ("." / "./x") or a conditions object
        let is_conditions = obj.keys().all(|k| !k.starts_with('.'));
        if is_conditions && !obj.contains_key("types") && obj.keys().any(|k| matches!(k.as_str(), "require" | "import" | "default" | "node")) {
            let mut new = serde_json::Map::new();
            new.insert("types".into(), Value::String(types.to_string()));
            for (k, val) in std::mem::take(obj) {
                new.insert(k, val);
            }
            *obj = new;
        }
        // only the root export ("." or the bare conditions) points at the main types
        for (k, child) in obj.iter_mut() {
            if k == "." || k == "node" || k == "browser" {
                walk(child, types);
            }
        }
    }
    if let Some(exports) = pj.get_mut("exports") {
        walk(exports, &types);
    }
}

/// A package directory an install made (its package.json a real file without the component link's `_bit_local`),
/// not a workspace component's link.
fn is_installed_package_dir(dir: &Path) -> bool {
    let pj = dir.join("package.json");
    fs::symlink_metadata(&pj).is_ok_and(|m| m.is_file()) && fs::read(&pj).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).is_some_and(|v| v["_bit_local"] != true)
}

/// After a workspace component's link left node_modules (remove, delete): the package of that name an install put in
/// `node_modules/.pnpm`, linked at the root again - the dependency resolves to the installed package once more, as
/// before the component was imported. The highest installed version; nothing when none is installed or something is
/// already there. Returns the directory linked to.
pub fn relink_installed_package(nm: &Path, name: &str) -> Result<Option<PathBuf>> {
    let at = nm.join(name);
    if fs::symlink_metadata(&at).is_ok() {
        return Ok(None);
    }
    let prefix = format!("{}@", name.replace('/', "+"));
    let Ok(rd) = fs::read_dir(nm.join(".pnpm")) else { return Ok(None) };
    let best = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path().join("node_modules").join(name))
        .filter_map(|p| {
            let pj: Value = serde_json::from_slice(&fs::read(p.join("package.json")).ok()?).ok()?;
            Some((crate::semver::Semver::parse(pj["version"].as_str()?)?, p))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let Some((_, target)) = best else { return Ok(None) };
    symlink_relative(&target, &at)?;
    link_bins(nm, name)?;
    Ok(Some(target))
}

/// The workspace's npm components (not crates, Python projects or Java modules: their toolchains install them) with
/// their stored versions. A package root (a single-package repo's own package.json) is one of them: its dependencies
/// and env install like any unit's, and it's linked under its package name. The workspace-root component isn't.
/// (each component's stored Version read in parallel: a big workspace has hundreds)
fn workspace_components(ws: &Workspace, repo: &Repository, bitmap: &crate::workspace::BitMap) -> Vec<WsComponent> {
    bitmap
        .entries
        .par_iter()
        .filter(|e| (e.root_dir() != "." || e.is_package_root()) && e.is_available_on_current_lane())
        .filter(|e| crate::toolchain::Toolchain::of(&ws.root, &ws.root.join(e.root_dir())).is_none())
        // a component deleted locally (until it's snapped) isn't the workspace's: its package comes from its scope
        .filter(|e| !e.is_soft_removed())
        .map(|e| {
            let id = e.id();
            let version = ModelComponent::load(repo, &id).ok().flatten().and_then(|m| m.resolve(e.version())).and_then(|h| Version::load(repo, &h).ok().flatten());
            // (the workspace's current name first: the recorded one is the last snap's, before a rename)
            let package_name = crate::deps::detect::workspace_package_name(&id).or_else(|| version.as_ref().and_then(recorded_package_name)).unwrap_or_else(|| component_package_name(&id));
            // (a component.json is the component's own config too, after .bitmap's)
            let config_file = crate::component_json::ComponentJson::load(&ws.root.join(e.root_dir())).ok().flatten();
            let from_file = |aspect: &str| config_file.as_ref().and_then(|c| c.get(aspect).cloned());
            WsComponent {
                id,
                root_dir: e.root_dir().to_string(),
                package_name,
                bitmap_version: e.version().to_string(),
                main_file: e.main_file().to_string(),
                pkg_config: e.config().and_then(|c| c.iter().find(|(k, _)| k.split('@').next() == Some("teambit.pkg/pkg")).map(|(_, v)| v.clone())).or_else(|| from_file("teambit.pkg/pkg")).unwrap_or(Value::Null),
                dep_resolver_config: e
                    .config()
                    .and_then(|c| c.get("teambit.dependencies/dependency-resolver").cloned())
                    .or_else(|| from_file("teambit.dependencies/dependency-resolver"))
                    .or_else(|| {
                        version.as_ref().and_then(|v| {
                            v.value["extensions"].as_array()?.iter().find(|x| ext_id(x).as_deref() == Some("teambit.dependencies/dependency-resolver")).map(|x| x["config"].clone())
                        })
                    })
                    .unwrap_or(Value::Null),
                version,
            }
        })
        .collect()
}

#[derive(Default)]
pub struct LinkReport {
    /// (component id with version, package name, the link's directory)
    pub components: Vec<(String, String, PathBuf)>,
    /// (package name, the runtime directory it points to)
    pub core_aspects: Vec<(String, PathBuf)>,
}

/// `bitx link [patterns] [--target dir]` (legacy `bit link`): the workspace components' packages in
/// node_modules again - their files linked, their package.json written - without installing; `target`: into
/// another project's node_modules (like npm link). Bit's core aspects, when this workspace links them from
/// bitx's runtime: those links again, never over a package an install put there.
pub fn link(ws: &Workspace, patterns: &[String], target: Option<&Path>) -> Result<LinkReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let mut comps = workspace_components(ws, &repo, &bitmap);
    // every workspace component's package, not only the linked ones (for the core aspects' links below)
    let ws_packages: HashSet<String> = comps.iter().map(|c| c.package_name.clone()).collect();
    if !patterns.is_empty() {
        let matches = |id: &ComponentId, p: &String| crate::models::matches_pattern(id, p) || id.to_string() == *p || id.name == *p;
        comps.retain(|c| patterns.iter().any(|p| matches(&c.id, p)));
        // the workspace root is never linked: naming it links nothing, it isn't an unknown component
        let root_named = bitmap.entries.iter().any(|e| e.root_dir() == "." && patterns.iter().any(|p| matches(&e.id(), p)));
        anyhow::ensure!(!comps.is_empty() || root_named, "no workspace component matches {}", patterns.join(", "));
    }
    let nm = target.map(|t| t.join("node_modules")).unwrap_or_else(|| ws.root.join("node_modules"));
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    // an unsnapped component's package.json takes its env's changes (a snapped one's are recorded, unless an older bitx
    // snapped it without them)
    let env_pkg: HashMap<ComponentId, Value> = if comps.iter().any(|c| c.version.as_ref().is_none_or(|v| !crate::env_aspects::records_package_json(&v.value))) {
        let status_report = crate::status::status(ws)?;
        comps
            .iter()
            .filter(|c| c.version.as_ref().is_none_or(|v| !crate::env_aspects::records_package_json(&v.value)))
            .filter_map(|c| {
                let env = status_report.components.iter().find(|st| st.id == c.id)?.issues.env.clone()?;
                Some((c.id.clone(), env_package_json_for_link(ws, c, &env)?))
            })
            .collect()
    } else {
        HashMap::new()
    };
    let mut report = LinkReport::default();
    // (each component's package in its own directory: linked in parallel)
    comps.par_iter().map(|c| link_component(ws, &nm, &ignore, &root_dirs, c, env_pkg.get(&c.id))).collect::<Result<Vec<()>>>()?;
    remove_renamed_component_dirs(&nm, &comps);
    link_component_bins(ws, &nm, &comps)?;
    for c in &comps {
        let id = if c.bitmap_version.is_empty() { c.id.to_string() } else { format!("{}@{}", c.id, c.bitmap_version) };
        report.components.push((id, c.package_name.clone(), nm.join(&c.package_name)));
    }
    let ours = |p: &Path| points_into_runtime(p);
    // (and when an install that found no runtime left the workspace waiting for them) - from the runtime on the
    // machine, never installed here: snap, export and add link too (`bitx link` installs it first: core_aspects_wanted)
    let pending = nm.join(crate::ui::runtime::CORE_ASPECTS_PENDING);
    let rt = if target.is_none() && core_aspects_wanted(&nm) { crate::ui::runtime::bit_core_if_installed() } else { None };
    if let Some(rt) = rt {
        let _ = fs::remove_file(&pending);
        let core: HashSet<&str> = crate::deps::core_aspects::CORE_ASPECT_PACKAGES.iter().copied().chain(["@teambit/harmony", "@teambit/legacy", BIT_RUNTIME]).collect();
        for e in fs::read_dir(rt.join("@teambit"))?.flatten() {
            let name = format!("@teambit/{}", e.file_name().to_string_lossy());
            let at = nm.join(&name);
            // the workspace's own, or what an install put there (not a link into a global Bit install: replaced)
            if !core.contains(name.as_str()) || ws_packages.contains(&name) || (at.symlink_metadata().is_ok() && !ours(&at) && !is_global_bit_link(&at)) {
                continue;
            }
            let to = e.path().canonical().unwrap_or_else(|_| e.path());
            crate::platform::link_dir(&to, &at)?;
            report.core_aspects.push((name, to));
        }
        if !report.core_aspects.is_empty() {
            crate::env_aspects::core_aspects_linked();
        }
    }
    Ok(report)
}

/// Whether the workspace whose node_modules is `nm` links Bit's core aspects from Bit's runtime: it has those links, or
/// an install left it waiting for them (no runtime on the machine then), or an older install linked them from a global
/// Bit install ([`is_global_bit_link`]: replaced with links into bitx's runtime). `bitx link` installs the runtime for it.
pub fn core_aspects_wanted(nm: &Path) -> bool {
    points_into_runtime(&nm.join(BIT_RUNTIME)) || nm.join(crate::ui::runtime::CORE_ASPECTS_PENDING).exists() || is_global_bit_link(&nm.join(BIT_RUNTIME))
}

/// `bitx link --target <dir> --peers` (legacy's _getLinksToPeers): the peer dependencies of the components the
/// patterns name (all when none), linked from the workspace's node_modules into `<target>/node_modules`. Returns
/// (package name, the directory it points to).
pub fn link_peers(ws: &Workspace, patterns: &[String], target: &Path) -> Result<Vec<(String, PathBuf)>> {
    let report = crate::status::status(ws)?;
    let matches = |id: &ComponentId| patterns.is_empty() || patterns.iter().any(|p| crate::models::matches_pattern(id, p) || id.to_string() == *p || id.name == *p);
    let peers: std::collections::BTreeSet<&str> =
        report.components.iter().filter(|c| matches(&c.id)).flat_map(|c| c.issues.ordered.packages.iter().filter(|p| p.lifecycle == "peer").map(|p| p.name.as_str())).collect();
    let nm = target.join("node_modules");
    let mut out = Vec::new();
    let ws_nm = ws.root.join("node_modules");
    for name in peers {
        // the workspace's root link, else pnpm's hidden hoist (node_modules/.pnpm/node_modules), where an env's
        // peers land when nothing at the root asks for them
        let Some(real) = ws_nm.join(name).canonical().ok().or_else(|| crate::node_resolve::resolve_package(&ws_nm.join(".pnpm"), name)) else { continue };
        crate::platform::link_dir_absolute(&real, &nm.join(name))?;
        out.push((name.to_string(), real));
    }
    Ok(out)
}

/// A file link (symlink; on Windows symlink → hard link → copy).
fn symlink_absolute(target: &Path, link: &Path) -> Result<()> {
    crate::platform::link_file(target, link)
}

/// The env's package.json changes for a component's link that has none recorded: an unsnapped component's from the
/// env itself (asked through Bit's runtime when nothing else knows it), a snapped one's - an older bitx recorded none -
/// from what's known without Bit's runtime (Bit's core envs, the env's cached answer, the env loaded natively).
fn env_package_json_for_link(ws: &Workspace, c: &WsComponent, env: &str) -> Option<Value> {
    match &c.version {
        None => crate::env_aspects::pkg_modification(&ws.root, env, &c.main_file),
        Some(_) => crate::env_aspects::env_package_json(&ws.root, env, false, &c.main_file),
    }
}

/// The package.json legacy generates for a linked workspace component (pkg aspect): the base props, the
/// env's package.json changes (from the stored version, or the env itself before the first snap), then the
/// component's own `packageJson` config — what gets published, so the workspace resolves it the same way.
fn component_package_json(c: &WsComponent, env_pkg: Option<&Value>) -> Value {
    let main_no_ext = c.main_file.rsplit_once('.').map(|(b, _)| b).unwrap_or(&c.main_file).to_string();
    let modification = c
        .version
        .as_ref()
        .and_then(|v| {
            v.value["extensions"]
                .as_array()?
                .iter()
                .find(|e| ext_id(e).as_deref() == Some("teambit.pkg/pkg"))
                .map(|e| e["data"]["packageJsonModification"].clone())
        })
        .filter(|m| m.is_object())
        .or_else(|| env_pkg.cloned())
        .unwrap_or(Value::Null);
    // a new component (no version yet) links as 0.0.1-new, its componentId without a version (legacy)
    let version = if crate::hash::is_hash(&c.bitmap_version) {
        format!("0.0.0-{}", c.bitmap_version)
    } else if c.bitmap_version.is_empty() {
        "0.0.1-new".to_string()
    } else {
        c.bitmap_version.clone()
    };
    let (owner, scope_name) = c.id.scope.split_once('.').unwrap_or(("", c.id.scope.as_str()));
    let fill = |v: &Value| fill_placeholders(v, &main_no_ext, &c.id.name, scope_name, owner, &c.id.scope);
    let maps = |key: &str| c.version.as_ref().map(|v| v.value[key].clone()).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    let mut pj = json!({
        "name": c.package_name,
        "version": version,
        "homepage": format!("https://bit.cloud/{owner}/{scope_name}/{}", c.id.name),
        "main": fill(&json!("dist/{main}.js")),
        "componentId": if c.bitmap_version.is_empty() { json!({ "scope": c.id.scope, "name": c.id.name }) } else { json!({ "scope": c.id.scope, "name": c.id.name, "version": c.bitmap_version }) },
        "dependencies": maps("packageDependencies"),
        "devDependencies": maps("devPackageDependencies"),
        "peerDependencies": maps("peerPackageDependencies"),
        "license": "SEE LICENSE IN UNLICENSED",
        "exported": !c.id.scope.is_empty(),
        "optionalDependencies": {},
        "peerDependenciesMeta": {},
        "types": fill(&json!("{main}.ts")),
    });
    let obj = pj.as_object_mut().unwrap();
    // the env's changes, then the component's own props (legacy mergeToNewProps); dependencies stay Bit's
    for props in [&modification, &c.pkg_config["packageJson"]] {
        for (k, v) in props.as_object().into_iter().flatten() {
            if ["extensions", "dependencies", "devDependencies", "peerDependencies", "name"].contains(&k.as_str()) {
                continue;
            }
            obj.insert(k.clone(), fill(v));
        }
    }
    // legacy's dependency-resolver package.json transformer: dependents read `bit.peer` to record it as a peer
    if c.dep_resolver_config["peer"] == true {
        let mut bit = json!({ "peer": true });
        if let Some(r) = c.dep_resolver_config["defaultPeerRange"].as_str() {
            bit["defaultPeerRange"] = r.into();
        }
        obj.insert("bit".into(), bit);
    }
    obj.insert("_bit_local".into(), json!(true));
    obj.insert("source".into(), json!(c.main_file));
    pj
}

/// The package.json a Version publishes as `name@version` (`local_build` packs it): the workspace link's props
/// (base props, the env's changes, the component's `packageJson` config), without what only the link has
/// (`pack::WORKSPACE_LINK_ONLY`).
/// Dependencies are the caller's: a published package lists its component dependencies too.
/// `ws_root`: the workspace whose env answers for a Version that recorded no package.json changes (an older bitx's):
/// the env's props then, as legacy recomputes them when it loads the component.
pub(crate) fn version_package_json(id: &ComponentId, name: &str, version: &str, v: &Version, ws_root: Option<&Path>) -> Value {
    let ext = |aspect: &str| v.value["extensions"].as_array().into_iter().flatten().find(|e| ext_id(e).as_deref() == Some(aspect)).map(|e| e["config"].clone()).unwrap_or(Value::Null);
    let c = WsComponent {
        id: id.clone(),
        root_dir: String::new(),
        package_name: name.to_string(),
        version: Some(Version { hash: v.hash.clone(), value: v.value.clone() }),
        bitmap_version: version.strip_prefix("0.0.0-").filter(|h| crate::hash::is_hash(h)).unwrap_or(version).to_string(),
        main_file: v.main_file().unwrap_or("index.js").to_string(),
        pkg_config: ext("teambit.pkg/pkg"),
        dep_resolver_config: ext("teambit.dependencies/dependency-resolver"),
    };
    let env_pkg = ws_root.filter(|_| !crate::env_aspects::records_package_json(&v.value)).and_then(|root| crate::env_aspects::version_env_package_json(root, &v.value));
    let mut pj = component_package_json(&c, env_pkg.as_ref());
    if let Some(o) = pj.as_object_mut() {
        for k in crate::pack::WORKSPACE_LINK_ONLY {
            o.shift_remove(k);
        }
    }
    pj
}

/// `{main}`, `{name}`, `{scope}`, `{owner}`, `{scopeId}` in package.json values (replacePlaceHolderForPackageValue).
fn fill_placeholders(v: &Value, main: &str, name: &str, scope: &str, owner: &str, scope_id: &str) -> Value {
    match v {
        Value::String(s) => Value::String(
            s.replace("{main}", main).replace("{name}", &name.replace('/', ".")).replace("{scopeId}", scope_id).replace("{scope}", scope).replace("{owner}", owner),
        ),
        Value::Array(a) => Value::Array(a.iter().map(|x| fill_placeholders(x, main, name, scope, owner, scope_id)).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), fill_placeholders(x, main, name, scope, owner, scope_id))).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_the_registry_says_it_doesnt_have() {
        use super::unpublished_package as unpublished;
        assert_eq!(unpublished("@s/gone: https://registry.example/@s%2Fgone responded with HTTP 404 Not Found"), Some("@s/gone"));
        assert_eq!(unpublished("gone: https://registry.example/gone responded with HTTP 410 Gone"), Some("gone"));
        // (a version's or a range's answer, not allowed, credentials, time: the next install asks again)
        assert_eq!(unpublished("@s/old@1.0.0: https://registry.example/@s/old/-/old-1.0.0.tgz responded with HTTP 404 Not Found"), None);
        assert_eq!(unpublished("@s/x@^9.0.0: no published version satisfies it"), None);
        assert_eq!(unpublished("@s/private: https://registry.example/@s%2Fprivate responded with HTTP 401 Unauthorized"), None);
        assert_eq!(unpublished("@s/private: https://registry.example/@s%2Fprivate responded with HTTP 403 Forbidden"), None);
        assert_eq!(unpublished("@s/b: x responded with HTTP 404 Not Found; y: z (an Artifactory-style registry answers 404 to a request it isn't authorised for: this may be missing credentials for h)"), None);
        assert_eq!(unpublished("x@^2.0.0: only versions published in the last 24 hours satisfy it (newest: 2.0.0). to accept it, pin it exactly (x@2.0.0) or add x to minimumReleaseAgeExclude"), None);
    }

    #[test]
    fn with_peer_groups_names_each_peer_once() {
        let own: BTreeMap<String, String> = [("@mdx-js/react", "1.6.22"), ("@types/node", "12.20.4")].iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
        assert_eq!(super::with_peer_groups("jest@29.7.0(@types/node@12.20.4)", &own), "jest@29.7.0(@mdx-js/react@1.6.22)(@types/node@12.20.4)");
        // (another version of one of them gives way too; other groups stay, every group in pnpm's sorted order)
        assert_eq!(super::with_peer_groups("jest@29.7.0(zod@3.0.0)(@types/node@22.10.5)", &own), "jest@29.7.0(@mdx-js/react@1.6.22)(@types/node@12.20.4)(zod@3.0.0)");
        assert_eq!(super::with_peer_groups("jest@29.7.0", &own), "jest@29.7.0(@mdx-js/react@1.6.22)(@types/node@12.20.4)");
        // (the same peers name the same variant, whichever of them the id started with)
        let babel: BTreeMap<String, String> = [("@babel/core".to_string(), "7.29.0".to_string())].into();
        let types: BTreeMap<String, String> = [("@types/node".to_string(), "22.13.14".to_string())].into();
        assert_eq!(super::with_peer_groups("cov@4.1.12(@types/node@22.13.14)", &babel), super::with_peer_groups("cov@4.1.12(@babel/core@7.29.0)", &types));
        assert_eq!(super::with_peer_groups("cov@4.1.12(@types/node@22.13.14)", &babel), "cov@4.1.12(@babel/core@7.29.0)(@types/node@22.13.14)");
        assert_eq!(node_dir(&super::with_peer_groups("jest@29.7.0(@types/node@12.20.4)", &own)), "jest@29.7.0_@mdx-js+react@1.6.22_@types+node@12.20.4");
    }

    /// npm's `os` / `cpu` / `libc` fields against a platform (`BITX_PLATFORM`'s, or this machine's).
    #[test]
    fn a_pending_components_env_packages_stay_and_the_rest_is_as_planned() {
        let old = json!({ "roots": { "heat": "heat@1.0.0", "smoke": "smoke@1.0.0", "@types/node": "@types/node@22.10.5" }, "resolved": { "heat@1.0.0": {}, "smoke@1.0.0": {}, "@types/node@22.10.5": { "deps": ["undici-types@6.20.0"] }, "undici-types@6.20.0": { "deps": [] } }, "integrity": {} });
        let planned = json!({ "roots": { "heat": "heat@1.1.0" }, "resolved": { "heat@1.1.0": {} }, "integrity": {} });
        let names: BTreeSet<String> = ["@types/node", "@types/jest"].into_iter().map(String::from).collect();
        let out = keep_pending_env_entries(&old, planned, &names);
        assert_eq!(out["roots"], json!({ "heat": "heat@1.1.0", "@types/node": "@types/node@22.10.5" }));
        assert!(out["resolved"].get("undici-types@6.20.0").is_some() && out["resolved"].get("smoke@1.0.0").is_none() && out["resolved"].get("heat@1.0.0").is_none());
    }

    #[test]
    fn a_package_matches_its_platforms_only() {
        use serde_json::json;
        let gnu = json!({ "os": ["linux"], "cpu": ["x64"], "libc": ["glibc"] });
        assert!(super::platform_matches(&gnu, "linux", "x64", "glibc"));
        assert!(!super::platform_matches(&gnu, "linux", "x64", "musl"));
        assert!(!super::platform_matches(&gnu, "darwin", "arm64", ""));
        assert!(super::platform_matches(&json!({ "os": ["!win32"] }), "darwin", "arm64", ""));
        assert!(!super::platform_matches(&json!({ "os": ["!win32"] }), "win32", "x64", ""));
        assert!(super::platform_matches(&json!({}), "win32", "x64", ""));
    }

    /// A lock entry missing a registry dependency its manifest declares is found; one recording it (by name, through
    /// an alias, with a peer suffix) isn't, nor are optional, bundled and non-registry dependencies.
    #[test]
    fn a_lock_entry_missing_a_declared_dependency() {
        use serde_json::json;
        let manifest = json!({
            "dependencies": { "a": "^1.0.0", "b-alias": "npm:b@^2", "c": "1.0.0", "opt": "^1", "bun": "^1", "local": "file:../x", "gh": "user/repo" },
            "optionalDependencies": { "opt": "^1" },
            "bundleDependencies": ["bun"]
        });
        let complete = json!({ "deps": ["a@1.2.0", "b@2.0.0", "c@1.0.0(react@19.0.0)"], "aliases": { "b@2.0.0": "b-alias" } });
        assert!(super::missing_dependencies(&manifest, &complete).is_empty());
        let lossy = json!({ "deps": ["a@1.2.0", "b@2.0.0"], "aliases": { "b@2.0.0": "b-alias" } });
        assert_eq!(super::missing_dependencies(&manifest, &lossy), vec!["c".to_string()]);
    }

    use super::*;

    /// A Version with no pkg aspect data (an older bitx's) packs with its env's package.json props when a workspace can
    /// answer for the env (here Bit's core aspect env, whose `exports` only the env adds), as legacy recomputes them
    /// on load; one that recorded them keeps what it recorded.
    #[test]
    fn a_version_without_pkg_data_packs_with_its_envs_props() {
        let id = ComponentId::new("acme.tools", "my-aspect");
        let envs = json!({ "name": "teambit.envs/envs", "config": {}, "data": { "id": "teambit.harmony/aspect" } });
        let v = Version { hash: "a".repeat(40), value: json!({ "mainFile": "index.ts", "extensions": [envs.clone()] }) };
        let root = std::env::temp_dir();
        let pj = version_package_json(&id, "@acme/tools.my-aspect", "1.0.0", &v, Some(&root));
        assert_eq!(pj["exports"]["default"], "./dist/index.js", "{pj}");
        assert!(version_package_json(&id, "@acme/tools.my-aspect", "1.0.0", &v, None).get("exports").is_none());
        let recorded = json!({ "name": "teambit.pkg/pkg", "config": {}, "data": { "packageJsonModification": { "type": "module" } } });
        let v = Version { hash: "a".repeat(40), value: json!({ "mainFile": "index.ts", "extensions": [envs, recorded] }) };
        let pj = version_package_json(&id, "@acme/tools.my-aspect", "1.0.0", &v, Some(&root));
        assert_eq!(pj["type"], "module", "{pj}");
        assert!(pj.get("exports").is_none(), "{pj}");
    }

    /// A version the registry doesn't have (a graph-pinned private package, 404) leaves the plan - its node, the edges
    /// to it and the root votes for it - the way a range the registry can't resolve never enters it; other failures
    /// aren't "not found".
    #[test]
    fn unfetchable_versions_leave_the_plan() {
        let mut nodes: BTreeSet<String> = ["app-lib@1.0.0", "@acme/private@2.0.0", "left-pad@1.3.0"].iter().map(|s| s.to_string()).collect();
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        edges.insert("app-lib@1.0.0".into(), ["@acme/private@2.0.0".to_string(), "left-pad@1.3.0".to_string()].into_iter().collect());
        edges.insert("@acme/private@2.0.0".into(), BTreeSet::new());
        let mut votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        votes.entry("@acme/private".into()).or_default().insert("@acme/private@2.0.0".into(), 3);
        let mut versions: BTreeMap<(String, String), String> = BTreeMap::new();
        versions.insert(("@acme/private".into(), "2.0.0".into()), "sha512-a".into());
        versions.insert(("left-pad".into(), "1.3.0".into()), "sha512-b".into());
        let failure = "@acme/private@2.0.0: https://registry.npmjs.org/@acme/private/-/private-2.0.0.tgz responded with HTTP 404 Not Found";
        assert_eq!(failure_id(failure), "@acme/private@2.0.0");
        let gone: HashSet<(String, String)> = [failure].iter().filter_map(|f| parse_node_id(failure_id(f))).collect();
        prune_unfetchable(&gone, &mut nodes, &mut edges, &mut versions);
        assert!(!nodes.contains("@acme/private@2.0.0") && nodes.contains("left-pad@1.3.0"));
        assert_eq!(edges["app-lib@1.0.0"].iter().cloned().collect::<Vec<_>>(), vec!["left-pad@1.3.0".to_string()]);
        assert!(!edges.contains_key("@acme/private@2.0.0"));
        // the root vote for it links nothing: the root links take planned nodes only
        assert!(top_vote(&votes["@acme/private"]).filter(|(n, _)| nodes.contains(*n)).is_none());
        assert_eq!(versions.len(), 1);
    }

    /// A graph's package depending on a package through an npm alias - alone, or next to another version of it under
    /// its own name - links it under the alias.
    #[test]
    fn npm_aliases_from_the_dependents_manifest() {
        let deps: BTreeSet<String> = ["string-width@5.1.2", "string-width@4.2.3", "@pnpm/ramda@0.28.1"].iter().map(|s| s.to_string()).collect();
        let manifest = json!({ "dependencies": { "string-width": "^5.1.2", "string-width-cjs": "npm:string-width@^4.2.0", "ramda": "npm:@pnpm/ramda@0.28.1" } });
        let mut aliases = HashMap::new();
        aliases_from_manifest("@isaacs/cliui@8.0.2", &deps, &manifest, &mut aliases);
        let at = |d: &str| aliases.get(&("@isaacs/cliui@8.0.2".to_string(), d.to_string())).cloned();
        assert_eq!(at("string-width@4.2.3").as_deref(), Some("string-width-cjs"));
        assert_eq!(at("string-width@5.1.2"), None);
        assert_eq!(at("@pnpm/ramda@0.28.1").as_deref(), Some("ramda"));
    }

    #[test]
    fn bits_harmony_is_the_roots_unless_the_policy_pins_one() {
        let plain = json!({ "teambit.dependencies/dependency-resolver": { "policy": { "dependencies": { "react": "19.0.0" } } } });
        let pinned = json!({ "teambit.dependencies/dependency-resolver": { "policy": { "dependencies": { "@teambit/harmony": "0.4.6" } } } });
        assert!(!harmony_in_policy(&plain) && harmony_in_policy(&pinned));
        assert!(bit_owns_root("@teambit/harmony", false) && !bit_owns_root("@teambit/harmony", true));
        assert!(bit_owns_root("@teambit/legacy", true));
        assert!(!bit_owns_root("@teambit/react", false));
    }

    /// a temporary directory of its own, removed by the caller
    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-{name}-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn built(dir: &Path, marker: &str) {
        fs::create_dir_all(dir.join("node_modules/x")).unwrap();
        fs::write(dir.join("node_modules/x/index.js"), marker).unwrap();
        fs::write(dir.join(".complete"), "").unwrap();
    }

    #[test]
    fn a_virtual_node_is_renamed_into_place() {
        let root = scratch("gvs-place");
        let (tmp, dir) = (root.join("ab/c.tmp1"), root.join("ab/c"));
        built(&tmp, "mine");
        publish_virtual_node(&tmp, &dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join("node_modules/x/index.js")).unwrap(), "mine");
        assert!(!tmp.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_virtual_node_another_process_placed_first_stays() {
        let root = scratch("gvs-race");
        let (tmp, dir) = (root.join("ab/c.tmp1"), root.join("ab/c"));
        built(&dir, "theirs");
        built(&tmp, "mine");
        publish_virtual_node(&tmp, &dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join("node_modules/x/index.js")).unwrap(), "theirs");
        assert!(!tmp.exists(), "the loser's copy is removed");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_incomplete_virtual_node_is_an_error_and_stays() {
        let root = scratch("gvs-incomplete");
        let (tmp, dir) = (root.join("ab/c.tmp1"), root.join("ab/c"));
        fs::create_dir_all(dir.join("node_modules/x")).unwrap();
        fs::write(dir.join("node_modules/x/half.js"), "").unwrap();
        built(&tmp, "mine");
        assert!(publish_virtual_node(&tmp, &dir).is_err());
        assert!(dir.join("node_modules/x/half.js").exists(), "never removed: another process may be reading it");
        assert!(!tmp.exists());
        fs::remove_dir_all(&root).unwrap();
    }
    /// What legacy's manifests pin that no planned node satisfies: an aspect pinned at another version than the
    /// workspace's one copy; workspace components, links and versions the plan has left out.
    #[test]
    fn legacy_pins_the_plan_lacks() {
        use legacy_manifests::{Manifest, Project};
        let deps = |pairs: &[(&str, &str)]| -> serde_json::Map<String, Value> { pairs.iter().map(|(n, v)| (n.to_string(), Value::String(v.to_string()))).collect() };
        let project = Project {
            dir: "envs/my-env".into(),
            name: Some("@acme/envs.my-env".into()),
            manifest: Manifest { dependencies: deps(&[("@acme/docs-app", "0.0.10"), ("react", "^19.0.0"), ("@acme/ui.button", "workspace:*")]), ..Default::default() },
            raw: None,
        };
        let root = Project { dir: ".".into(), name: None, manifest: Manifest { dependencies: deps(&[("@acme/docs-app", "^0.0.5"), ("left-pad", "link:../left-pad")]), ..Default::default() }, raw: None };
        let nodes: BTreeSet<String> = ["@acme/docs-app@0.0.5(react@19.0.0)", "react@19.0.0"].iter().map(|s| s.to_string()).collect();
        let pins = legacy_pins_missing(&[project, root], &nodes, |n| n == "@acme/ui.button");
        assert_eq!(pins, vec![("@acme/docs-app".to_string(), "0.0.10".to_string())]);
    }

    #[test]
    fn node_ids() {
        assert_eq!(parse_node_id("@apollo/client@3.12.11(react@18.3.1)"), Some(("@apollo/client".into(), "3.12.11".into())));
        assert_eq!(parse_node_id("ws@7.5.11"), Some(("ws".into(), "7.5.11".into())));
        assert_eq!(node_dir("@a/b@1.0.0(react@18.3.1)"), "@a+b@1.0.0_react@18.3.1");
        // as a legacy install names them (pnpm's depPathToFilename)
        // (each checked against @pnpm/dependency-path's depPathToFilename(id, 120))
        assert_eq!(node_dir("a@1.0.0(b@2.0.0(c@3.0.0))(d@4.0.0)"), "a@1.0.0_b@2.0.0_c@3.0.0__d@4.0.0");
        assert_eq!(node_dir("file:duc/behaviors/close"), "file+duc+behaviors+close");
        // (names past 60 characters: Windows' limit is 60, elsewhere 120)
        if !cfg!(windows) {
            assert_eq!(node_dir("jest@29.7.0(@types/node@18.19.130)(ts-node@10.4.0(@types/node@18.19.130)(typescript@4.9.5))"), "jest@29.7.0_@types+node@18.19.130_ts-node@10.4.0_@types+node@18.19.130_typescript@4.9.5_");
            let long = "@testing-library/react@16.2.0(@testing-library/dom@10.4.2)(@types/react-dom@19.2.7)(@types/react@19.2.18)(react-dom@19.2.9(react@19.2.9))(react@19.2.9)";
            assert_eq!(node_dir(long), "@testing-library+react@16.2.0_@testing-library+dom@10.4.2_@types+react-dom@19.2.7_@type_0dee83564bb3047a598458ba17ed3064");
            assert_eq!(node_dir("JSONStream@1.3.5"), "JSONStream@1.3.5_fb8f73c374dcf7070ffed90b688edabd");
        }
        // Windows' 60: cut and hashed, the peer's version gone from the name (as a Windows install lays them out)
        let windows = [
            ("@ci/minifier@1.0.0(@ci/css@1.0.0)(@ci/node-types@1.0.0)(@ci/postcss@2.1.0)", "@ci+minifier@1.0.0_@ci+css@_c57abc39921280e42e3ce63821c9e5aa"),
            ("@ci/minifier@1.0.0(@ci/css@1.1.0)(@ci/node-types@2.0.0)(@ci/postcss@2.1.0)", "@ci+minifier@1.0.0_@ci+css@_6c107095c8ac5e60783ed5dcffae713c"),
        ];
        for (id, dir) in windows {
            assert_eq!(node_dir_at(id, 60), dir);
        }
        assert_eq!(node_dir_at("@a/b@1.0.0(react@18.3.1)", 60), "@a+b@1.0.0_react@18.3.1");
        assert_eq!(crate::platform::relative(Path::new("/w/node_modules/.pnpm/x/node_modules"), Path::new("/w/node_modules/.pnpm/y/node_modules/z")), PathBuf::from("../../y/node_modules/z"));
    }

    /// A stored graph's `file:` component dependency (an older Bit's) goes - its package, its edge, the edges to it;
    /// registry versions stay.
    #[test]
    fn a_graph_loses_its_local_entries() {
        let mut g = json!({
            "packages": {
                "@acme/ws.templates.component@file:ws/templates/component": { "component": { "name": "templates/component", "scope": "acme.ws" } },
                "react@19.0.0": { "resolution": { "integrity": "sha512-r" } },
            },
            "edges": [
                { "id": "@acme/ws.templates.component@file:ws/templates/component(react@19.0.0)", "neighbours": [{ "id": "react@19.0.0" }], "attr": { "pkgId": "@acme/ws.templates.component@file:ws/templates/component" } },
                { "id": "@acme/ws.linked@1.0.0", "neighbours": [{ "id": "@acme/ws.other@link:ws/other" }, { "id": "react@19.0.0" }] },
                { "id": ".", "neighbours": [{ "id": "@acme/ws.templates.component@file:ws/templates/component(react@19.0.0)" }, { "id": "react@19.0.0" }] },
            ],
        });
        assert_eq!(drop_local_entries(&mut g), 4);
        assert_eq!(g["packages"], json!({ "react@19.0.0": { "resolution": { "integrity": "sha512-r" } } }));
        assert_eq!(g["edges"], json!([{ "id": "@acme/ws.linked@1.0.0", "neighbours": [{ "id": "react@19.0.0" }] }, { "id": ".", "neighbours": [{ "id": "react@19.0.0" }] }]));
        assert_eq!(drop_local_entries(&mut g), 0);
        assert!(is_local_version("file:ws/a") && is_local_version("link:../a") && is_local_version("workspace:*"));
        assert!(!is_local_version("1.0.0") && !is_local_version("0.0.0-6e507bfb"));
    }

    #[test]
    fn package_version_of_a_snap_is_0_0_0_hash() {
        let snap = "98b9b78fe0020ccca786b43f66e65c66645c320a";
        assert_eq!(package_version(snap), format!("0.0.0-{snap}"));
        // already a package version, a tag, a range: as they are
        assert_eq!(package_version(&format!("0.0.0-{snap}")), format!("0.0.0-{snap}"));
        assert_eq!(package_version("0.0.349"), "0.0.349");
        assert_eq!(package_version("^1.2.0"), "^1.2.0");
        assert_eq!(package_version("98b9b78f"), "98b9b78f");
    }

    #[test]
    fn requesters_names_dependents_and_graphs() {
        let id = "@acme/ws.a@0.0.0-98b9b78fe0020ccca786b43f66e65c66645c320a";
        let edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::from([
            ("@acme/lib@1.0.0(react@18.3.1)".to_string(), BTreeSet::from([id.to_string(), "react@18.3.1".to_string()])),
            ("@acme/other@2.0.0".to_string(), BTreeSet::from(["react@18.3.1".to_string()])),
        ]);
        let cid = ComponentId { scope: "acme.ws".into(), name: "b".into() };
        let graphs = vec![(cid, json!({ "packages": { id: {} } }))];
        assert_eq!(requesters(id, &edges, &graphs, &[]), vec!["acme.ws/b's stored dependency graph".to_string(), "@acme/lib@1.0.0".to_string()]);
    }

    /// Two copies of one version (vitest-tester recorded with two peer contexts), as many root votes each: the root links
    /// the copy the dedupe keeps, which has its dependencies - not the other one, whose votes were never moved (it was
    /// laid out as a package directory without its dependency links, and envs failed to load from it)
    #[test]
    fn a_deduped_copy_votes_for_the_root_copy() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<String>>();
        let (a, b) = ("tester@1.0.0(core@1.0.0)", "tester@1.0.0(core@2.0.0)");
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        edges.insert(a.into(), set(&["minimatch@5.1.0"]));
        edges.insert(b.into(), set(&["minimatch@5.1.0"]));
        edges.insert("env@1.0.0".into(), set(&[a]));
        let mut votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        votes.insert("tester".into(), BTreeMap::from([(a.to_string(), 4), (b.to_string(), 4)]));
        dedupe_to_root_copies(&mut edges, &mut votes, &HashMap::new(), &HashSet::new());
        let root = top_vote(&votes["tester"]).unwrap().0.clone();
        assert_eq!(root, a, "a tie goes to the smallest id, the same choice every step makes");
        assert_eq!(votes["tester"].len(), 1, "{votes:?}");
        assert_eq!(edges.get(&root).map(|d| d.len()), Some(1), "the root's copy has its dependencies");
        assert!(!edges.contains_key(b));
    }

    #[test]
    fn lock_entries_heal_to_one_version_per_dependency() {
        // merged peer variants: every typescript goes (install resolves the peer per dependent)
        let mut e = json!({ "deps": ["debug@4.4.3", "typescript@5.5.3", "typescript@6.0.3"], "peers": {}, "optionalPeers": ["typescript"] });
        assert!(heal_lock_entry(&mut e, || None));
        assert_eq!(e["deps"], json!(["debug@4.4.3"]));
        // a declared dependency keeps the version its range allows
        let mut e = json!({ "deps": ["semver@6.3.1", "semver@7.6.0"] });
        assert!(heal_lock_entry(&mut e, || Some(json!({ "dependencies": { "semver": "^7.5.0" } }))));
        assert_eq!(e["deps"], json!(["semver@7.6.0"]));
        // an alias of another version is another dependency
        let mut e = json!({ "deps": ["string-width@5.1.2", "string-width@4.2.3"], "aliases": { "string-width@4.2.3": "string-width-cjs" } });
        assert!(!heal_lock_entry(&mut e, || panic!("no manifest needed")));
    }

    /// A link into a bitx runtime is read from its target on any home and with either separator: the runtime project,
    /// the package (scoped or not) and the version its `.pnpm` directory names (before any `_<peers>` suffix); a
    /// runtime root link has no version. Anything else isn't a runtime link.
    #[test]
    fn runtime_link_targets_are_parsed() {
        use super::{parse_runtime_link, RuntimeLink};
        let link = |project: &str, name: &str, version: Option<&str>| Some(RuntimeLink { project: project.into(), name: name.into(), version: version.map(String::from) });
        let home = "/Users/x/.bitx/runtime/bit-2.2.164/node_modules";
        assert_eq!(parse_runtime_link(&format!("{home}/.pnpm/@teambit+compiler@1.0.1258/node_modules/@teambit/compiler")), link("bit-2.2.164", "@teambit/compiler", Some("1.0.1258")));
        assert_eq!(
            parse_runtime_link(&format!("{home}/.pnpm/@teambit+compiler@1.0.1258_@teambit+legacy@2.1.0_@types+babel__core@7.20.5/node_modules/@teambit/compiler")),
            link("bit-2.2.164", "@teambit/compiler", Some("1.0.1258"))
        );
        // (a hashed long name keeps its head: the version still leads it)
        assert_eq!(
            parse_runtime_link(&format!("{home}/.pnpm/@teambit+api-reference@1.0.1261_@teambit+legacy@2.1.0_@types+babel__core@7.20.5_@types+_74b7ef70e1da475e67515c0dfc2b4475/node_modules/@teambit/api-reference")),
            link("bit-2.2.164", "@teambit/api-reference", Some("1.0.1261"))
        );
        assert_eq!(parse_runtime_link(&format!("{home}/.pnpm/chalk@4.1.2/node_modules/chalk")), link("bit-2.2.164", "chalk", Some("4.1.2")));
        assert_eq!(parse_runtime_link(&format!("{home}/@teambit/compiler")), link("bit-2.2.164", "@teambit/compiler", None));
        assert_eq!(
            parse_runtime_link(r"\\?\C:\Users\x\.bitx\runtime\bit-2.2.150\node_modules\.pnpm\@teambit+react@1.0.900_react@19.0.0\node_modules\@teambit\react"),
            link("bit-2.2.150", "@teambit/react", Some("1.0.900"))
        );
        assert_eq!(parse_runtime_link(r"C:\Users\x\.bitx\runtime\bit-2.2.164\node_modules\@teambit\bit"), link("bit-2.2.164", "@teambit/bit", None));
        // not a runtime link, or not a package's directory
        for t in [
            "/Users/x/.bvm/versions/2.2.164/bit-2.2.164/node_modules/@teambit/compiler",
            "/Users/x/.bitx/runtime/default-preview-1.0.10/node_modules/@teambit/react",
            "/Users/x/.bitx/runtime/bit-2.2.164/node_modules/.pnpm/@teambit+compiler@1.0.1258/node_modules/@teambit/compiler/dist",
            "/Users/x/.bitx/runtime/bit-2.2.164/node_modules/.pnpm/lodash@4.17.21/node_modules/@teambit/compiler",
            "/Users/x/.bitx/runtime/bit-2.2.164/node_modules/@teambit",
        ] {
            assert_eq!(parse_runtime_link(t), None, "{t}");
        }
    }

    /// The runtime's own copy (its root link's) is the one a dangling link goes to, only at the version it named.
    #[test]
    fn a_dangling_runtime_link_takes_the_runtimes_root_copy_at_its_version() {
        use super::{parse_runtime_link, runtime_root_copy};
        let rt = std::env::temp_dir().join(format!("bitx-rt-{}", uuid::Uuid::new_v4().simple())).join("bit-2.2.164/node_modules");
        let own = rt.join(".pnpm/@teambit+compiler@1.0.1258_@teambit+legacy@2.1.0/node_modules/@teambit/compiler");
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("package.json"), r#"{"name":"@teambit/compiler","version":"1.0.1258"}"#).unwrap();
        // another variant beside it: never taken
        let other = rt.join(".pnpm/@teambit+compiler@1.0.1258/node_modules/@teambit/compiler");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("package.json"), r#"{"name":"@teambit/compiler","version":"1.0.1258"}"#).unwrap();
        fs::create_dir_all(rt.join("@teambit")).unwrap();
        crate::platform::link_dir_absolute(&own, &rt.join("@teambit/compiler")).unwrap();
        let at = |t: &str| parse_runtime_link(t).unwrap();
        let canonical = own.canonical().unwrap();
        assert_eq!(runtime_root_copy(&rt, &at("/a/.bitx/runtime/bit-2.2.164/node_modules/.pnpm/@teambit+compiler@1.0.1258/node_modules/@teambit/compiler")), Some(canonical.clone()));
        assert_eq!(runtime_root_copy(&rt, &at("/a/.bitx/runtime/bit-2.2.164/node_modules/@teambit/compiler")), Some(canonical));
        assert_eq!(runtime_root_copy(&rt, &at("/a/.bitx/runtime/bit-2.2.164/node_modules/.pnpm/@teambit+compiler@1.0.1200/node_modules/@teambit/compiler")), None);
        assert_eq!(runtime_root_copy(&rt, &at("/a/.bitx/runtime/bit-2.2.164/node_modules/.pnpm/@teambit+envs@1.0.1/node_modules/@teambit/envs")), None);
        let _ = fs::remove_dir_all(rt.parent().unwrap().parent().unwrap());
    }
}

#[cfg(test)]
mod metadata_manifest_tests {
    use super::*;

    #[test]
    fn only_the_recorded_tarballs_manifest_is_read_from_metadata() {
        let meta = json!({ "versions": { "1.0.0": { "dist": { "integrity": "sha512-a" }, "dependencies": { "b": "^1.0.0" }, "peerDependencies": { "c": ">=2" }, "bin": { "a": "a.js" } }, "2.0.0": { "dist": { "shasum": "00" } } } });
        assert_eq!(manifest_in_metadata(&meta, "1.0.0", "sha512-a"), Some(json!({ "dependencies": { "b": "^1.0.0" }, "peerDependencies": { "c": ">=2" } })));
        // another tarball than the one recorded, no integrity to tell, no such version
        for (version, integrity) in [("1.0.0", "sha512-b"), ("2.0.0", "sha512-a"), ("3.0.0", "sha512-a")] {
            assert_eq!(manifest_in_metadata(&meta, version, integrity), None, "{version} {integrity}");
        }
    }

    #[test]
    fn a_recorded_sha1_is_the_metadatas_shasum() {
        let dist = |integrity: Value| json!({ "versions": { "1.0.0": { "dist": { "integrity": integrity, "shasum": "0a0b" }, "dependencies": { "b": "1" } } } });
        for meta in [dist(json!("sha512-a")), dist(Value::Null)] {
            assert_eq!(manifest_in_metadata(&meta, "1.0.0", "sha1-Cgs="), Some(json!({ "dependencies": { "b": "1" } })));
            assert_eq!(manifest_in_metadata(&meta, "1.0.0", "sha1-Cgw="), None);
        }
    }

    #[test]
    fn a_lock_entry_describes_a_package_with_the_peers_the_plan_has() {
        let entry = json!({ "deps": [], "peers": { "react": ">=16", "vue": "3" }, "optionalPeers": ["vue"] });
        let planned = |r: &str| vec![("react".to_string(), r.to_string())];
        assert!(described_by_lock(Some(&entry), Some(&planned(&range::peer_range(">=16")))));
        assert!(described_by_lock(Some(&json!({ "deps": [], "peers": {} })), None));
        // a range a graph recorded, an entry from before peers were recorded, no entry
        assert!(!described_by_lock(Some(&entry), Some(&planned("18.3.1"))));
        assert!(!described_by_lock(Some(&json!({ "deps": [] })), None));
        assert!(!described_by_lock(None, None));
    }
}
