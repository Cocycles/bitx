//! Resolution: `name@range` → versions, with their dependencies, from the registry's metadata. A range takes the
//! version pnpm's resolver prefers (its `preferredVersions`), else the highest version it allows:
//! - the direct dependencies' versions first;
//! - then the highest that fits among the versions already in the workspace (the components' stored graphs, an older
//!   lock's) and the versions visible from the dependent: what its own parent and each ancestor above that depend on
//!   (its siblings, its parent's siblings, …). pnpm hands each level's resolved versions down to the subtrees under
//!   it, never across: a version some unrelated branch pinned isn't preferred (styled-jsx's exact @babel/types 7.15.0
//!   is not @babel/core 7.13.0's choice for ^7.13.0 - it takes 7.29.x, and the newer Babel plugin peering on that core
//!   finds the @babel/types API it calls);
//! - a missing peer, installed for its dependent, takes a version this run picked first (pnpm's hoisted peers).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Mutex;

use anyhow::{anyhow, bail, Result};
use rayon::prelude::*;
use serde_json::Value;

use super::overrides::{self, Override, Target};
use super::range::Range;
use super::registry::{Downloader, Registries};
use crate::semver::Semver;

#[derive(Debug, Clone)]
pub struct ResolvedPkg {
    pub id: String,
    pub name: String,
    pub version: String,
    pub integrity: String,
    /// dependency node ids (dependencies, optional and peer dependencies)
    pub deps: Vec<String>,
    /// dependencies installed under another name (`"string-width-cjs": "npm:string-width@^4"`): node id → name
    pub aliases: BTreeMap<String, String>,
    pub has_bin: bool,
    /// the registry entry (for os/cpu/libc)
    pub meta: Value,
    /// a tarball's or a repository's: the specs that resolved to it (`git+https://…#v1.3.0`), recorded in bit.lock
    /// so a later install knows a declared spec still means this package without asking the host
    pub specs: Vec<String>,
}

/// Don't pick npm versions younger than `minutes` (hijacked releases are usually pulled within hours).
/// Bit components and the workspace's own scope are exempt, and so are exact versions someone pinned.
#[derive(Debug, Clone, Default)]
pub struct AgePolicy {
    pub minutes: u64,
    /// `@scope/` prefixes never delayed (the workspace's own)
    pub exempt_scopes: Vec<String>,
    /// `minimumReleaseAgeExclude`: names or `@scope/*` patterns
    pub exclude: Vec<String>,
}

impl AgePolicy {
    pub fn applies(&self, name: &str, regs: &Registries) -> bool {
        // (npm's packages - from npm, or through Bit's default registry, which proxies it; a Bit component's has no
        // publish times there, so it isn't held back)
        if self.minutes == 0 || !regs.from_npm(name) {
            return false;
        }
        if self
            .exempt_scopes
            .iter()
            .any(|s| name.starts_with(s.as_str()))
        {
            return false;
        }
        !self.exclude.iter().any(|p| match p.strip_suffix("/*") {
            Some(scope) => name.starts_with(&format!("{scope}/")),
            None => p == name,
        })
    }
}

#[derive(Debug, Default)]
pub struct Resolution {
    /// packages new to the workspace, by node id (`name@version`)
    pub packages: BTreeMap<String, ResolvedPkg>,
    /// what each wanted `(name, range)` resolved to
    pub picked: Vec<(String, String, String)>,
    /// specs this resolver doesn't handle yet (git, file:, …)
    pub skipped: Vec<String>,
    /// (package, the version npm would pick, the older one picked instead) under the release-age policy
    pub held_back: Vec<(String, String, String)>,
    /// packages the registry couldn't answer for (not published, an invalid name): reported, the rest installed
    pub failed: Vec<String>,
    /// packages whose registry didn't answer at all (unreachable - offline -, timed out, a server error): the install
    /// stops before node_modules, as for a download that fails - a layout without them drops what was installed
    pub unreachable: Vec<String>,
    /// packages resolved here with a dependency that didn't resolve (in `failed`): installed without it, never
    /// recorded in bit.lock as complete - the next install resolves them again instead of reusing an entry that
    /// lacks the dependency for good
    pub incomplete: BTreeSet<String>,
}

/// Resolve `wanted` (name, range; `latest` for an unversioned import). `existing`: name → (version, node
/// id) already in the workspace.
/// `prefer`: name → versions to keep when a range allows them (what an older lock had), before npm's choice.
/// `overrides` (the workspace's) rewrite every declared range they select, the roots' and every package's, before
/// it's resolved - as pnpm applies them to each manifest it reads.
#[allow(clippy::too_many_arguments)]
pub fn resolve(
    wanted: &[(String, String)],
    existing: &HashMap<String, Vec<(String, String)>>,
    prefer: &HashMap<String, Vec<String>>,
    regs: &Registries,
    dl: &Downloader,
    age: &AgePolicy,
    overrides: &[Override],
    roots: &HashMap<String, Vec<(String, String)>>,
) -> Result<Resolution> {
    let cutoff = (age.minutes > 0).then(|| {
        crate::lane::now_ms().parse::<i64>().unwrap_or(0) / 1000 - age.minutes as i64 * 60
    });
    // the release-age cutoff a range resolves with (an exact version is taken at any age). Metadata trimmed to the
    // versions earlier ranges allowed is fetched whole when none of its versions old enough fits: a trimmed list
    // whose only fit was too new (stringify-entities: ^3 kept the 3.x versions and `latest`, 4.0.5 published that
    // day) made ^4.0.0 fail instead of taking 4.0.4
    let cutoff_for = |name: &str, range: &str| {
        cutoff.filter(|_| age.applies(name, regs) && Semver::parse(range).is_none())
    };
    // trimmed metadata (see `keep_versions`) none of whose versions old enough fits `range`: fetched again, whole
    // (or whose best kept version isn't the range's best overall: a range resolves to its highest version, not to one
    // an earlier, narrower range happened to keep)
    // (or that lacks the version an older lock keeps for it) - once per package and run: a whole fetch that failed
    // isn't tried again by every later range, the trimmed copy answers what it can
    let trimmed_miss = |partial: &std::collections::HashSet<String>,
                        failed: &std::collections::HashSet<String>,
                        m: &Value,
                        name: &str,
                        range: &str| {
        refetch_whole(
            partial.contains(name),
            failed.contains(name),
            m,
            range,
            cutoff_for(name, range),
            lock_preferred(prefer, name, range).as_deref(),
        )
    };
    // packages whose whole metadata didn't come when fetched again (see `trimmed_miss`)
    let mut whole_failed: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut res = Resolution::default();
    let meta_cache: Mutex<HashMap<String, Value>> = Mutex::new(HashMap::new());
    // packages whose cached metadata holds only the versions the ranges asked so far allow (`keep_versions`): a
    // later range none of them satisfies fetches the package again, whole
    let mut partial: std::collections::HashSet<String> = std::collections::HashSet::new();
    // name → versions picked in this run (node ids are `name@version`): reused by an unversioned import, and by a
    // missing peer installed for its dependent
    let mut chosen: HashMap<String, Vec<String>> = HashMap::new();
    // (dependent, peer name) of the missing peers resolved like dependencies: what this run picked satisfies them first
    let mut peer_fallbacks: std::collections::HashSet<(String, String)> =
        std::collections::HashSet::new();
    // node id → the package whose dependency created it in this run (None: a root): the chain of ancestors whose
    // dependencies a range prefers (see `visible`)
    let mut created_by: HashMap<String, Option<String>> = HashMap::new();
    // name → (version, node id) of what the roots (the direct dependencies) resolved to: a transitive range they
    // satisfy reuses them first, as pnpm prefers its direct dependencies' versions (preferredVersions) - an
    // `@types/react: *` deep in the graph gets the workspace's 18, not the newest 19 something else pulled in
    let mut direct: HashMap<String, Vec<(String, String)>> = HashMap::new();
    // (link name, the range resolved - an override's when one applies -, dependent, the range as declared)
    let mut queue: VecDeque<(String, String, Option<String>, String)> = wanted
        .iter()
        .filter_map(|(n, r)| {
            Some((
                n.clone(),
                overridden(overrides, None, n, r)?,
                None,
                r.clone(),
            ))
        })
        .collect();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(regs.network().metadata_concurrency())
        .build()?;
    // child → the packages that depend on it (to find who provides a peer)
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();
    // peers wait until dependencies are resolved, then come from the nearest ancestor that has them
    // (pnpm's rule): (package, peer name, range), in resolution order (parents first)
    let mut peer_requests: Vec<(String, String, String)> = Vec::new();
    // (name, remote spec) → the node id it resolved to in this run; the package store, opened for the first one
    let mut remote_ids: HashMap<(String, String), String> = HashMap::new();
    let remote_store: std::sync::OnceLock<Result<super::registry::Store>> =
        std::sync::OnceLock::new();

    loop {
        while !queue.is_empty() {
            // fetch this level's metadata in parallel
            let level: Vec<(String, String, Option<String>, String)> = queue.drain(..).collect();
            // (and the kept-versions-only packages a range of this level finds nothing in: fetched again, whole - in
            // parallel with the rest, not one at a time when the range comes up)
            let mut whole: std::collections::HashSet<String> = std::collections::HashSet::new();
            let need: Vec<String> = {
                let cache = meta_cache.lock().unwrap();
                let mut v: Vec<String> = Vec::new();
                for (n, r, parent, _) in &level {
                    let (name, range, _) = unalias(n, r);
                    // (one a preferred version settles needs no metadata)
                    if !registry_spec(&range)
                        || settled(
                            &res,
                            &created_by,
                            roots,
                            &direct,
                            existing,
                            &chosen,
                            &peer_fallbacks,
                            Some(prefer),
                            &name,
                            &range,
                            parent.as_deref(),
                            n,
                        )
                        .is_some()
                    {
                        continue;
                    }
                    match cache.get(&name) {
                        None => v.push(name),
                        Some(m) if trimmed_miss(&partial, &whole_failed, m, &name, &range) => {
                            whole.insert(name.clone());
                            v.push(name);
                        }
                        Some(_) => {}
                    }
                }
                v.sort();
                v.dedup();
                v
            };
            // what each package is asked for in this level: its metadata keeps the versions those allow
            let mut asked: HashMap<String, Vec<String>> = HashMap::new();
            for (n, r, _, _) in &level {
                let (name, range, _) = unalias(n, r);
                asked.entry(name).or_default().push(range);
            }
            let fetched: Vec<(String, Result<Value>)> = pool.install(|| {
                need.par_iter()
                    .map(|n| {
                        // the release-age policy needs publish times: full metadata for those packages
                        // (only what resolving and installing read: a package's whole metadata - every version's readme,
                        // description, maintainers - held for thousands of packages took a cold install to 9.6 GB)
                        let keep: &[String] = if whole.contains(n) {
                            &[]
                        } else {
                            asked.get(n).map(Vec::as_slice).unwrap_or(&[])
                        };
                        let r = dl
                            .metadata(regs, n, age.applies(n, regs))
                            .map(prune_packument)
                            .map(|v| keep_versions(v, keep));
                        crate::progress::tick();
                        (n.clone(), r)
                    })
                    .collect()
            });
            {
                let mut cache = meta_cache.lock().unwrap();
                for (n, r) in fetched {
                    match r {
                        Ok(v) => {
                            if v.get("_partial").is_some() {
                                partial.insert(n.clone());
                            } else {
                                partial.remove(&n);
                            }
                            cache.insert(n.clone(), v);
                        }
                        // (a registry's answer - not found, not allowed - is reported; no answer stops the install)
                        // (a rate limit still in force after the retries is no answer, not an answer)
                        // (metadata fetched again whole that doesn't come: the trimmed copy answers what it can, as a
                        // range's own whole fetch falls back to it)
                        Err(_) if whole.contains(&n) && cache.contains_key(&n) => {
                            whole_failed.insert(n.clone());
                        }
                        // (only a definitive answer - no such package, not allowed - leaves it out; anything else still
                        // failing after the retries, a 409 included, fails the install: a bit.lock without it and its
                        // dependents would read as complete)
                        Err(e) if super::registry::definitive(&format!("{e:#}")) => {
                            res.failed.push(format!("{n}: {e:#}"))
                        }
                        Err(e) => res.unreachable.push(format!("{n}: {e:#}")),
                    }
                }
            }
            for (link_name, spec, parent, declared) in level {
                // an npm alias resolves its target; the dependent links it under the alias
                let (name, range, alias) = unalias(&link_name, &spec);
                let id = if !registry_spec(&range) {
                    // a tarball's URL, a git repository (see `remote`): the same spec resolved once per install; a tarball
                    // URL the workspace already has is reused as it is
                    let Some(spec) = super::remote::RemoteSpec::parse(&range) else {
                        res.skipped.push(format!("{name}@{range}"));
                        continue;
                    };
                    let known = remote_ids
                        .get(&(name.clone(), range.clone()))
                        .cloned()
                        .or_else(|| match &spec {
                            super::remote::RemoteSpec::Tarball(url) => existing
                                .get(&name)
                                .and_then(|vs| vs.iter().find(|(v, _)| v == url))
                                .map(|(_, id)| id.clone()),
                            _ => None,
                        });
                    let known = known.inspect(|id| {
                        if let Some(p) = res.packages.get_mut(id) {
                            if !p.specs.contains(&range) {
                                p.specs.push(range.clone());
                            }
                        }
                    });
                    match known {
                        Some(id) => id,
                        None => {
                            let store = match remote_store.get_or_init(super::registry::Store::open)
                            {
                                Ok(s) => s,
                                Err(e) => bail!("opening the package store: {e:#}"),
                            };
                            match dl.resolve_remote(regs, store, &spec) {
                                Ok(r) => {
                                    let id = format!("{name}@{}", r.version);
                                    remote_ids.insert((name.clone(), range.clone()), id.clone());
                                    if !res.packages.contains_key(&id) {
                                        created_by.insert(id.clone(), parent.clone());
                                        add_package(
                                            &mut res,
                                            &mut queue,
                                            &mut peer_requests,
                                            overrides,
                                            &name,
                                            r.version,
                                            r.integrity,
                                            prune_manifest(r.manifest),
                                        );
                                    }
                                    if let Some(p) = res.packages.get_mut(&id) {
                                        if !p.specs.contains(&range) {
                                            p.specs.push(range.clone());
                                        }
                                    }
                                    id
                                }
                                Err(e) => {
                                    res.failed.push(format!("{name}@{range}: {e:#}"));
                                    mark_incomplete(&mut res, parent.as_deref(), &link_name);
                                    continue;
                                }
                            }
                        }
                    }
                } else if let Some(id) = settled(
                    &res,
                    &created_by,
                    roots,
                    &direct,
                    existing,
                    &chosen,
                    &peer_fallbacks,
                    Some(prefer),
                    &name,
                    &range,
                    parent.as_deref(),
                    &link_name,
                ) {
                    id
                } else {
                    // (kept versions none of which fit this range: the package's metadata again, whole)
                    let needs_whole =
                        meta_cache.lock().unwrap().get(&name).is_some_and(|m| {
                            trimmed_miss(&partial, &whole_failed, m, &name, &range)
                        });
                    if needs_whole {
                        match dl
                            .metadata(regs, &name, age.applies(&name, regs))
                            .map(prune_packument)
                        {
                            Ok(v) => {
                                meta_cache.lock().unwrap().insert(name.clone(), v);
                                partial.remove(&name);
                            }
                            Err(_) => {
                                whole_failed.insert(name.clone());
                            }
                        }
                    }
                    let cache = meta_cache.lock().unwrap();
                    // (its lookup failed: reported in `failed`)
                    let Some(meta) = cache.get(&name) else {
                        mark_incomplete(&mut res, parent.as_deref(), &link_name);
                        continue;
                    };
                    let fresh_cutoff = cutoff_for(&name, &range);
                    // the exact version a repo's own lockfile resolved this very range to (`name@range` keys: yarn.lock's,
                    // package-lock.json's), then the versions kept by name
                    let preferred = lock_preferred(prefer, &name, &range)
                        .filter(|v| !meta["versions"][v.as_str()].is_null());
                    // (a lock's version the registry doesn't serve: the workspace's or a visible one that fits, as without it)
                    let fallback = if preferred.is_none() {
                        settled(
                            &res,
                            &created_by,
                            roots,
                            &direct,
                            existing,
                            &chosen,
                            &peer_fallbacks,
                            None,
                            &name,
                            &range,
                            parent.as_deref(),
                            &link_name,
                        )
                    } else {
                        None
                    };
                    if let Some(id) = fallback {
                        id
                    } else {
                        let version = match preferred
                            .clone()
                            .or_else(|| pick(meta, &range, fresh_cutoff))
                        {
                            Some(v) => {
                                // held back by the release-age policy (a kept version isn't)
                                if preferred.is_none() {
                                    if let Some(newest) =
                                        pick(meta, &range, None).filter(|n| *n != v)
                                    {
                                        res.held_back.push((name.clone(), newest, v.clone()));
                                    }
                                }
                                v
                            }
                            // reported, the rest installed (like a version the registry doesn't serve)
                            None => {
                                match pick(meta, &range, None) {
                            Some(newest) => res.failed.push(format!(
                                "{name}@{range}: only versions published in the last {} hours satisfy it (newest: {newest}). to accept it, pin it exactly ({name}@{newest}) or add {name} to minimumReleaseAgeExclude",
                                age.minutes / 60
                            )),
                            // a file remote's component: only its built versions are packages
                            None => match regs.scope_packages().not_built(&name, &range) {
                                Some(why) => res.failed.push(why),
                                None => res.failed.push(format!("{name}@{range}: no published version satisfies it")),
                            },
                        }
                                drop(cache);
                                mark_incomplete(&mut res, parent.as_deref(), &link_name);
                                continue;
                            }
                        };
                        let id = format!("{name}@{version}");
                        // (another range of this run picked it already)
                        if chosen.get(&name).is_some_and(|vs| vs.contains(&version)) {
                            id
                        } else {
                            let entry = meta["versions"][&version].clone();
                            let integrity = integrity_of(&entry)
                                .ok_or_else(|| anyhow!("{id} has no dist integrity"))?;
                            // (its tarball is downloaded from where the packument says, as pnpm does)
                            if let Some(t) = entry["dist"]["tarball"].as_str() {
                                regs.remember_tarball(&name, &version, t);
                            }
                            chosen
                                .entry(name.clone())
                                .or_default()
                                .push(version.clone());
                            created_by.insert(id.clone(), parent.clone());
                            add_package(
                                &mut res,
                                &mut queue,
                                &mut peer_requests,
                                overrides,
                                &name,
                                version,
                                integrity,
                                entry,
                            );
                            id
                        }
                    }
                };
                match &parent {
                    Some(p) => {
                        if let Some(pp) = res.packages.get_mut(p) {
                            if !pp.deps.contains(&id) {
                                pp.deps.push(id.clone());
                            }
                            if let Some(a) = &alias {
                                pp.aliases.insert(id.clone(), a.clone());
                            }
                        }
                        parents.entry(id).or_default().push(p.clone());
                    }
                    // a root links under the name it was asked for (an alias included), recorded by the range it declared
                    None => {
                        let version = id
                            .split('(')
                            .next()
                            .unwrap_or(&id)
                            .rsplit_once('@')
                            .map(|(_, v)| v.to_string())
                            .unwrap_or_default();
                        direct
                            .entry(name.clone())
                            .or_default()
                            .push((version, id.clone()));
                        res.picked.push((link_name, declared, id))
                    }
                }
            }
        }
        if peer_requests.is_empty() {
            break;
        }
        // peers, parents first: the nearest ancestor's version; else resolve it like a dependency
        for (pkg, name, range) in std::mem::take(&mut peer_requests) {
            match provided_by_ancestor(&res, &parents, &pkg, &name) {
                Some(id) => {
                    if let Some(p) = res.packages.get_mut(&pkg) {
                        if !p.deps.contains(&id) {
                            p.deps.push(id);
                        }
                    }
                }
                None => {
                    peer_fallbacks.insert((pkg.clone(), name.clone()));
                    queue.push_back((name, range.clone(), Some(pkg), range))
                }
            }
        }
        if queue.is_empty() {
            break;
        }
    }
    Ok(res)
}

/// A package new to this resolve: recorded, its dependencies (regular, optional) queued, its non-optional peers
/// requested after them.
#[allow(clippy::too_many_arguments)]
fn add_package(
    res: &mut Resolution,
    queue: &mut VecDeque<(String, String, Option<String>, String)>,
    peer_requests: &mut Vec<(String, String, String)>,
    overrides: &[Override],
    name: &str,
    version: String,
    integrity: String,
    entry: Value,
) {
    let id = format!("{name}@{version}");
    let mut deps: Vec<(String, String)> = Vec::new();
    for key in ["dependencies", "optionalDependencies"] {
        for (n, r) in entry[key].as_object().into_iter().flatten() {
            deps.push((n.clone(), r.as_str().unwrap_or("*").to_string()));
        }
    }
    deps.sort();
    deps.dedup_by(|a, b| a.0 == b.0);
    for (n, r) in &deps {
        if let Some(effective) = overridden(overrides, Some((name, version.as_str())), n, r) {
            queue.push_back((n.clone(), effective, Some(id.clone()), r.clone()));
        }
    }
    for (n, r) in entry["peerDependencies"].as_object().into_iter().flatten() {
        if entry["peerDependenciesMeta"][n]["optional"].as_bool() != Some(true)
            && !deps.iter().any(|(d, _)| d == n)
        {
            if let Some(effective) = overridden(
                overrides,
                Some((name, version.as_str())),
                n,
                r.as_str().unwrap_or("*"),
            ) {
                // (as pnpm reads a peer range: an invalid alternative - `<9 && ^8.0.0`, a dist-tag - is `*`)
                let effective = if effective.trim().starts_with("npm:") {
                    effective
                } else {
                    super::range::peer_range(&effective)
                };
                peer_requests.push((id.clone(), n.clone(), effective));
            }
        }
    }
    let has_bin = (!entry["bin"].is_null() && entry["bin"] != Value::Object(Default::default()))
        || entry["directories"]["bin"].is_string();
    res.packages.insert(
        id.clone(),
        ResolvedPkg {
            id,
            name: name.to_string(),
            version,
            integrity,
            deps: vec![],
            aliases: BTreeMap::new(),
            has_bin,
            meta: entry,
            specs: vec![],
        },
    );
}

/// `parent` (a package this resolve recorded) is missing its dependency `dep`, which didn't resolve: incomplete,
/// unless `dep` is one of its optional dependencies (those may be missing).
fn mark_incomplete(res: &mut Resolution, parent: Option<&str>, dep: &str) {
    let Some(parent) = parent else { return };
    let optional = res
        .packages
        .get(parent)
        .is_some_and(|p| !p.meta["optionalDependencies"][dep].is_null());
    if !optional {
        res.incomplete.insert(parent.to_string());
    }
}

/// The range `name: requested` resolves to under the overrides (None: an override removes the dependency). An npm alias
/// is left as declared.
fn overridden(
    overrides: &[Override],
    dependent: Option<(&str, &str)>,
    name: &str,
    requested: &str,
) -> Option<String> {
    if requested.trim().starts_with("npm:") {
        return Some(requested.to_string());
    }
    match overrides::find_for_range(overrides, dependent, name, requested).map(|o| &o.target) {
        Some(Target::Remove) => None,
        Some(Target::Spec(s)) => Some(s.clone()),
        None => Some(requested.to_string()),
    }
}

/// The version of `name` the nearest ancestor of `pkg` depends on (breadth-first up the parents).
fn provided_by_ancestor(
    res: &Resolution,
    parents: &HashMap<String, Vec<String>>,
    pkg: &str,
    name: &str,
) -> Option<String> {
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut frontier: VecDeque<&str> = parents
        .get(pkg)
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    while let Some(a) = frontier.pop_front() {
        if !seen.insert(a) {
            continue;
        }
        if let Some(p) = res.packages.get(a) {
            if let Some(d) = p
                .deps
                .iter()
                .find(|d| super::parse_node_id(d).is_some_and(|(n, _)| n == name))
            {
                return Some(d.clone());
            }
        }
        frontier.extend(parents.get(a).into_iter().flatten().map(String::as_str));
    }
    None
}

/// An installed or already-picked version that satisfies the range.
/// The fields of a version's manifest the install reads (resolving, linking, platform and engine checks, install
/// scripts, bins, deprecations); the rest of a registry document is dropped as soon as it arrives
const VERSION_KEYS: &[&str] = &[
    "name",
    "version",
    "dependencies",
    "optionalDependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "bundleDependencies",
    "bundledDependencies",
    "bin",
    "directories",
    "dist",
    "os",
    "cpu",
    "libc",
    "engines",
    "scripts",
    "hasInstallScript",
    "deprecated",
    "gypfile",
    "_hasShrinkwrap",
    "license",
];

/// A registry document cut down to what the install reads: `name`, `dist-tags`, `time` (the release-age policy),
/// and each version's `VERSION_KEYS`
pub(crate) fn prune_packument(mut v: Value) -> Value {
    let Some(obj) = v.as_object_mut() else {
        return v;
    };
    obj.retain(|k, _| {
        matches!(
            k.as_str(),
            "name" | "dist-tags" | "versions" | "time" | "modified"
        )
    });
    if let Some(versions) = obj.get_mut("versions").and_then(Value::as_object_mut) {
        for entry in versions.values_mut() {
            if let Some(e) = entry.as_object_mut() {
                e.retain(|k, _| VERSION_KEYS.contains(&k.as_str()));
                if let Some(scripts) = e.get_mut("scripts").and_then(Value::as_object_mut) {
                    // (only the lifecycle scripts an install runs)
                    scripts.retain(|k, _| {
                        matches!(
                            k.as_str(),
                            "preinstall" | "install" | "postinstall" | "prepare"
                        )
                    });
                }
            }
        }
    }
    v
}

/// A package's own package.json (a tarball's, a repository's) cut down as a registry's version entry is
/// (`VERSION_KEYS`), with the `hasInstallScript` a registry would give it.
fn prune_manifest(manifest: Value) -> Value {
    let mut doc = serde_json::json!({ "versions": { "_": manifest } });
    doc = prune_packument(doc);
    let mut entry = doc["versions"]["_"].take();
    let scripts = &entry["scripts"];
    if ["preinstall", "install", "postinstall"]
        .iter()
        .any(|k| scripts[*k].is_string())
    {
        entry["hasInstallScript"] = Value::Bool(true);
    }
    entry
}

/// `doc` keeping only the versions some of `ranges` allow, and the dist-tags' (marked `_partial`): Bit's runtime
/// pins hundreds of packages with thousands of published versions each to one of them. Kept whole when a range
/// isn't one this reads (a tag it doesn't know, an odd spec), or nothing was asked.
fn keep_versions(mut doc: Value, ranges: &[String]) -> Value {
    if ranges.is_empty() {
        return doc;
    }
    let tags: Vec<String> = doc["dist-tags"]
        .as_object()
        .map(|t| {
            t.values()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let mut parsed = Vec::new();
    for r in ranges {
        if doc["dist-tags"][r.as_str()].is_string() {
            continue;
        }
        match Range::parse(r) {
            Some(p) => parsed.push(p),
            None => return doc,
        }
    }
    let Some(versions) = doc["versions"].as_object_mut() else {
        return doc;
    };
    let all: Vec<Value> = versions.keys().map(|v| Value::String(v.clone())).collect();
    let before = versions.len();
    versions.retain(|v, _| {
        tags.iter().any(|t| t == v)
            || Semver::parse(v).is_some_and(|sv| parsed.iter().any(|p| p.satisfies(&sv)))
    });
    if versions.len() < before {
        doc["_partial"] = Value::Bool(true);
        // (every version's number, to tell whether a later range's best version was kept)
        doc["_all"] = Value::Array(all);
    }
    doc
}

/// Trimmed metadata (`keep_versions`) that can't answer `range`: none of its kept versions fits, or the range's best
/// version among all of them wasn't kept.
fn trimmed_short(meta: &Value, range: &str, cutoff: Option<i64>) -> bool {
    let Some(kept) = pick(meta, range, cutoff) else {
        return true;
    };
    let Some(all) = meta["_all"].as_array() else {
        return false;
    };
    pick_among(meta, range, cutoff, all.iter().filter_map(Value::as_str))
        .is_some_and(|best| best != kept)
}

/// The version a direct dependency resolved to, for a transitive `range` it satisfies (the highest of them)
fn prefer_direct(
    direct: &HashMap<String, Vec<(String, String)>>,
    name: &str,
    range: &str,
) -> Option<String> {
    let list = direct.get(name)?;
    let r = Range::parse(range)?;
    let best = r.max_satisfying(list.iter().map(|(v, _)| v.as_str()))?;
    list.iter()
        .find(|(v, _)| v == best)
        .map(|(_, id)| id.clone())
}

/// The version of `name` a range takes without asking the registry, as pnpm's preferred versions settle it:
/// - for a dependency (not a root), the direct dependencies' (the root the workspace keeps first - its node_modules'
///   own version -, then what the other roots resolved to);
/// - a missing peer installed for its dependent: a version this run picked;
/// - the highest that fits among the workspace's versions (`existing`) and those visible from the dependent - unless
///   an older lock (`prefer`) keeps a higher one: lock versions are more preferred versions, the highest of them all
///   wins, and that one needs the registry's metadata (None).
#[allow(clippy::too_many_arguments)]
fn settled(
    res: &Resolution,
    created_by: &HashMap<String, Option<String>>,
    roots: &HashMap<String, Vec<(String, String)>>,
    direct: &HashMap<String, Vec<(String, String)>>,
    existing: &HashMap<String, Vec<(String, String)>>,
    chosen: &HashMap<String, Vec<String>>,
    peer_fallbacks: &std::collections::HashSet<(String, String)>,
    prefer: Option<&HashMap<String, Vec<String>>>,
    name: &str,
    range: &str,
    parent: Option<&str>,
    link_name: &str,
) -> Option<String> {
    if parent.is_some() {
        if let Some(id) =
            prefer_direct(roots, name, range).or_else(|| prefer_direct(direct, name, range))
        {
            return Some(id);
        }
    }
    let picked =
        parent.is_some_and(|p| peer_fallbacks.contains(&(p.to_string(), link_name.to_string())));
    let seen = parent
        .map(|p| visible(res, created_by, p, name))
        .unwrap_or_default();
    let id = reuse(existing, chosen, &seen, name, range, picked);
    let locked = prefer
        .and_then(|p| lock_preferred(p, name, range))
        .and_then(|v| Semver::parse(&v));
    match (id, locked) {
        (None, Some(_)) => None,
        (Some(id), Some(l))
            if !picked
                && super::parse_node_id(&id)
                    .and_then(|(_, v)| Semver::parse(&v))
                    .is_some_and(|v| l > v) =>
        {
            None
        }
        (id, _) => id,
    }
}

/// Trimmed metadata (`partial`) to fetch again whole for `range`: it can't answer the range (`trimmed_short`) or lacks
/// the version an older lock keeps (`locked`, when the package has it at all) - unless a whole fetch of it already
/// failed in this run (`failed`).
fn refetch_whole(
    partial: bool,
    failed: bool,
    m: &Value,
    range: &str,
    cutoff: Option<i64>,
    locked: Option<&str>,
) -> bool {
    partial
        && !failed
        && (trimmed_short(m, range, cutoff)
            || locked.is_some_and(|v| {
                m["versions"][v].is_null()
                    && m["_all"]
                        .as_array()
                        .is_some_and(|all| all.iter().any(|a| a.as_str() == Some(v)))
            }))
}

/// The versions of `name` visible from `parent`'s dependencies, as pnpm hands preferred versions down the tree: what
/// `parent`'s own parent depends on (its siblings), what that one's parent depends on, and so on up to the roots
/// (the roots themselves are the direct dependencies, preferred first). (version, node id)
fn visible(
    res: &Resolution,
    created_by: &HashMap<String, Option<String>>,
    parent: &str,
    name: &str,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut cur = parent;
    while let Some(Some(up)) = created_by.get(cur) {
        if !seen.insert(up.as_str()) {
            break;
        }
        for d in res
            .packages
            .get(up)
            .map(|p| p.deps.as_slice())
            .unwrap_or(&[])
        {
            if let Some((n, v)) = super::parse_node_id(d) {
                if n == name {
                    out.push((v, d.clone()));
                }
            }
        }
        cur = up;
    }
    out
}

/// A version the workspace already has (`existing`) or one visible from the dependent (`seen`) that satisfies `range`:
/// the highest of them; with `picked`, one this run picked first.
fn reuse(
    existing: &HashMap<String, Vec<(String, String)>>,
    chosen: &HashMap<String, Vec<String>>,
    seen: &[(String, String)],
    name: &str,
    range: &str,
    picked: bool,
) -> Option<String> {
    if range == "latest" {
        // an unversioned import: whatever the workspace already has
        if let Some(v) = chosen.get(name).and_then(|v| v.first()) {
            return Some(format!("{name}@{v}"));
        }
        return existing
            .get(name)
            .and_then(|v| v.first())
            .map(|(_, id)| id.clone());
    }
    let r = Range::parse(range)?;
    if let Some(v) = chosen
        .get(name)
        .filter(|_| picked)
        .and_then(|vs| r.max_satisfying(vs.iter().map(String::as_str)))
    {
        return Some(format!("{name}@{v}"));
    }
    let list: Vec<&(String, String)> = existing
        .get(name)
        .into_iter()
        .flatten()
        .chain(seen.iter())
        .collect();
    let best = r.max_satisfying(list.iter().map(|(v, _)| v.as_str()))?;
    list.iter()
        .find(|(v, _)| v == best)
        .map(|(_, id)| id.clone())
}

/// The version an older lock keeps for `name@range`: the exact version a repo's own lockfile resolved this very range
/// to (`name@range` keys: yarn.lock's, package-lock.json's), then the highest of the versions kept by name that fits.
fn lock_preferred(
    prefer: &HashMap<String, Vec<String>>,
    name: &str,
    range: &str,
) -> Option<String> {
    prefer
        .get(&format!("{name}@{range}"))
        .and_then(|vs| vs.first().cloned())
        .filter(|v| {
            Range::parse(range)
                .zip(Semver::parse(v))
                .is_some_and(|(r, s)| r.satisfies(&s))
        })
        .or_else(|| {
            prefer.get(name).and_then(|vs| {
                Range::parse(range)?
                    .max_satisfying(vs.iter().map(String::as_str))
                    .map(String::from)
            })
        })
}

/// Plain semver ranges and dist-tags (not git / file: / link: / workspace: / npm: aliases / URLs).
/// `npm:target@range` (an alias) → (target, range, Some(alias)); anything else as it is.
fn unalias(name: &str, spec: &str) -> (String, String, Option<String>) {
    let Some(rest) = spec.trim().strip_prefix("npm:") else {
        return (name.to_string(), spec.to_string(), None);
    };
    // the version separator is the last `@` past a scope's leading one
    let (target, range) = match rest.get(1..).and_then(|r| r.rfind('@')).map(|i| i + 1) {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, "latest"),
    };
    (
        target.to_string(),
        if range.is_empty() {
            "latest".into()
        } else {
            range.to_string()
        },
        Some(name.to_string()),
    )
}

fn registry_spec(range: &str) -> bool {
    let r = range.trim();
    !(r.contains(':') || r.contains('/') || r.starts_with("git") || r.starts_with("http"))
}

/// The version `bitx install <name>` adds: npm's `latest`, unless the release-age policy holds it back
/// (then the newest version old enough).
pub fn latest_allowed(
    dl: &Downloader,
    regs: &Registries,
    name: &str,
    age: &AgePolicy,
) -> Result<String> {
    let applies = age.applies(name, regs);
    let meta = dl.metadata(regs, name, applies)?;
    let cutoff = (applies && age.minutes > 0).then(|| {
        crate::lane::now_ms().parse::<i64>().unwrap_or(0) / 1000 - age.minutes as i64 * 60
    });
    // (a file remote's component without a built version: why it isn't installable)
    pick(&meta, "latest", cutoff).ok_or_else(|| {
        match regs.scope_packages().not_built(name, "latest") {
            Some(why) => anyhow!("{why}"),
            None => anyhow!(
                "{name}: no version on the registry{}",
                if cutoff.is_some() {
                    " old enough for the release-age policy"
                } else {
                    ""
                }
            ),
        }
    })
}

/// What `spec` (a range or a dist-tag) resolves to in `meta` (fetched full when `age.applies`), as install
/// picks it: the release-age policy holds back versions too new. None: nothing satisfies it.
pub fn pick_allowed(
    meta: &Value,
    name: &str,
    regs: &Registries,
    spec: &str,
    age: &AgePolicy,
) -> Option<String> {
    let cutoff = (age.applies(name, regs) && age.minutes > 0).then(|| {
        crate::lane::now_ms().parse::<i64>().unwrap_or(0) / 1000 - age.minutes as i64 * 60
    });
    pick(meta, spec, cutoff)
}

/// npm's choice: the `latest` tag when it satisfies the range, else the highest satisfying version. With
/// `cutoff` (unix seconds), only versions published by then count (a dist-tag pointing at a newer one
/// falls back to the range's best older version).
fn pick(meta: &Value, range: &str, cutoff: Option<i64>) -> Option<String> {
    let versions = meta["versions"].as_object()?;
    pick_among(meta, range, cutoff, versions.keys().map(String::as_str))
}

/// `pick` among `versions` (the metadata's dist-tags and publish times).
fn pick_among<'a>(
    meta: &Value,
    range: &str,
    cutoff: Option<i64>,
    versions: impl Iterator<Item = &'a str>,
) -> Option<String> {
    let old_enough = |v: &str| match cutoff {
        None => true,
        // no publish time known: can't tell, allow
        Some(c) => meta["time"][v]
            .as_str()
            .and_then(parse_rfc3339)
            .is_none_or(|t| t <= c),
    };
    if let Some(tagged) = meta["dist-tags"][range].as_str() {
        if old_enough(tagged) {
            return Some(tagged.to_string());
        }
    }
    let r = Range::parse(if meta["dist-tags"][range].is_string() {
        "*"
    } else {
        range
    })?;
    if let Some(latest) = meta["dist-tags"]["latest"].as_str() {
        if Semver::parse(latest).is_some_and(|v| r.satisfies(&v)) && old_enough(latest) {
            return Some(latest.to_string());
        }
    }
    r.max_satisfying(versions.filter(|v| old_enough(v)))
        .map(String::from)
}

/// `2024-05-01T12:34:56.789Z` → unix seconds.
fn parse_rfc3339(s: &str) -> Option<i64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let hms: Vec<i64> = time
        .trim_end_matches('Z')
        .split(['+', '-'])
        .next()?
        .split(':')
        .map(|x| x.split('.').next().unwrap_or("0").parse().unwrap_or(0))
        .collect();
    // days from civil (Howard Hinnant)
    let (y2, m2) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(
        days * 86400
            + hms.first().copied().unwrap_or(0) * 3600
            + hms.get(1).copied().unwrap_or(0) * 60
            + hms.get(2).copied().unwrap_or(0),
    )
}

fn integrity_of(entry: &Value) -> Option<String> {
    let dist = &entry["dist"];
    dist["integrity"].as_str().map(String::from).or_else(|| {
        dist["shasum"].as_str().map(|s| {
            use base64::Engine;
            let bytes: Vec<u8> = (0..s.len())
                .step_by(2)
                .filter_map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
                .collect();
            format!(
                "sha1-{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            )
        })
    })
}

impl Downloader {
    /// The registry's metadata (all versions) of a package: abbreviated, or `full` (with publish times).
    pub fn metadata(&self, regs: &Registries, name: &str, full: bool) -> Result<Value> {
        self.metadata_tries(
            regs,
            name,
            full,
            super::registry::ATTEMPTS,
            std::time::Duration::from_secs(120),
        )
    }

    /// [`Downloader::metadata`] with at most `tries` requests of at most `limit` each (a lookup the install can do
    /// without asks fewer times, for less long).
    pub fn metadata_tries(
        &self,
        regs: &Registries,
        name: &str,
        full: bool,
        tries: u32,
        limit: std::time::Duration,
    ) -> Result<Value> {
        // a file remote's component: its scope answers, before any registry
        if let Some(meta) = regs.scope_packages().packument(name)? {
            return Ok((*meta).clone());
        }
        let registry = regs.registry_for(name);
        let url = format!("{registry}/{}", name.replacen('/', "%2F", 1));
        let mut last: Option<anyhow::Error> = None;
        let mut waited = std::time::Duration::ZERO;
        let mut attempt: u32 = 0;
        loop {
            if let Some(e) = &last {
                let e = format!("{e:#}");
                // (up to `tries`; a registry rate-limiting this install is waited out - see registry::try_again)
                let rate_limited = super::registry::rate_limited(&e);
                if !(if rate_limited {
                    super::registry::try_again(attempt, &e, waited)
                } else {
                    attempt < tries.max(1)
                }) {
                    break;
                }
                let wait = super::registry::backoff(attempt, &e);
                if rate_limited {
                    regs.note_rate_limited(&url, wait);
                }
                std::thread::sleep(wait);
                waited += wait;
            }
            attempt += 1;
            // a registry that stopped answering (every request so far timed out or was cut): not asked again, as for
            // downloads - a stalled host otherwise costs each package four timeouts, level after level
            if let Some(n) = regs.host_cut_off(&url, regs.network().metadata_concurrency()) {
                let why = last
                    .as_ref()
                    .map(|e| format!("{e:#}"))
                    .unwrap_or_else(|| "earlier connections failed".into());
                bail!("{url}: connection not attempted: {n} connections to its host in a row failed ({})", why.rsplit(": ").next().unwrap_or(&why));
            }
            // (its host turn is taken by fetch_within, held until the request's thread ends)
            let r = self.get_packument_within(
                regs,
                &registry,
                &url,
                if full {
                    "application/json"
                } else {
                    super::registry::ABBREVIATED_METADATA
                },
                limit,
            );
            if r.as_ref().err().is_none_or(|e| {
                let e = format!("{e:#}");
                !super::registry::rate_limited(&e) && !super::registry::connection_level(&e)
            }) {
                regs.note_answered(&url);
            }
            // (an HTTP status is an answer; no connection, a timeout or a cut-off body is not)
            regs.note_connection(
                &url,
                r.as_ref()
                    .err()
                    .is_some_and(|e| super::registry::connection_level(&format!("{e:#}"))),
            );
            match r {
                Ok(v) => return Ok(v),
                // (an answer that stays the same - a refused token - isn't asked again)
                Err(e) if !super::registry::transient(&format!("{e:#}")) => return Err(e),
                // (a registry that took the request and never finished answering: once more, not for minutes on end)
                Err(e) if attempt >= 2 && format!("{e:#}").contains("no complete response") => {
                    return Err(e)
                }
                Err(e) => last = Some(e),
            }
        }
        match last {
            Some(e) => Err(e),
            None => bail!("{url}: no response"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npm_aliases() {
        assert_eq!(
            unalias("string-width-cjs", "npm:string-width@^4.2.0"),
            (
                "string-width".into(),
                "^4.2.0".into(),
                Some("string-width-cjs".into())
            )
        );
        assert_eq!(
            unalias("@jest/react-is-18", "npm:react-is@^18.3.1"),
            (
                "react-is".into(),
                "^18.3.1".into(),
                Some("@jest/react-is-18".into())
            )
        );
        assert_eq!(
            unalias("x", "npm:@scope/pkg@1.0.0"),
            ("@scope/pkg".into(), "1.0.0".into(), Some("x".into()))
        );
        assert_eq!(
            unalias("x", "npm:@scope/pkg"),
            ("@scope/pkg".into(), "latest".into(), Some("x".into()))
        );
        assert_eq!(
            unalias("lodash", "^4"),
            ("lodash".into(), "^4".into(), None)
        );
    }
    use serde_json::json;

    #[test]
    fn release_age_skips_fresh_versions() {
        let meta = json!({
            "dist-tags": { "latest": "1.3.0" },
            "versions": { "1.1.0": {}, "1.2.0": {}, "1.3.0": {} },
            "time": { "1.1.0": "2026-01-01T00:00:00.000Z", "1.2.0": "2026-10-20T10:00:00.000Z", "1.3.0": "2026-10-27T09:30:00.000Z" }
        });
        let cutoff = parse_rfc3339("2026-10-26T12:00:00Z");
        assert_eq!(pick(&meta, "^1.0.0", None).as_deref(), Some("1.3.0"));
        assert_eq!(pick(&meta, "^1.0.0", cutoff).as_deref(), Some("1.2.0"));
        assert_eq!(pick(&meta, "latest", cutoff).as_deref(), Some("1.2.0"));
        assert_eq!(pick(&meta, "~1.3.0", cutoff), None);
        assert_eq!(parse_rfc3339("1970-01-02T00:00:01Z"), Some(86401));
    }

    /// Metadata trimmed for an earlier range keeps `latest`: a later range only that too-new version fits needs the
    /// whole metadata - judged with the cutoff (without it, 4.0.5 "fits" and ^4.0.0 failed instead of taking 4.0.4)
    #[test]
    fn trimmed_metadata_whose_only_fit_is_too_new_is_fetched_whole() {
        let whole = json!({
            "dist-tags": { "latest": "4.0.5" },
            "versions": { "3.1.0": {}, "4.0.4": {}, "4.0.5": {} },
            "time": { "3.1.0": "2020-10-19T09:07:17.684Z", "4.0.4": "2024-04-03T13:04:46.263Z", "4.0.5": "2026-11-20T13:08:14.825Z" }
        });
        let cutoff = parse_rfc3339("2026-11-19T20:00:00Z");
        let trimmed = keep_versions(whole.clone(), &["^3.0.0".to_string()]);
        assert!(trimmed.get("_partial").is_some());
        assert_eq!(pick(&trimmed, "^4.0.0", None).as_deref(), Some("4.0.5"));
        // (the check the resolver makes: nothing old enough fits → the whole metadata)
        assert_eq!(pick(&trimmed, "^4.0.0", cutoff), None);
        assert_eq!(pick(&whole, "^4.0.0", cutoff).as_deref(), Some("4.0.4"));
    }

    /// Metadata trimmed for an exact version answers a later range only when it kept that range's best version: an
    /// exact 7.15.0 kept (latest 8.0.0 aside), a ^7.13.0 asked after it needs the whole metadata for 7.29.18
    #[test]
    fn trimmed_metadata_without_the_ranges_best_version_is_fetched_whole() {
        let whole = json!({
            "dist-tags": { "latest": "8.0.0" },
            "versions": { "7.13.0": {}, "7.15.0": {}, "7.29.18": {}, "8.0.0": {} },
        });
        let trimmed = keep_versions(whole.clone(), &["7.15.0".to_string()]);
        assert!(trimmed.get("_partial").is_some());
        assert_eq!(pick(&trimmed, "^7.13.0", None).as_deref(), Some("7.15.0"));
        assert!(trimmed_short(&trimmed, "^7.13.0", None));
        assert!(!trimmed_short(&trimmed, "7.15.0", None));
        assert!(!trimmed_short(&trimmed, "^8.0.0", None));
        assert_eq!(pick(&whole, "^7.13.0", None).as_deref(), Some("7.29.18"));
    }

    /// A range reuses the highest fitting version among the workspace's and the visible ones; a version this run picked
    /// elsewhere only for a missing peer
    #[test]
    fn reuse_takes_the_highest_preferred_version_and_picked_ones_only_for_peers() {
        let existing: HashMap<String, Vec<(String, String)>> = HashMap::from([(
            "t".to_string(),
            vec![("1.0.0".to_string(), "t@1.0.0".to_string())],
        )]);
        let chosen: HashMap<String, Vec<String>> =
            HashMap::from([("t".to_string(), vec!["1.2.0".to_string()])]);
        let seen = vec![("1.1.0".to_string(), "t@1.1.0".to_string())];
        assert_eq!(
            reuse(&existing, &chosen, &seen, "t", "^1.0.0", false).as_deref(),
            Some("t@1.1.0")
        );
        assert_eq!(
            reuse(&existing, &chosen, &[], "t", "^1.0.0", false).as_deref(),
            Some("t@1.0.0")
        );
        assert_eq!(
            reuse(&HashMap::new(), &chosen, &[], "t", "^1.0.0", false),
            None
        );
        assert_eq!(
            reuse(&HashMap::new(), &chosen, &[], "t", "^1.0.0", true).as_deref(),
            Some("t@1.2.0")
        );
        // (an older lock's version for this very range, else the highest it keeps by name)
        let prefer: HashMap<String, Vec<String>> = HashMap::from([
            ("t@^1.0.0".to_string(), vec!["1.0.1".to_string()]),
            (
                "t".to_string(),
                vec!["1.0.0".to_string(), "1.3.0".to_string()],
            ),
        ]);
        assert_eq!(
            lock_preferred(&prefer, "t", "^1.0.0").as_deref(),
            Some("1.0.1")
        );
        assert_eq!(
            lock_preferred(&prefer, "t", "~1.3.0").as_deref(),
            Some("1.3.0")
        );
    }

    /// An older lock's version joins the preferred versions: the highest of them wins - a lower version visible from an
    /// ancestor or in the workspace doesn't settle the range when the lock keeps a higher one (that one comes from the
    /// registry: None), and does when the lock's is lower or the range has no lock entry
    #[test]
    fn a_locks_higher_version_beats_a_lower_visible_or_workspace_one() {
        let res = Resolution::default();
        let mut created_by: HashMap<String, Option<String>> = HashMap::new();
        let mut res = res;
        // p's parent g depends on t@1.0.0: visible from p's dependencies
        res.packages.insert(
            "g@1.0.0".into(),
            ResolvedPkg {
                id: "g@1.0.0".into(),
                name: "g".into(),
                version: "1.0.0".into(),
                integrity: String::new(),
                deps: vec!["t@1.0.0".into(), "p@1.0.0".into()],
                aliases: BTreeMap::new(),
                has_bin: false,
                meta: Value::Null,
                specs: vec![],
            },
        );
        created_by.insert("g@1.0.0".into(), None);
        created_by.insert("p@1.0.0".into(), Some("g@1.0.0".into()));
        let none: HashMap<String, Vec<(String, String)>> = HashMap::new();
        let chosen: HashMap<String, Vec<String>> = HashMap::new();
        let peers = std::collections::HashSet::new();
        let settle = |prefer: Option<&HashMap<String, Vec<String>>>,
                      existing: &HashMap<String, Vec<(String, String)>>| {
            settled(
                &res,
                &created_by,
                &none,
                &none,
                existing,
                &chosen,
                &peers,
                prefer,
                "t",
                "^1.0.0",
                Some("p@1.0.0"),
                "t",
            )
        };
        let higher: HashMap<String, Vec<String>> =
            HashMap::from([("t@^1.0.0".to_string(), vec!["1.2.0".to_string()])]);
        let lower: HashMap<String, Vec<String>> = HashMap::from([(
            "t".to_string(),
            vec!["0.9.0".to_string(), "1.0.0".to_string()],
        )]);
        assert_eq!(settle(None, &none).as_deref(), Some("t@1.0.0"));
        assert_eq!(settle(Some(&higher), &none), None);
        assert_eq!(settle(Some(&lower), &none).as_deref(), Some("t@1.0.0"));
        // (the workspace's version, the same)
        let existing: HashMap<String, Vec<(String, String)>> = HashMap::from([(
            "t".to_string(),
            vec![("1.1.0".to_string(), "t@1.1.0".to_string())],
        )]);
        assert_eq!(settle(Some(&higher), &existing), None);
        assert_eq!(settle(Some(&lower), &existing).as_deref(), Some("t@1.1.0"));
    }

    /// Trimmed metadata is fetched again whole once per package and run: not after a whole fetch of it failed, whatever
    /// a later range asks
    #[test]
    fn a_failed_whole_fetch_is_not_tried_again() {
        let trimmed = keep_versions(
            json!({ "dist-tags": { "latest": "8.0.0" }, "versions": { "7.15.0": {}, "7.29.18": {}, "8.0.0": {} } }),
            &["7.15.0".to_string()],
        );
        assert!(refetch_whole(true, false, &trimmed, "^7.13.0", None, None));
        assert!(!refetch_whole(true, true, &trimmed, "^7.13.0", None, None));
        assert!(!refetch_whole(
            false, false, &trimmed, "^7.13.0", None, None
        ));
        // (a lock's version it didn't keep: fetched again, once)
        assert!(refetch_whole(
            true,
            false,
            &trimmed,
            "7.15.0 || 7.29.18",
            None,
            Some("7.29.18")
        ));
        assert!(!refetch_whole(
            true,
            true,
            &trimmed,
            "7.15.0 || 7.29.18",
            None,
            Some("7.29.18")
        ));
        assert!(!refetch_whole(
            true,
            false,
            &trimmed,
            "7.15.0",
            None,
            Some("7.15.0")
        ));
    }
}
