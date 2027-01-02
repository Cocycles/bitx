//! `bitx export`: send what the remote doesn't have yet, the way legacy's export does
//! (scope/export/export.main.runtime.ts): per component, the versions after the remote head (the
//! component's local history), their files/edges/graph/artifact objects as stored - less the immutable ones the
//! target scope already holds (`drop_what_target_has`) - and the Component object with its local state dropped
//! and the remote recorded. After the remote accepts, the local
//! scope and workspace record it (remote refs, the scope in .bitmap / bit.lock, staged files cleared).
//!
//! Targets: a `file://` scope (the remote's merge done here, like legacy's bare-scope export), a scope
//! server (put → ExportValidate → ExportPersist), or bit.cloud's central hub.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use crate::program::BIT;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};

use crate::hash::sha1_hex;
use crate::heads::{diverge, Heads, Lane, LaneId, RemoteRefs, VersionGraph};
use crate::models::{ComponentId, ModelComponent};
use crate::object::{ObjectType, RawObject};
use crate::repo::{read_json_opt, Repository, Transaction};
use crate::workspace::Workspace;

#[derive(Debug, Clone)]
pub struct ExportedComponent {
    pub id: ComponentId,
    pub head: String,
    pub versions: usize,
    /// the versions sent, oldest first (tags as tags, snaps as hashes)
    pub version_names: Vec<String>,
    pub new_component: bool,
}

#[derive(Debug, Default)]
pub struct ExportReport {
    /// remote scope → components exported there
    pub by_scope: BTreeMap<String, Vec<ExportedComponent>>,
    pub objects: usize,
    /// the compressed size of the objects sent (what goes over the wire, before framing)
    pub bytes: usize,
    pub lane: Option<LaneId>,
    pub nothing_to_export: bool,
    /// the Ripple CI jobs bit.cloud started for the export
    pub ripple_jobs: Vec<String>,
    /// bit.cloud answered the export: its answer lists every Ripple CI job it started (none listed: it started none,
    /// as for an export that only deletes). False for an export elsewhere, or whose answer was lost.
    pub ripple_answered: bool,
    /// the scopes this export created on bit.cloud (see scope_create)
    pub created_scopes: Vec<String>,
    /// the exported components whose package name Bit Cloud doesn't serve, with the registry their build publishes
    /// to - information for the output, never a reason to stop
    pub custom_packages: Vec<(ComponentId, crate::package_naming::CustomPackage)>,
    /// `--check`: the Versions the export would send, validated as bit.cloud validates them (nothing sent)
    pub version_check: Option<VersionCheck>,
}

/// The Versions an export would send, validated as bit.cloud validates a Version it stores ([`crate::version_validator`]).
#[derive(Debug, Default)]
pub struct VersionCheck {
    pub checked: usize,
    pub invalid: Vec<InvalidVersion>,
}

/// A Version bit.cloud would refuse to store: of `id` at `version` (its tag, else its hash), each failure, and how to
/// redo it.
#[derive(Debug)]
pub struct InvalidVersion {
    pub id: ComponentId,
    pub version: String,
    pub errors: Vec<String>,
    pub fix: String,
}

impl VersionCheck {
    /// Each invalid Version with its failures and how to redo it (`outcome`: what didn't happen).
    pub fn message(&self, outcome: &str) -> String {
        let mut out = format!(
            "{} {} bit.cloud would refuse to store, {outcome}:",
            self.invalid.len(),
            if self.invalid.len() == 1 { "version" } else { "versions" }
        );
        for i in &self.invalid {
            out.push_str(&format!("\n  {}@{}:\n{}\n    {}", i.id, i.version, crate::version_validator::bullet_list(&i.errors, "    "), i.fix));
        }
        out
    }
}

/// A Ripple CI job's page on bit.cloud (the lane's, when the export was a lane)
pub fn ripple_job_url(lane: Option<&LaneId>, job: &str) -> String {
    match lane {
        Some(l) => format!("https://bit.cloud/{}/~lane/{}/~ripple-ci/job/{job}", l.scope.replacen('.', "/", 1), l.name),
        None => format!("https://bit.cloud/ripple-ci/job/{job}"),
    }
}

/// `2026-11-01T05:12:09.123Z`
pub fn iso_now() -> String {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let (secs, ms) = (d.as_secs() as i64, d.subsec_millis());
    // days since the epoch to a civil date (Howard Hinnant's algorithm)
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let t = secs.rem_euclid(86_400);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z", t / 3600, t % 3600 / 60, t % 60)
}

/// Where a scope's objects go.
#[derive(Debug, Clone)]
pub enum Target {
    /// a scope directory (`file://` remote): merged here
    File(PathBuf),
    /// a scope server (self-hosted / scope.json remote over http)
    Direct(String),
    /// bit.cloud's central exporter
    Hub,
}

/// One object to send: its hash, type and the bytes as stored (deflated).
struct Outgoing {
    hash: String,
    kind: ObjectType,
    compressed: Vec<u8>,
}

/// An export's request is running (uploading, or bit.cloud storing it): the CLI's Ctrl-C doesn't end it then.
pub static IN_FLIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The heads bit.cloud has for `comps`, from the scope itself: the lane object's, or on main each Component's.
fn remote_heads(remote: &crate::remote::Remote, scope: &str, lane: Option<&LaneId>, comps: &[&Plan]) -> HashMap<ComponentId, String> {
    match lane {
        Some(l) => remote
            .fetch_direct(&l.scope, &[l.to_string()], json!({ "type": "lane" }))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|o| o.object.json_value().ok())
            .flat_map(|v| v["components"].as_array().cloned().unwrap_or_default())
            .filter_map(|c| Some((ComponentId::new(c["id"]["scope"].as_str()?, c["id"]["name"].as_str()?), c["head"].as_str()?.to_string())))
            .collect(),
        None => {
            let hashes: Vec<String> = comps.iter().map(|p| p.id.object_hash()).collect();
            remote
                .fetch_direct(scope, &hashes, json!({ "type": "object", "withoutDependencies": true }))
                .ok()
                .into_iter()
                .flatten()
                .filter_map(|o| o.object.json_value().ok())
                .filter_map(|v| Some((ComponentId::new(v["scope"].as_str()?, v["name"].as_str()?), v["head"].as_str()?.to_string())))
                .collect()
        }
    }
}

/// Whether bit.cloud has every component of `comps` at the head sent (a queued or lost export it completed).
fn remote_has_heads(remote: &crate::remote::Remote, scope: &str, lane: Option<&LaneId>, comps: &[&Plan]) -> bool {
    let heads = remote_heads(remote, scope, lane, comps);
    comps.iter().all(|p| heads.get(&p.id) == Some(&p.head))
}

/// The first wait before a queued export is sent again (doubled after each): 15s, else `BITX_EXPORT_BUSY_RETRY_MS`.
fn busy_retry_wait() -> std::time::Duration {
    std::time::Duration::from_millis(std::env::var("BITX_EXPORT_BUSY_RETRY_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(15_000))
}

/// An export bit.cloud queued (`queued`) behind another of the scope, waited out for at most `budget`: sent again
/// after a growing wait (bit.cloud's exporter itself waits a minute for the scope each time), unless bit.cloud's
/// heads show it completed the queued export meanwhile (then `Value::Null`: its answer, and its Ripple CI jobs, are
/// unknown). Still queued at the end: the last ExportQueued, with how long it was waited for.
fn wait_out_queue(remote: &crate::remote::Remote, scope: &str, lane: Option<&LaneId>, comps: &[&Plan], queued: anyhow::Error, budget: std::time::Duration, send: &dyn Fn() -> Result<Value>) -> Result<Value> {
    let started = std::time::Instant::now();
    let mut wait = busy_retry_wait();
    let mut sent = 1u32;
    let mut last = queued;
    loop {
        let Some(q) = last.downcast_ref::<crate::remote::ExportQueued>().cloned() else { return Err(last) };
        if started.elapsed() + wait > budget {
            // what bit.cloud shows once it completed it: the lane, or each component's version
            let pending = match lane {
                Some(l) => vec![format!("lane {l}")],
                None => comps.iter().map(|p| format!("{}@{}", p.id, p.model.display_version(&p.head))).collect(),
            };
            return Err(anyhow::Error::new(crate::remote::ExportQueued { waited: Some((started.elapsed(), sent)), ci: true, pending, ..q }));
        }
        let age = q.holding_for().map(|d| format!(" (holding it {}s)", d.as_secs())).unwrap_or_default();
        crate::progress::log(&format!("export: {scope} is busy with export {}{age}; sending again in {}s", q.current, wait.as_secs()));
        crate::progress::phase(format!("bit.cloud is busy with another export of {scope} ({}): sending again in {}s", q.current, wait.as_secs()), 0);
        std::thread::sleep(wait);
        wait *= 2;
        if remote_has_heads(remote, scope, lane, comps) {
            crate::progress::step(format!("bit.cloud completed the queued export (queued behind export {})", q.current), Some(started.elapsed()));
            return Ok(Value::Null);
        }
        sent += 1;
        match send() {
            Ok(d) => return Ok(d),
            Err(e) => last = e,
        }
    }
}

/// After a lost answer: bit.cloud's heads checked every 15s, from the scope itself (the lane object, or on main
/// each Component), until every exported component is at the head sent - then the export is recorded like
/// any other. Not there after 2 minutes: the export is sent again (`resend`, at most 3 times) - safe whatever
/// happened (bit.cloud takes the same objects again as a no-op, or queues it behind the first), and it covers
/// an upload bit.cloud never fully received. No time limit: Ctrl-C stops waiting (nothing local changed).
fn wait_for_remote_heads(remote: &crate::remote::Remote, scope: &str, lane: Option<&LaneId>, comps: &[&Plan], why: &str, resend: &dyn Fn() -> Result<()>) -> Result<()> {
    crate::progress::log(&format!("export: {why}; waiting for {scope}'s heads"));
    let started = std::time::Instant::now();
    let mut since_sent = std::time::Instant::now();
    let mut resends = 0;
    loop {
        let remote_heads = remote_heads(remote, scope, lane, comps);
        let there = comps.iter().filter(|p| remote_heads.get(&p.id) == Some(&p.head)).count();
        if there == comps.len() {
            crate::progress::step(format!("bit.cloud has the export (confirmed by its heads after the answer was lost: {why})"), Some(started.elapsed()));
            return Ok(());
        }
        if resends < 3 && since_sent.elapsed().as_secs() >= 120 {
            resends += 1;
            crate::progress::log(&format!("export: not on {scope} after 2 minutes, sending it again ({resends} of 3)"));
            match resend() {
                Ok(()) => {
                    crate::progress::step(format!("bit.cloud stored the export (sent again after the answer was lost: {why})"), Some(started.elapsed()));
                    return Ok(());
                }
                // lost again, or queued behind the first: keep waiting for the heads
                Err(e) if e.downcast_ref::<crate::remote::AnswerLost>().is_some() || e.downcast_ref::<crate::remote::ExportQueued>().is_some() => {
                    crate::progress::log(&format!("export: sending again: {e:#}"));
                }
                Err(e) => return Err(e.context("sending the export again after the answer was lost")),
            }
            since_sent = std::time::Instant::now();
        }
        crate::progress::phase(
            format!("the answer was lost after the upload ({why}) · waiting for bit.cloud to store it: {there} of {} components there · Ctrl-C stops waiting, nothing is lost", comps.len()),
            0,
        );
        std::thread::sleep(std::time::Duration::from_secs(15));
    }
}

/// legacy's export-validate on the receiving scope (throwForMissingLocalDependencies), for a scope directory: each
/// head being sent, its flattened dependencies in this scope must be there after the export - the scope has the
/// dependency's version, or the export sends it. Else nothing is exported (a scope server checks this itself).
fn throw_for_missing_in_scope_dir(dir: &Path, repo: &Repository, scope: &str, comps: &[&Plan], sent: &BTreeSet<String>) -> Result<()> {
    let target = Repository::open(dir).ok();
    let ours_by_id: HashMap<&ComponentId, &ModelComponent> = comps.iter().map(|c| (&c.id, &c.model)).collect();
    // each dependency's Component in the scope loaded once, and each (dependency, version) checked once: the heads of
    // a deep graph share most of their flattened dependencies (200 chained components: ~20,000 pairs, 200 distinct)
    let mut theirs_of: HashMap<ComponentId, Option<ModelComponent>> = HashMap::new();
    let mut checked: HashSet<(ComponentId, String)> = HashSet::new();
    for p in comps.iter().filter(|p| p.versions.contains(&p.head)) {
        let Some(v) = crate::models::Version::load(repo, &p.head)? else { continue };
        for (dep, ver) in crate::merge_lane_scope::flattened_deps(repo, &v)? {
            if dep.scope != scope {
                continue;
            }
            let ver = ver.unwrap_or_default();
            if !checked.insert((dep.clone(), ver.clone())) {
                continue;
            }
            let theirs = theirs_of.entry(dep.clone()).or_insert_with(|| target.as_ref().and_then(|t| ModelComponent::load(t, &dep).ok().flatten()));
            let ours = ours_by_id.get(&dep).copied();
            let hash = theirs.as_ref().and_then(|m| m.resolve(&ver)).or_else(|| ours.and_then(|m| m.resolve(&ver)));
            let there = (theirs.is_some() || ours.is_some()) && hash.is_some_and(|h| sent.contains(&h) || target.as_ref().is_some_and(|t| t.has(&h)));
            if !there {
                let dependent = format!("{}@{}", p.id, p.model.display_version(&p.head));
                let dep = if ver.is_empty() { dep.to_string() } else { format!("{dep}@{ver}") };
                bail!("the component dependency \"{dep}\" required by \"{dependent}\" was not found in the scope {scope} ({}): export it too, or export it first. nothing was exported", dir.display());
            }
        }
    }
    Ok(())
}

/// A version exported on its own whose dependency (a component or an aspect, in the same scope) only exists in a
/// version left out of the export can't land: the remote would miss it (legacy's remote throws ComponentNotFound).
fn throw_for_unexported_dependencies(repo: &Repository, plans: &[Plan], left_out: &[(ComponentId, BTreeSet<String>)]) -> Result<()> {
    for p in plans {
        for hash in &p.versions {
            let Some(v) = crate::models::Version::load(repo, hash)? else { continue };
            for d in v.value["flattenedDependencies"].as_array().into_iter().flatten() {
                let (Some(scope), Some(name), Some(ver)) = (d["scope"].as_str(), d["name"].as_str(), d["version"].as_str()) else { continue };
                if scope != p.id.scope {
                    continue;
                }
                if left_out.iter().any(|(id, versions)| id.scope == scope && id.name == name && versions.contains(ver)) {
                    bail!("component {scope}/{name}@{ver} was not found: {} depends on it, export them together", p.id);
                }
            }
        }
    }
    Ok(())
}

struct Plan {
    id: ComponentId,
    model: ModelComponent,
    head: String,
    /// versions the remote doesn't have, oldest first
    versions: Vec<String>,
    new_component: bool,
}

#[derive(Default)]
pub struct ExportOptions {
    pub dry_run: bool,
    /// only the components matching these (on main; on a lane only with --all / --all-versions, to re-send these lane
    /// components - else a lane is exported as a whole)
    pub patterns: Vec<String>,
    /// legacy's --all / --all-versions (the same there): every workspace component, with every version the
    /// local scope has - sent even when the remote has them (to repair a remote missing or corrupting them)
    pub all_versions: bool,
    /// --head-only: every workspace component's head only, staged or not (a previous export that failed but
    /// shows as exported locally)
    pub head_only: bool,
    /// --fork-lane-new-scope: a new lane forked from another scope's lane may go to its own scope (with the
    /// components it inherited unchanged); without it, that's refused like legacy
    pub fork_lane_new_scope: bool,
    /// --origin-directly: to each scope's server (put, validate, persist), not bit.cloud's exporter
    pub origin_directly: bool,
    /// --resume <id>: an export the scopes hold as pending under this id (a direct export that failed to
    /// persist) - validated and persisted, nothing sent again
    pub resume: Option<String>,
    /// a CI export's git context (`bitx ci pr` / `ci merge`), sent to bit.cloud's exporter in the push-options header
    pub git: Option<crate::git_context::GitContext>,
    /// `--create-scopes`: a missing bit.cloud scope is created when the user may create it, without asking (also
    /// BITX_CREATE_SCOPES=1)
    pub create_scopes: bool,
    /// an interactive terminal's yes/no question, for an admin whose export needs a missing scope
    pub ask_create_scope: Option<fn(&str) -> bool>,
    /// Versions the remote has that changed here, sent along with their component's export (legacy pushToScopes
    /// `includeParents`: the snaps a tag-from-scope marked hidden)
    pub resend: Vec<(ComponentId, String)>,
    /// legacy's `exportOrigin` sent to bit.cloud (none: `export`; update-dependencies and `_tag` send theirs)
    pub origin: Option<&'static str>,
    /// only these components (a bare-scope merge pushes the components it merged, legacy pushToScopes' `ids`)
    pub only: Option<BTreeSet<ComponentId>>,
    /// a CI export: bit.cloud queueing it behind another export of the scope is waited out for this long (sent
    /// again), and said for a CI job; none: a terminal's export reports the queue at once
    pub busy_wait: Option<std::time::Duration>,
    /// `--check`: only validate the Versions the export would send ([`ExportReport::version_check`]) - no remote is
    /// contacted and nothing is written
    pub check: bool,
}

/// Versions whose env is one of bitx's built-in envs (`cocycles.envs/python@1.0.0`) are exported only once the env is
/// on its scope - at that version or later - or goes in this very export: an exported version records its env for
/// good, and whoever imports it fetches the env from there. The scope is looked up as any other (a configured remote
/// first, a local one in tests). `BITX_EXPORT_BITX_ENVS=1` skips the check.
fn bitx_env_guard(repo: &Repository, plans: &[Plan], remote: &crate::remote::Remote) -> Result<()> {
    if std::env::var("BITX_EXPORT_BITX_ENVS").is_ok_and(|v| v == "1") {
        return Ok(());
    }
    // the envs these versions record: (component, env id, its version - none for a version recorded before core envs
    // had versions)
    // (every version exported, not only the first: each env version recorded has to be on its scope)
    let mut needed: Vec<(ComponentId, String, Option<String>)> = Vec::new();
    for p in plans {
        for h in &p.versions {
            let Some(env) = crate::models::Version::load(repo, h).ok().flatten().and_then(|v| crate::snap::env_of(&v.value)).filter(|e| crate::env_policy::is_bitx_env(e)) else { continue };
            let (id, ver) = match env.split_once('@') {
                Some((i, v)) => (i.to_string(), Some(v.to_string())),
                None => (env.clone(), None),
            };
            if !needed.iter().any(|(c, i, v)| *c == p.id && *i == id && *v == ver) {
                needed.push((p.id.clone(), id, ver));
            }
        }
    }
    if needed.is_empty() {
        return Ok(());
    }
    // the env components this export carries, with their tags
    let exported: Vec<(String, Vec<String>)> = plans.iter().map(|p| (p.id.to_string(), p.versions.iter().filter_map(|h| p.model.tag_of(h)).collect())).collect();
    // an env's tags on its scope: its Component object, fetched (only read, never written to the local scope) - the
    // very version recorded has to be there, not merely a later head (a snap's hash says nothing of versions)
    let mut on_remote: std::collections::HashMap<String, Result<Option<Vec<String>>, String>> = std::collections::HashMap::new();
    let mut held: Vec<String> = Vec::new();
    let mut why: Option<String> = None;
    for (comp, env, ver) in &needed {
        // (an env recorded without a version: a released one - a scope with only snaps of it doesn't do)
        let has = |tags: &[String]| match ver {
            Some(v) => tags.iter().any(|t| t == v),
            None => !tags.is_empty(),
        };
        if exported.iter().any(|(id, tags)| id == env && has(tags)) {
            continue;
        }
        let tags = on_remote.entry(env.clone()).or_insert_with(|| remote_tags(remote, env));
        let on_scope = match tags {
            Ok(Some(t)) => has(t),
            Ok(None) => false,
            Err(e) => {
                why.get_or_insert_with(|| format!("{}: {e}", env.split('/').next().unwrap_or(env)));
                false
            }
        };
        if !on_scope {
            held.push(format!("{comp} ({env}{})", ver.as_ref().map(|v| format!("@{v}")).unwrap_or_default()));
        }
    }
    if held.is_empty() {
        return Ok(());
    }
    Err(EnvsNotOnScope(format!(
        "these components can't be exported yet - their env isn't on its scope:\n  {}\n  {}their versions stay in this workspace; everything else exports as usual once they're left out ({BIT} export <other components>)",
        held.join("\n  "),
        why.map(|w| format!("({w})\n  ")).unwrap_or_default()
    ))
    .into())
}

/// The export refused because components' env isn't on its scope (`bitx_env_guard`): what a dry run (`ci pr
/// --dry-run`) reports too, as the export would fail on it.
#[derive(Debug)]
pub struct EnvsNotOnScope(pub String);

impl std::fmt::Display for EnvsNotOnScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EnvsNotOnScope {}

/// The tags a component has on its scope (`env`: `scope/name`): None when the scope doesn't have it.
fn remote_tags(remote: &crate::remote::Remote, env: &str) -> Result<Option<Vec<String>>, String> {
    let (scope, name) = env.split_once('/').unwrap_or((env, ""));
    let hash = ComponentId::new(scope, name).object_hash();
    let opts = serde_json::json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true });
    let got = remote.fetch(scope, std::slice::from_ref(&hash), opts.clone()).map_err(|e| format!("{e:#}"))?;
    let Some(f) = got.iter().find(|f| f.object.kind == crate::object::ObjectType::Component) else { return Ok(None) };
    let model = crate::models::ModelComponent::from_raw(&f.object).map_err(|e| format!("{e:#}"))?;
    let tags = model.tags();
    // (a version deleted on its scope isn't one to build with - as import has it: its own Version recording the
    // deletion, or the head's deletion range taking it in; its Versions and the head fetched in one request)
    let head = model.head();
    let mut hashes: Vec<String> = tags.iter().map(|(_, h)| h.clone()).collect();
    hashes.extend(head.clone().filter(|h| !hashes.contains(h)));
    let got = if hashes.is_empty() { Vec::new() } else { remote.fetch(scope, &hashes, opts).map_err(|e| format!("{e:#}"))? };
    let versions: HashMap<String, crate::models::Version> = got.iter().filter(|f| f.object.kind == ObjectType::Version).filter_map(|f| crate::models::Version::from_raw(&f.object).ok()).map(|v| (v.hash.clone(), v)).collect();
    let range = head
        .and_then(|h| versions.get(&h))
        .and_then(|v| v.value["extensions"].as_array()?.iter().find(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove")).map(|e| e["config"]["range"].clone()))
        .and_then(|r| r.as_str().and_then(crate::install::range::Range::parse));
    let deleted = |t: &str, h: &str| versions.get(h).is_some_and(crate::import::is_deleted) || range.as_ref().zip(crate::semver::Semver::parse(t)).is_some_and(|(r, t)| r.satisfies(&t));
    Ok(Some(tags.into_iter().filter(|(t, h)| !deleted(t, h)).map(|(t, _)| t).collect()))
}

pub fn export(ws: &Workspace, remote: &crate::remote::Remote, dry_run: bool) -> Result<ExportReport> {
    export_with(ws, remote, &ExportOptions { dry_run, ..Default::default() })
}

pub fn export_with(ws: &Workspace, remote: &crate::remote::Remote, opts: &ExportOptions) -> Result<ExportReport> {
    let report = export_objects(ws, remote, opts)?;
    // what else watches this workspace (an IDE) refreshes the exported components' state
    if !opts.dry_run && !opts.check && !report.nothing_to_export {
        crate::watch::publish_event(&ws.scope_path, "onPostExport");
    }
    Ok(report)
}

fn export_objects(ws: &Workspace, remote: &crate::remote::Remote, opts: &ExportOptions) -> Result<ExportReport> {
    let dry_run = opts.dry_run;
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    // what status would sync (an entry that lost its version): exported from the scope's versions
    if !dry_run && !opts.check && crate::status::sync_bitmap_with_scope(ws, &mut bitmap, &repo)? {
        bitmap = ws.bitmap()?;
    }
    let lane_id = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let lane = match &lane_id {
        Some(l) => Some(Lane::load(&repo, l)?.ok_or_else(|| anyhow!("lane {l} isn't in the local scope"))?),
        None => None,
    };
    let new_ids: BTreeSet<ComponentId> = bitmap.entries.iter().filter(|e| e.scope().is_empty()).map(|e| e.id()).collect();
    // a new lane forked from a lane in another scope: legacy refuses to export it to its own scope unless asked
    let cross_scope_fork = lane.as_ref().is_some_and(|l| l.is_new && l.forked_from.as_ref().is_some_and(|f| f.scope != l.id.scope));
    if let (true, false, Some(l)) = (cross_scope_fork, opts.fork_lane_new_scope, &lane) {
        let f = l.forked_from.as_ref().expect("forked");
        bail!(
            "the current lane {} was forked from {f} and is about to export to a different scope ({}) than the original lane ({}).\n  \
             on large lanes with a long history, that exports lots of objects to the new scope, some of which may be missing locally.\n  \
             to use the original scope: {BIT} lane change-scope {} {}; else run the export again with --fork-lane-new-scope",
            l.id, l.id.scope, f.scope, l.id.name, f.scope
        );
    }

    // 1. what to export: components whose local history is ahead of their remote head
    let mut plans: Vec<Plan> = Vec::new();
    if opts.all_versions || opts.head_only {
        plans = all_versions_plans(&repo, &bitmap, lane.as_ref(), &new_ids)?;
        if opts.head_only && !opts.all_versions {
            for p in plans.iter_mut() {
                p.versions = vec![p.head.clone()];
            }
        }
    } else {
        for st in staged_with(&repo, &bitmap, lane.as_ref(), true)? {
            if !bitmap.entries.iter().any(|e| e.id() == st.id) {
                crate::progress::log(&format!("export: {} isn't in .bitmap any more; its local versions are exported from the scope", st.id));
            }
            if st.diverged {
                bail!("{}: the remote has versions this workspace doesn't (run \"{BIT} import\" / merge first)", st.id);
            }
            let new_component = new_ids.contains(&st.id);
            plans.push(Plan { id: st.id, model: st.model, head: st.head, versions: st.versions, new_component });
        }
    }
    if let Some(only) = &opts.only {
        plans.retain(|p| only.contains(&p.id));
    }
    // --fork-lane-new-scope: the new scope has none of the lane - the components inherited unchanged go too (their
    // lane head), else it would reject a lane referencing components it doesn't have
    if cross_scope_fork && !opts.all_versions && !opts.head_only {
        if plans.is_empty() {
            bail!("the forked lane has no changes: to export all its components, run {BIT} export --all");
        }
        let have: BTreeSet<ComponentId> = plans.iter().map(|p| p.id.clone()).collect();
        let inherited: Vec<Plan> = all_versions_plans(&repo, &bitmap, lane.as_ref(), &new_ids)?
            .into_iter()
            .filter(|p| !have.contains(&p.id))
            .map(|mut p| {
                p.versions = vec![p.head.clone()];
                p
            })
            .collect();
        plans.extend(inherited);
        // the snaps made on the original lane, in each head's history, go too: they live only on the original lane's
        // scope, so the new scope's history breaks once that lane is deleted (legacy getLaneOriginAncestors). main's
        // snaps stay out (lean lanes). those missing locally (a lane imported with its heads only) are fetched from the
        // original lane's scope first, best effort: without them the export goes on, as legacy's
        let forked_from = lane.as_ref().and_then(|l| l.forked_from.clone()).expect("a fork");
        for p in plans.iter_mut() {
            let mut ancestors = lane_origin_ancestors(&repo, &p.model, &p.head);
            for _ in 0..20 {
                if ancestors.1.is_empty() || dry_run || opts.check {
                    break;
                }
                let before = ancestors.1.clone();
                if let Err(e) = crate::import::fetch_objects_into(&repo, remote, &forked_from.scope, Some(&forked_from.to_string()), &before) {
                    crate::progress::log(&format!("export: unable to fetch the snaps of the forked-from lane {forked_from}, the export continues without them: {e:#}"));
                    break;
                }
                ancestors = lane_origin_ancestors(&repo, &p.model, &p.head);
                if ancestors.1 == before {
                    break;
                }
            }
            let extra: Vec<String> = ancestors.0.into_iter().filter(|v| !p.versions.contains(v)).collect();
            p.versions.splice(0..0, extra);
        }
    }
    // a squashed head pinning a non-head snap of another component being exported (a squash took it out of that
    // component's history): that snap goes along, so the remote has every version the heads reference (legacy
    // addReferencedSnapsIfPossible)
    {
        // (legacy exports scope by scope: only a dependency exported to the same scope as its dependent)
        let squashed_heads: std::cell::RefCell<HashMap<usize, bool>> = Default::default();
        let plan_index: HashMap<(&str, &str), usize> = plans.iter().enumerate().map(|(i, p)| ((p.id.scope.as_str(), p.id.name.as_str()), i)).collect();
        let extra: Vec<(usize, String)> = plans
            .iter()
            .filter_map(|p| crate::models::Version::load(&repo, &p.head).ok().flatten().map(|v| (p.id.scope.clone(), v)))
            .flat_map(|(dep_scope, v)| v.value["flattenedDependencies"].as_array().cloned().unwrap_or_default().into_iter().map(move |d| (dep_scope.clone(), d)))
            .filter_map(|(dependent_scope, d)| {
                let (scope, name, ver) = (d["scope"].as_str()?, d["name"].as_str()?, d["version"].as_str()?);
                if lane_id.is_none() && scope != dependent_scope {
                    return None;
                }
                let idx = *plan_index.get(&(scope, name))?;
                if !crate::hash::is_hash(ver) || plans[idx].head == ver || plans[idx].versions.iter().any(|x| x == ver) {
                    return None;
                }
                // only after a squash took snaps out of the dependency's own history (its head is squashed) - loaded
                // last, once per dependency: every dependent's flattened dependencies name it
                let dep_squashed = *squashed_heads.borrow_mut().entry(idx).or_insert_with(|| crate::models::Version::load(&repo, &plans[idx].head).ok().flatten().is_some_and(|hv| hv.value.get("squashed").is_some_and(|x| !x.is_null())));
                (dep_squashed && repo.has(ver)).then(|| (idx, ver.to_string()))
            })
            .collect();
        for (idx, ver) in extra {
            if !plans[idx].versions.contains(&ver) {
                plans[idx].versions.insert(0, ver);
            }
        }
    }
    if let (false, Some(l)) = (opts.patterns.is_empty(), &lane) {
        // ids on a lane only re-send specific lane components (--all / --all-versions: their objects are missing or
        // corrupted on the remote); a regular lane export always sends every staged component (legacy)
        if !opts.all_versions {
            bail!("on a lane, export sends the lane as a whole: run {BIT} export without component names (or with --all / --all-versions to re-send only these components)");
        }
        let mut selected: BTreeSet<ComponentId> = BTreeSet::new();
        for p in &opts.patterns {
            if crate::pattern::is_pattern(p) {
                let hits: Vec<&ComponentId> = l.components.keys().filter(|id| crate::models::matches_pattern(id, p)).collect();
                if hits.is_empty() {
                    bail!("\"{p}\" does not match any component of the current lane");
                }
                selected.extend(hits.into_iter().cloned());
                continue;
            }
            let p_id = p.split('@').next().unwrap_or(p);
            let hit = l.components.keys().find(|id| id.to_string() == p_id || id.name == p_id || bitmap.entries.iter().any(|e| e.name() == p_id && e.id() == **id));
            match hit {
                Some(id) => {
                    selected.insert(id.clone());
                }
                None => bail!("\"{p_id}\" is not part of the current lane"),
            }
        }
        // the lane object goes with the heads of all its components: a staged snap of a component left out would
        // reach the remote lane without its Version
        let not_selected: Vec<String> = staged_with(&repo, &bitmap, lane.as_ref(), false)?.into_iter().filter(|s| !selected.contains(&s.id)).map(|s| s.id.to_string()).collect();
        if !not_selected.is_empty() {
            bail!(
                "unable to export only some of the lane components while the following have staged snaps:\n{}\nplease export the lane without ids first",
                not_selected.join("\n")
            );
        }
        plans.retain(|p| selected.contains(&p.id));
    } else if !opts.patterns.is_empty() {
        // an id (not a pattern) names a workspace component (legacy MissingBitMapComponent)
        for p in opts.patterns.iter().filter(|p| !crate::pattern::is_pattern(p)) {
            let p_id = p.split('@').next().unwrap_or(p);
            if !bitmap.entries.iter().any(|e| e.id().to_string() == p_id || e.name() == p_id) {
                bail!("error: component \"{p_id}\" was not found on your local workspace.\nplease specify a valid component ID or track the component using '{BIT} create' (see '{BIT} create --help' for more information)");
            }
        }
        let hit = |id: &ComponentId| opts.patterns.iter().any(|p| crate::models::matches_pattern(id, p));
        // (legacy's filterComponentsByWildcard: a pattern matching none of the components to export exports nothing,
        // an error rather than "nothing to export")
        for p in opts.patterns.iter().filter(|p| crate::pattern::is_pattern(p)) {
            if !plans.iter().any(|plan| crate::models::matches_pattern(&plan.id, p)) && !bitmap.entries.iter().any(|e| crate::models::matches_pattern(&e.id(), p)) {
                return Err(crate::pattern::no_match(p));
            }
        }
        // the versions left out of the export: (id, their hashes and tags)
        let left_out: Vec<(ComponentId, BTreeSet<String>)> = plans
            .iter()
            .filter(|p| !hit(&p.id))
            .map(|p| (p.id.clone(), p.versions.iter().flat_map(|h| [Some(h.clone()), p.model.tag_of(h)]).flatten().collect()))
            .collect();
        plans.retain(|p| hit(&p.id));
        throw_for_unexported_dependencies(&repo, &plans, &left_out)?;
    }
    // --check: the Versions this export would send, validated - no remote contacted, nothing written
    if opts.check {
        let check = check_versions(&repo, &plans, opts, lane.as_ref())?;
        return Ok(ExportReport { lane: lane_id.clone(), nothing_to_export: plans.is_empty(), version_check: Some(check), ..Default::default() });
    }
    let mut report = ExportReport { lane: lane_id.clone(), ..Default::default() };
    // (a new lane goes anyway, with nothing staged: the remote gets the lane object - legacy exports it)
    bitx_env_guard(&repo, &plans, remote)?;
    if plans.is_empty() && !lane.as_ref().is_some_and(|l| l.is_new) {
        report.nothing_to_export = true;
        return Ok(report);
    }

    // a lane's new component whose default scope (not the lane's) already has a component by that name: the two
    // could never be merged (legacy refuses; a scope that's missing or denied has nothing to conflict with)
    if let Some(l) = &lane_id {
        let mut by_default_scope: BTreeMap<String, Vec<&ComponentId>> = BTreeMap::new();
        for p in plans.iter().filter(|p| p.new_component && p.id.scope != l.scope) {
            by_default_scope.entry(p.id.scope.clone()).or_default().push(&p.id);
        }
        for (scope, ids) in by_default_scope {
            // (a scope that's missing or denied has nothing to conflict with; one that couldn't be asked - the network,
            // a server error - can't be said not to: the export stops rather than send a lane that can never merge)
            let listed = match remote.list(&scope, None) {
                Ok(l) => l,
                Err(e) => {
                    let msg = format!("{e:#}").to_lowercase();
                    // ("scope ID x is invalid": resolving a scope bit.cloud doesn't know - a missing scope, as legacy reads it)
                    let missing_or_denied = ["not found", "permission denied", "access denied", "don't have access", "has no index.json", "is not a bit scope", "no such file"].iter().any(|m| msg.contains(m))
                        || (msg.contains(&format!("scope id {} is invalid", scope.to_lowercase())));
                    if missing_or_denied && !crate::remote::is_unreachable(&e) {
                        continue;
                    }
                    bail!("unable to export the lane: couldn't check whether the scope \"{scope}\" already has a component named like the lane's new {} ({e:#}). try again", ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", "));
                }
            };
            if let Some(id) = ids.iter().find(|id| listed.iter().any(|(x, _)| x == **id)) {
                bail!(
                    "unable to export a lane with a new component \"{id}\", which has the default-scope \"{scope}\".\n  this scope already has a component with the same name. as such, it'll be impossible to merge the lane later because these two components are different"
                );
            }
        }
    }

    // 2. per remote scope: the objects
    let mut by_scope: BTreeMap<String, Vec<&Plan>> = BTreeMap::new();
    for p in &plans {
        // a lane goes to its own scope as a whole; on main each component to its scope
        let scope = lane_id.as_ref().map(|l| l.scope.clone()).unwrap_or_else(|| p.id.scope.clone());
        by_scope.entry(scope).or_default().push(p);
    }
    if let Some(l) = &lane_id {
        by_scope.entry(l.scope.clone()).or_default();
    }
    // a Version bit.cloud can't store (legacy's validateVersionInstance - e.g. a custom env recorded without a
    // version) is refused here, before any scope is created or anything goes: bit.cloud finds it only when it persists
    // the export it queued, and the scope's export queue stays held by it (every later export of the scope queues
    // behind it)
    if opts.resume.is_none() {
        let check = check_versions(&repo, &plans, opts, lane.as_ref())?;
        if !check.invalid.is_empty() {
            bail!("{}", check.message("nothing was exported"));
        }
    }
    // bit.cloud scopes that don't exist yet: created (when the user may, and says so) or a message - before anything
    // is sent, so a refused scope leaves the whole export unsent
    if !dry_run && opts.resume.is_none() {
        let hub: Vec<String> = by_scope.keys().filter(|s| matches!(resolve_target(ws, s), Ok(Target::Hub))).cloned().collect();
        let exported: BTreeSet<&ComponentId> = plans.iter().map(|p| &p.id).collect();
        let packages = crate::package_naming::package_hints(&ws.root, &bitmap.entries, |id| exported.contains(id));
        report.created_scopes = crate::scope_create::ensure(remote, &hub, &crate::scope_create::Policy::new(opts.create_scopes, opts.ask_create_scope), &packages)?;
    }
    let exporting: BTreeSet<&ComponentId> = plans.iter().map(|p| &p.id).collect();
    report.custom_packages = crate::package_naming::custom_packages(&ws.root, &bitmap.entries).into_iter().filter(|(id, _)| exporting.contains(id)).collect();
    let date = crate::lane::now_ms();
    let mut sent_components: HashMap<ComponentId, Value> = HashMap::new();
    // (every push to bit.cloud answered: Some(true); one answer lost: Some(false) - its Ripple CI jobs are unknown)
    let mut hub_answers: Option<bool> = None;
    for (scope, comps) in &by_scope {
        let collect_started = std::time::Instant::now();
        crate::progress::phase(format!("collecting {} component{} for {scope}", comps.len(), if comps.len() == 1 { "" } else { "s" }), 0);
        let target = match resolve_target(ws, scope)? {
            // --origin-directly (and --resume, which legacy also runs against the scopes): the scope's own server
            Target::Hub if opts.origin_directly || opts.resume.is_some() => Target::Direct(remote.scope_url(scope)?),
            t => t,
        };
        let remote_url = match &target {
            Target::File(p) => format!("file://{}", p.display()),
            Target::Direct(u) => u.clone(),
            Target::Hub => remote.scope_url(scope).unwrap_or_else(|_| format!("https://{scope}")),
        };
        let mut objects: Vec<Outgoing> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        // existing Versions resent (`resend`): a scope directory replaces its copy when only `hidden` and the
        // modification log differ
        let mut resent: BTreeSet<String> = BTreeSet::new();
        // (component scope, object) a version sent references but the local scope doesn't have
        let mut missing: Vec<(String, String)> = Vec::new();
        // the home-scope heads sent along for a lane scope's closure (not versions being exported)
        let mut home_heads: BTreeSet<String> = BTreeSet::new();
        // versions the remote already has (a lane shares history with main / earlier exports) aren't resent
        let remote_has: BTreeSet<String> = match (&lane, &target) {
            // --all-versions: everything is sent, whatever the remote says it has
            // (a lane's versions the remote built since are still taken from it first: what goes is never older)
            _ if opts.all_versions => {
                adopt_remote_builds(remote, &target, scope, &repo, comps, dry_run)?;
                BTreeSet::new()
            }
            (Some(_), Target::File(dir)) => {
                let r = Repository::open(dir).ok();
                comps.iter().flat_map(|p| p.versions.iter()).filter(|v| r.as_ref().is_some_and(|r| r.has(v))).cloned().collect()
            }
            (Some(_), _) => {
                let hashes: Vec<String> = comps.iter().flat_map(|p| p.versions.iter().cloned()).collect();
                // the scope itself, never the importer: what it says it has isn't sent
                remote.fetch_direct(scope, &hashes, json!({ "type": "object", "withoutDependencies": true })).map(|f| f.into_iter().map(|o| o.hash).collect()).unwrap_or_default()
            }
            // on main: only the versions missing locally are asked about (a merged lane's snaps the lane's export
            // already put there, a squashed head's old parents) - those the remote has aren't needed from here
            _ => {
                let absent: Vec<String> = comps.iter().flat_map(|p| p.versions.iter()).filter(|v| !repo.has(v)).cloned().collect();
                let mut has: BTreeSet<String> = match (&target, absent.is_empty()) {
                    (_, true) => BTreeSet::new(),
                    (Target::File(dir), _) => {
                        let r = Repository::open(dir).ok();
                        absent.into_iter().filter(|v| r.as_ref().is_some_and(|r| r.has(v))).collect()
                    }
                    _ => remote.fetch_direct(scope, &absent, json!({ "type": "object", "withoutDependencies": true })).map(|f| f.into_iter().map(|o| o.hash).collect()).unwrap_or_default(),
                };
                has.extend(adopt_remote_builds(remote, &target, scope, &repo, comps, dry_run)?);
                has
            }
        };
        for p in comps {
            // the Component: local state dropped, the remote recorded (hash unchanged)
            let mut cv = p.model.value.clone();
            if let Some(o) = cv.as_object_mut() {
                o.shift_remove("state");
                o.shift_remove("local");
            }
            let remotes = cv.as_object_mut().unwrap().entry("remotes").or_insert_with(|| json!([]));
            if let Some(list) = remotes.as_array_mut() {
                if !list.iter().any(|r| r["url"] == remote_url.as_str()) {
                    list.push(json!({ "url": remote_url, "name": scope, "date": date }));
                }
            }
            let cv = crate::snap::component_order(cv);
            let comp_obj = RawObject::json(ObjectType::Component, p.model.hash.clone(), &cv)?;
            push(&mut objects, &mut seen, comp_obj.hash.clone(), ObjectType::Component, comp_obj.compress()?);
            sent_components.insert(p.id.clone(), cv);
            // a lane in another scope than the component's: the component's home-scope head goes along (what legacy's
            // receiving scope fetches from the home scope itself, without artifacts), so the lane scope can resolve
            // main's side of the lane's history without main's whole history - not when the lane scope has it
            if let (Some(l), Some(mh)) = (&lane, p.model.head()) {
                if p.id.scope != l.id.scope && !p.versions.contains(&mh) && !remote_has.contains(&mh) {
                    if let Some(raw) = repo.read_compressed(&mh)? {
                        push(&mut objects, &mut seen, mh.clone(), ObjectType::Version, raw);
                        home_heads.insert(mh.clone());
                        if let Some(version) = repo.load(&mh)?.and_then(|o| o.json_value().ok()) {
                            for r in version_refs(&version) {
                                if let Some(raw) = repo.read_compressed(&r)? {
                                    let kind = RawObject::decompress(&raw).map(|o| o.kind).unwrap_or(ObjectType::Source);
                                    push(&mut objects, &mut seen, r, kind, raw);
                                }
                            }
                        }
                    }
                }
            }
            for (_, v) in opts.resend.iter().filter(|(id, _)| *id == p.id) {
                if let Some(raw) = repo.read_compressed(v)? {
                    push(&mut objects, &mut seen, v.clone(), ObjectType::Version, raw);
                    resent.insert(v.clone());
                }
            }
            for v in p.versions.iter().filter(|v| !remote_has.contains(*v)) {
                let raw = repo.read_compressed(v)?.ok_or_else(|| anyhow!("{}: version {v} is missing locally", p.id))?;
                push(&mut objects, &mut seen, v.clone(), ObjectType::Version, raw);
                let version = repo.load_required(v)?.json_value()?;
                for r in version_refs(&version) {
                    if let Some(raw) = repo.read_compressed(&r)? {
                        let kind = RawObject::decompress(&raw).map(|o| o.kind).unwrap_or(ObjectType::Source);
                        push(&mut objects, &mut seen, r, kind, raw);
                    } else {
                        missing.push((p.id.scope.clone(), r));
                    }
                }
                // artifacts go when local and are never fetched to be sent (legacy's loadManyRawIgnoreMissing: a
                // version built elsewhere - a main head a lane fast-forwarded to - keeps its artifacts on its scope)
                for r in artifact_refs(&version) {
                    if let Some(raw) = repo.read_compressed(&r)? {
                        let kind = RawObject::decompress(&raw).map(|o| o.kind).unwrap_or(ObjectType::Source);
                        push(&mut objects, &mut seen, r, kind, raw);
                    }
                }
            }
        }
        // nothing reaches the remote unverified: the versions sent against their scopes' copies, what they reference
        // complete (from their scopes when not local), and every object as it claims to be
        match &target {
            Target::File(dir) => {
                throw_for_missing_in_scope_dir(dir, &repo, scope, comps, &seen)?;
                let required: BTreeSet<String> = comps.iter().flat_map(|p| p.versions.iter()).filter(|v| !remote_has.contains(*v)).filter_map(|v| repo.load(v).ok().flatten()).filter_map(|o| o.json_value().ok()).flat_map(|v| required_refs(&v)).collect();
                // what a version references but isn't local (it came in by itself, as history does): the target
                // already having it is enough, else it comes from the component's own scope and goes along (as
                // verify_against_scopes does for a scope server)
                let target_repo = Repository::open(dir).ok();
                let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for (s, r) in missing.iter().filter(|(_, r)| required.contains(r) && !target_repo.as_ref().is_some_and(|t| t.has(r))) {
                    by_scope.entry(s.clone()).or_default().push(r.clone());
                }
                for (s, hashes) in &by_scope {
                    let Ok(got) = remote.fetch_direct(s, hashes, json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true })) else { continue };
                    crate::remote::check_integrity(&got).context("an object the versions to export reference: nothing was exported")?;
                    for f in got {
                        repo.write_compressed(&f.hash, &f.compressed)?;
                        push(&mut objects, &mut seen, f.hash, f.object.kind, f.compressed);
                    }
                }
                if let Some(r) = by_scope.values().flatten().find(|r| !seen.contains(*r)) {
                    bail!("object {r} a version being exported references is neither local nor on its component's scope: nothing was exported");
                }
            }
            _ => verify_against_scopes(remote, &repo, scope, comps, &remote_has, missing, &mut objects, &mut seen)?,
        }
        // a lane: its LaneHistory and the Lane itself, after the components
        if let Some(l) = &lane {
            let lh = sha1_hex(format!("{}:LaneHistory", l.hash).as_bytes());
            let lh_obj = match repo.read_compressed(&lh)? {
                Some(raw) => raw,
                None => RawObject::json(ObjectType::LaneHistory, lh.clone(), &json!({ "name": l.id.name, "scope": l.id.scope, "laneHash": l.hash, "history": {} }))?.compress()?,
            };
            push(&mut objects, &mut seen, lh, ObjectType::LaneHistory, lh_obj);
            let raw = repo.read_compressed(&l.hash)?.ok_or_else(|| anyhow!("lane object {} is missing", l.hash))?;
            push(&mut objects, &mut seen, l.hash.clone(), ObjectType::Lane, raw);
        }
        if !opts.all_versions {
            drop_what_target_has(remote, &target, scope, &mut objects, &home_heads);
        }
        check_outgoing(&objects)?;
        report.objects += objects.len();
        let size: usize = objects.iter().map(|o| o.compressed.len()).sum();
        report.bytes += size;
        if !dry_run {
            crate::progress::step(format!("collected {} component{} · {} objects ({:.1} MB) for {scope}", comps.len(), if comps.len() == 1 { "" } else { "s" }, objects.len(), size as f64 / 1e6), Some(collect_started.elapsed()));
            match &target {
                Target::File(_) if opts.resume.is_some() => bail!("--resume is for an export to a scope server, not a scope directory"),
                Target::Direct(url) if opts.resume.is_some() => crate::remote::resume_direct(remote, url, opts.resume.as_deref().expect("resume"))?,
                Target::File(dir) => {
                    persist_to_scope(dir, &repo, comps, &objects, lane.as_ref(), false)?;
                    replace_resent(dir, &objects, &resent)?;
                }
                Target::Direct(url) => crate::remote::push_direct(remote, url, &objects.iter().map(|o| (o.hash.clone(), o.compressed.clone())).collect::<Vec<_>>())?,
                Target::Hub => {
                    let entries: Vec<(String, Vec<u8>)> = objects.iter().map(|o| (format!("{scope}/{}", o.hash), o.compressed.clone())).collect();
                    IN_FLIGHT.store(true, std::sync::atomic::Ordering::SeqCst);
                    let push_options = crate::remote::push_options_header_from(opts.origin.unwrap_or("export"), opts.git.as_ref());
                    let push_started = crate::lane::now_ms().parse::<u64>().unwrap_or_default();
                    let pushed = remote.push_hub_with(&entries, push_options.clone());
                    IN_FLIGHT.store(false, std::sync::atomic::Ordering::SeqCst);
                    // queued behind another export of the scope: waited for (`busy_wait`, CI) - sent again until
                    // bit.cloud takes it, or completes the queued one (its heads), or the wait is over
                    let pushed = match (pushed, opts.busy_wait) {
                        (Err(e), Some(budget)) if e.downcast_ref::<crate::remote::ExportQueued>().is_some() => {
                            let send = || {
                                IN_FLIGHT.store(true, std::sync::atomic::Ordering::SeqCst);
                                let r = remote.push_hub_with(&entries, push_options.clone());
                                IN_FLIGHT.store(false, std::sync::atomic::Ordering::SeqCst);
                                r
                            };
                            wait_out_queue(remote, scope, lane_id.as_ref(), comps, e, budget, &send).inspect(|d| {
                                if d.is_null() {
                                    hub_answers = Some(false);
                                }
                            })
                        }
                        (r, _) => r,
                    };
                    let data = match pushed {
                        Ok(d) => {
                            hub_answers.get_or_insert(true);
                            d
                        }
                        // the objects sent, the answer lost: bit.cloud may store them yet - wait for its heads
                        // (no time limit) and record the export then, instead of failing a stored export
                        Err(e) if e.downcast_ref::<crate::remote::AnswerLost>().is_some() => {
                            hub_answers = Some(false);
                            wait_for_remote_heads(remote, scope, lane_id.as_ref(), comps, &format!("{e:#}"), &|| {
                                IN_FLIGHT.store(true, std::sync::atomic::Ordering::SeqCst);
                                let r = remote.push_hub_with(&entries, push_options.clone()).map(|_| ());
                                IN_FLIGHT.store(false, std::sync::atomic::Ordering::SeqCst);
                                r
                            })?;
                            Value::Null
                        }
                        // queued behind an export this workspace sent that bit.cloud failed to store: that export
                        // won't complete - said, instead of "bit.cloud will complete yours after it"
                        Err(e) if e.downcast_ref::<crate::remote::ExportQueued>().is_some() => {
                            let mut q = e.downcast::<crate::remote::ExportQueued>().expect("queued");
                            q.own_failed = own_failed_export(&repo, scope, &q.current);
                            return Err(anyhow::Error::new(q));
                        }
                        Err(e) => {
                            record_failed_export(&repo, scope, push_started, &format!("{e:#}"));
                            return Err(e);
                        }
                    };
                    // the Ripple CI jobs bit.cloud started (legacy reads `metadata.jobs`)
                    let jobs = data["metadata"]["jobs"].as_array().or(data["rippleJobs"].as_array());
                    report.ripple_jobs.extend(jobs.into_iter().flatten().filter_map(|j| j.as_str()).filter(|j| !j.is_empty()).map(String::from));
                }
            }
        }
        report.by_scope.insert(
            scope.clone(),
            comps.iter().map(|p| ExportedComponent { id: p.id.clone(), head: p.head.clone(), versions: p.versions.len(), version_names: p.versions.iter().map(|v| p.model.display_version(v)).collect(), new_component: p.new_component }).collect(),
        );
    }
    report.ripple_answered = hub_answers == Some(true);
    if dry_run {
        return Ok(report);
    }

    // 3. the remote has it: record locally, in one transaction
    let mut txn = Transaction::new();
    // remote refs: on main per component scope; a lane's ref file gets every lane component and update-dependent
    let mut ref_files: BTreeMap<(String, String), Vec<Value>> = BTreeMap::new();
    for p in &plans {
        let cv = &sent_components[&p.id];
        txn.replace_object(RawObject::json(ObjectType::Component, p.model.hash.clone(), cv)?);
        let vh = updated_version_history(&repo, &p.id, &p.versions)?;
        txn.replace_object(vh);
        if lane.is_none() {
            ref_files.entry((p.id.scope.clone(), "main".into())).or_default().push(json!({ "id": { "scope": p.id.scope, "name": p.id.name }, "head": p.head }));
        }
    }
    if let Some(l) = &lane {
        let mut all: Vec<(&ComponentId, &String)> = l.components.iter().chain(l.update_dependents.iter()).collect();
        all.sort();
        ref_files.insert((l.id.scope.clone(), l.id.name.clone()), all.into_iter().map(|(id, head)| json!({ "id": { "scope": id.scope, "name": id.name }, "head": head })).collect());
    }
    for ((scope, lane_name), entries) in &ref_files {
        let path = repo.path.join("refs").join("remotes").join(scope).join(lane_name);
        let mut existing: Vec<Value> = read_json_opt(&path)?.and_then(|v| v.as_array().cloned()).unwrap_or_default();
        for e in entries {
            match existing.iter_mut().find(|x| x["id"] == e["id"]) {
                Some(x) => x["head"] = e["head"].clone(),
                None => existing.push(e.clone()),
            }
        }
        txn.file(path, crate::json::stringify_indent(&Value::Array(existing), 2)?);
    }
    // .bitmap / bit.lock: new components now belong to their scope
    let exported: BTreeSet<ComponentId> = plans.iter().map(|p| p.id.clone()).collect();
    for e in bitmap.entries.iter_mut().filter(|e| exported.contains(&e.id())) {
        if e.scope().is_empty() {
            let scope = e.default_scope().to_string();
            if let Some(o) = e.value.as_object_mut() {
                o.insert("scope".into(), json!(scope));
                o.shift_remove("defaultScope");
            }
        }
    }
    // the lane is exported now: .bitmap `exported: true`, out of scope.json's new lanes
    if let Some(l) = &lane {
        if let Some(bl) = bitmap.lane.as_mut() {
            bl["exported"] = json!(true);
        }
        let sj_path = repo.path.join("scope.json");
        if let Some(mut sj) = read_json_opt(&sj_path)? {
            if let Some(new) = sj["lanes"]["new"].as_array_mut() {
                new.retain(|n| n.as_str() != Some(l.id.name.as_str()));
            }
            txn.file(sj_path, crate::json::stringify_indent(&sj, 4)?);
        }
    }
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    // staged-config: exported entries leave
    let staged_cfg = match &lane_id {
        Some(l) => repo.path.join("staged-config").join(&l.scope).join(format!("{}.json", l.name)),
        None => repo.path.join("staged-config").join("main.json"),
    };
    if let Some(Value::Array(items)) = read_json_opt(&staged_cfg)? {
        let left: Vec<Value> = items.into_iter().filter(|v| !exported.iter().any(|id| v["id"]["scope"] == id.scope.as_str() && v["id"]["name"] == id.name.as_str())).collect();
        txn.file(staged_cfg, crate::json::stringify_indent(&Value::Array(left), 2)?);
    }
    txn.commit(&repo)?;
    crate::progress::step("recorded the export locally", None);
    // like legacy: the Ripple jobs of the last export, for tools that follow them
    if !report.ripple_jobs.is_empty() {
        let last = json!({
            "timestamp": iso_now(),
            "rippleJobs": report.ripple_jobs,
            "lane": lane_id.as_ref().map(|l| json!({ "scope": l.scope, "name": l.name })),
            "exportedComponents": plans.iter().map(|p| p.id.to_string()).collect::<Vec<_>>(),
        });
        let _ = fs::write(repo.path.join("last-export.json"), crate::json::stringify_indent(&last, 2)?);
    }
    // the export is final: no more merge-abort (last-merged is a directory) nor staged snaps
    let _ = fs::remove_file(repo.path.join("staged-snaps"));
    crate::cascade::clear(&repo);
    let _ = fs::remove_dir_all(repo.path.join("last-merged"));
    Ok(report)
}

fn push(objects: &mut Vec<Outgoing>, seen: &mut BTreeSet<String>, hash: String, kind: ObjectType, compressed: Vec<u8>) {
    if seen.insert(hash.clone()) {
        objects.push(Outgoing { hash, kind, compressed });
    }
}

/// What a Version can't be used without: its files' contents, flattened edges and dependency graph (artifacts are
/// sent when local, like legacy's ignoreMissingArtifacts)
fn required_refs(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["files"].as_array().into_iter().flatten().filter_map(|f| f["file"].as_str().map(String::from)).collect();
    out.extend(["flattenedEdgesRef", "dependenciesGraphRef"].iter().filter_map(|k| v[*k].as_str().map(String::from)));
    out
}

/// The parts of a Version that never change once it's snapped (bit.cloud adds build data under the same id, a
/// squash into main rewrites its parents there, and a release can update its log - `modified` records it)
const STABLE_VERSION_FIELDS: &[&str] = &["files", "mainFile", "dependencies", "devDependencies", "peerDependencies", "flattenedEdgesRef"];

/// Before anything is sent: the versions their component's scope already has (main versions going to a lane's
/// scope) - the local copies may have come through the importer - have to match the scope's copies where a Version
/// never changes; what the versions sent reference but isn't local comes from the target scope (a lane's earlier
/// snaps are there) or the component's, directly. Anything that can't be verified or found stops the export.
#[allow(clippy::too_many_arguments)]
fn verify_against_scopes(
    remote: &crate::remote::Remote,
    repo: &Repository,
    target: &str,
    comps: &[&Plan],
    remote_has: &BTreeSet<String>,
    missing: Vec<(String, String)>,
    objects: &mut Vec<Outgoing>,
    seen: &mut BTreeSet<String>,
) -> Result<()> {
    // BITX_EXPORT_CHECK_ALL: every version, also the ones the target has (a dry run's deeper check)
    let all = std::env::var_os("BITX_EXPORT_CHECK_ALL").is_some();
    let mut by_home: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in comps {
        let e = by_home.entry(p.id.scope.clone()).or_default();
        e.extend(p.versions.iter().filter(|v| all || !remote_has.contains(*v)).cloned());
        if all {
            // and every tag, which the scope has
            e.extend(p.model.value["versions"].as_object().into_iter().flatten().filter_map(|(_, h)| h.as_str().map(String::from)));
        }
    }
    let mut required: BTreeSet<String> = BTreeSet::new();
    // every scope's batches at once (a bounded pool): a lane touching dozens of scopes doesn't wait on them in turn
    let jobs: Vec<(&String, &[String])> = by_home.iter().flat_map(|(home, versions)| versions.chunks(100).map(move |c| (home, c))).collect();
    let n_versions: usize = by_home.values().map(|v| v.len()).sum();
    crate::progress::phase(format!("checking {n_versions} versions against {} scope{}", by_home.len(), if by_home.len() == 1 { "" } else { "s" }), jobs.len());
    let answers = in_parallel(&jobs, |(home, chunk)| {
        let r = remote
            .fetch_direct(home, chunk, json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": false }))
            .with_context(|| format!("checking the versions to export against {home}: nothing was exported"));
        crate::progress::tick();
        r
    })?;
    for ((home, _), theirs) in jobs.iter().zip(answers) {
        for t in theirs.iter().filter(|t| t.object.kind == ObjectType::Version) {
            let Some(ours) = repo.load(&t.hash)? else { continue };
            let (ours, theirs) = (ours.json_value()?, t.object.json_value()?);
            if all {
                crate::progress::log(&format!("export check: version {} of {home} compared", t.hash));
            }
            if let Some(k) = STABLE_VERSION_FIELDS.iter().find(|k| ours[**k] != theirs[**k]) {
                bail!("version {} of a {home} component: its {k} differs from {home}'s copy (the local one is damaged): nothing was exported", t.hash);
            }
        }
    }
    for v in comps.iter().flat_map(|p| p.versions.iter()).filter(|v| !remote_has.contains(*v)) {
        required.extend(repo.load_required(v)?.json_value().map(|v| required_refs(&v)).unwrap_or_default());
    }
    // the target scope first, then each component's own scope for what's still missing. What the target sends it
    // has: kept locally, not sent back to it (legacy sends a remote only what it lacks); what another scope sends
    // goes along.
    let fetch_into = |scopes: &[(&str, Vec<String>)], to_target: bool, objects: &mut Vec<Outgoing>, seen: &mut BTreeSet<String>, found: &mut BTreeSet<String>| -> Result<()> {
        let jobs: Vec<(&str, &[String])> = scopes.iter().flat_map(|(scope, hashes)| hashes.chunks(200).map(move |c| (*scope, c))).collect();
        if jobs.is_empty() {
            return Ok(());
        }
        crate::progress::phase(format!("fetching {} objects the versions reference", scopes.iter().map(|(_, h)| h.len()).sum::<usize>()), jobs.len());
        let answers = in_parallel(&jobs, |(scope, chunk)| {
            let got = remote
                .fetch_direct(scope, chunk, json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true }))
                .with_context(|| format!("fetching objects the versions to export reference from {scope}: nothing was exported"))?;
            crate::remote::check_integrity(&got).context("an object the versions to export reference: nothing was exported")?;
            crate::progress::tick();
            Ok(got)
        })?;
        for f in answers.into_iter().flatten() {
            repo.write_compressed(&f.hash, &f.compressed)?;
            found.insert(f.hash.clone());
            if to_target {
                seen.insert(f.hash);
            } else {
                push(objects, seen, f.hash, f.object.kind, f.compressed);
            }
        }
        Ok(())
    };
    let mut found: BTreeSet<String> = BTreeSet::new();
    if !missing.is_empty() {
        let all_missing: Vec<String> = missing.iter().map(|(_, r)| r.clone()).collect::<BTreeSet<_>>().into_iter().collect();
        fetch_into(&[(target, all_missing)], true, objects, seen, &mut found)?;
        let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (scope, r) in missing.into_iter().filter(|(s, r)| s != target && !found.contains(r)) {
            by_scope.entry(scope).or_default().push(r);
        }
        let by_scope: Vec<(&str, Vec<String>)> = by_scope.iter().map(|(s, h)| (s.as_str(), h.clone())).collect();
        fetch_into(&by_scope, false, objects, seen, &mut found)?;
    }
    if let Some(r) = required.iter().find(|r| !seen.contains(*r)) {
        bail!("object {r} a version being exported references is neither local nor on its component's scope: nothing was exported");
    }
    Ok(())
}

/// `f` over `jobs` on a bounded pool (remote requests: at most 16 at once), the answers in `jobs`' order; the first
/// error fails the whole.
fn in_parallel<J: Sync, T: Send>(jobs: &[J], f: impl Fn(&J) -> Result<T> + Sync) -> Result<Vec<T>> {
    use rayon::prelude::*;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(16).build()?;
    pool.install(|| jobs.par_iter().map(&f).collect())
}

/// Where an export to bit.cloud that failed is remembered, by scope (`{started, ended, error}`, epoch ms): a later
/// export queued behind an export of the scope that began then is queued behind this workspace's own failed one.
const FAILED_EXPORTS: &str = "failed-exports.json";

fn record_failed_export(repo: &Repository, scope: &str, started_ms: u64, error: &str) {
    let path = repo.path.join(FAILED_EXPORTS);
    let mut all = read_json_opt(&path).ok().flatten().filter(Value::is_object).unwrap_or_else(|| json!({}));
    let ended = crate::lane::now_ms().parse::<u64>().unwrap_or_default();
    all[scope] = json!({ "started": started_ms, "ended": ended, "error": error });
    if let Ok(b) = serde_json::to_vec_pretty(&all) {
        let _ = fs::write(&path, b);
    }
}

/// The export holding `scope` (`current`: `<epoch ms it began>-<random>`), when it's one this workspace sent and saw
/// fail ([`record_failed_export`]): it began while that export was being sent (a few seconds' leeway for the clocks).
/// Its failure, as bitx reported it.
fn own_failed_export(repo: &Repository, scope: &str, current: &str) -> Option<String> {
    let began: u64 = current.split('-').next()?.parse().ok()?;
    let all = read_json_opt(&repo.path.join(FAILED_EXPORTS)).ok().flatten()?;
    let f = &all[scope];
    const LEEWAY: u64 = 30_000;
    let (started, ended) = (f["started"].as_u64()?, f["ended"].as_u64()?);
    (began + LEEWAY >= started && began <= ended + LEEWAY).then(|| f["error"].as_str().unwrap_or_default().to_string())
}

/// Every Version the export sends that's in the local scope - each plan's versions, the ones re-sent, and on a lane
/// in another scope a component's home-scope head that goes along - validated as bit.cloud validates a Version it
/// stores (legacy's validateVersionInstance, which bit.cloud runs only when it persists an export it already queued:
/// a failure there holds the scope's export queue). Reads the local scope only.
fn check_versions(repo: &Repository, plans: &[Plan], opts: &ExportOptions, lane: Option<&Lane>) -> Result<VersionCheck> {
    let mut check = VersionCheck::default();
    let mut seen: HashSet<String> = HashSet::new();
    let (started, mut validating) = (std::time::Instant::now(), std::time::Duration::ZERO);
    for p in plans {
        let mut hashes: Vec<String> = opts.resend.iter().filter(|(id, _)| *id == p.id).map(|(_, v)| v.clone()).collect();
        if let (Some(l), Some(mh)) = (lane, p.model.head()) {
            if p.id.scope != l.id.scope && !p.versions.contains(&mh) {
                hashes.push(mh);
            }
        }
        hashes.extend(p.versions.iter().cloned());
        let id = p.id.to_string();
        for h in hashes {
            if !seen.insert(h.clone()) {
                continue;
            }
            // (one missing locally isn't sent from here: the export reports it)
            let Some(obj) = repo.load(&h)?.filter(|o| o.kind == ObjectType::Version) else { continue };
            let v = obj.json_value()?;
            check.checked += 1;
            let version = p.model.display_version(&h);
            let t = std::time::Instant::now();
            let result = crate::version_validator::validate_version(&v, &h, Some(crate::version_validator::Of { id: &id, version: &version }));
            validating += t.elapsed();
            if let Err(errors) = result {
                let fix = format!("Undo the snap ({BIT} reset {id}). {}", crate::snap::fix_hint(&p.id, &v, "then snap and export again"));
                check.invalid.push(InvalidVersion { id: p.id.clone(), version, errors, fix });
            }
        }
    }
    crate::progress::log(&format!("export: {} versions checked in {:?} ({validating:?} validating), {} invalid", check.checked, started.elapsed(), check.invalid.len()));
    Ok(check)
}

/// Every object about to be sent is what it claims: it decompresses, is of its kind, and (where an id comes from
/// the content) matches its id
fn check_outgoing(objects: &[Outgoing]) -> Result<()> {
    for o in objects {
        let raw = RawObject::decompress(&o.compressed).with_context(|| format!("object {} doesn't decompress: nothing was exported", o.hash))?;
        if raw.kind != o.kind {
            bail!("object {} is a {} where a {} was expected: nothing was exported", o.hash, raw.kind.as_str(), o.kind.as_str());
        }
        let expected = match raw.kind {
            ObjectType::Source => Some(sha1_hex(&raw.body)),
            k => match serde_json::from_slice::<Value>(&raw.body) {
                Ok(v) => crate::verify::content_hash(k, &v),
                Err(e) => bail!("object {} ({}) isn't valid JSON ({e}): nothing was exported", o.hash, k.as_str()),
            },
        };
        if let Some(e) = expected.filter(|e| *e != o.hash) {
            bail!("object {} doesn't match its content ({e}): nothing was exported", o.hash);
        }
    }
    Ok(())
}

/// A Version's non-parent, non-artifact refs (legacy's `version.refsWithOptions(false, false)`): its files,
/// flattened edges, dependency graph and flattened dependencies.
fn version_refs(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["files"].as_array().into_iter().flatten().filter_map(|f| f["file"].as_str().map(String::from)).collect();
    out.extend(["flattenedEdgesRef", "dependenciesGraphRef", "flattenedDependenciesRef"].iter().filter_map(|k| v[*k].as_str().map(String::from)));
    out
}

/// The files of a Version's artifacts (legacy's `getRefsFromExtensions`): every extension's `data.artifacts`.
fn artifact_refs(v: &Value) -> Vec<String> {
    v["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|e| e["data"]["artifacts"].as_array().into_iter().flatten())
        .flat_map(|a| a["files"].as_array().into_iter().flatten())
        .filter_map(|f| f["file"].as_str().map(String::from))
        .collect()
}

/// What the target scope already holds isn't sent again: a file unchanged since an earlier export (an auto-snapped
/// dependent's files, a merge snap's that an earlier lane snap brought), a dependency graph that didn't change, a
/// home-scope head the lane scope has. Only immutable objects are left out - Source objects, whose id is their
/// content's hash, and the home-scope heads (`optional`); Components, the Versions exported, Lanes and their
/// histories always go. The scope is asked once (a scope directory directly, a server through `hasObjects`); when
/// it can't answer, everything goes, as legacy sends it.
fn drop_what_target_has(remote: &crate::remote::Remote, target: &Target, scope: &str, objects: &mut Vec<Outgoing>, optional: &BTreeSet<String>) {
    let candidates: Vec<String> = objects.iter().filter(|o| o.kind == ObjectType::Source || optional.contains(&o.hash)).map(|o| o.hash.clone()).collect();
    if candidates.is_empty() {
        return;
    }
    let has = match target {
        Target::File(dir) => Repository::open(dir).map(|r| candidates.iter().filter(|h| r.has(h)).cloned().collect()),
        _ => remote.has_objects(scope, &candidates),
    };
    match has {
        Ok(has) if !has.is_empty() => {
            let before = objects.len();
            objects.retain(|o| !has.contains(&o.hash));
            crate::progress::log(&format!("export: {} objects {scope} already has aren't sent again", before - objects.len()));
        }
        Ok(_) => {}
        Err(e) => crate::progress::log(&format!("export: {scope} couldn't say which objects it has ({e:#}); everything is sent")),
    }
}

/// scope.json `remotes` (name → url): `file://` → a scope dir, http(s) → a scope server; else the hub.
/// A component with local versions the remote doesn't have.
pub(crate) struct Staged {
    pub id: ComponentId,
    pub model: ModelComponent,
    /// the local head (the lane's head on a lane)
    pub head: String,
    /// local versions, oldest first
    pub versions: Vec<String>,
    /// where the remote has it (the lane's remote head, what a new lane forked from, or main's head)
    pub target: Option<String>,
    /// the lane's head on the remote lane (on a lane)
    pub lane_remote: Option<String>,
    /// the remote has versions this workspace doesn't
    pub diverged: bool,
}

/// Components whose local history is ahead of their remote head. On a lane: the lane's components and
/// update-dependents, against the lane's remote (or what it forked from), keeping only snaps made on the
/// lane (filterLeanLaneRefs).
/// --all-versions: every workspace component (on a lane: the lane's) at its local head, with every version of
/// its history the local scope has, oldest first.
/// The snaps in the history of `head` (without `head`) that were made on a lane, older first, and the parents the
/// walk couldn't load locally (probably lane snaps too). The walk stops at main's snaps: a Version without an origin
/// lane, or a known main version (a tag, main's head) - legacy getLaneOriginAncestors.
fn lane_origin_ancestors(repo: &Repository, model: &ModelComponent, head: &str) -> (Vec<String>, Vec<String>) {
    let (mut ancestors, mut missing) = (Vec::new(), Vec::new());
    let Some(head_version) = crate::models::Version::load(repo, head).ok().flatten() else { return (ancestors, missing) };
    let main_head = model.head();
    let mut seen: HashSet<String> = HashSet::from([head.to_string()]);
    let mut queue: VecDeque<String> = head_version.parents().into();
    while let Some(h) = queue.pop_front() {
        if !seen.insert(h.clone()) || model.tag_of(&h).is_some() || main_head.as_deref() == Some(h.as_str()) {
            continue;
        }
        match crate::models::Version::load(repo, &h).ok().flatten() {
            None => missing.push(h),
            Some(v) if v.value["origin"]["lane"].is_object() => {
                queue.extend(v.parents());
                ancestors.push(h);
            }
            Some(_) => {}
        }
    }
    ancestors.reverse();
    (ancestors, missing)
}

fn all_versions_plans(repo: &Repository, bitmap: &crate::workspace::bitmap::BitMap, lane: Option<&Lane>, new_ids: &BTreeSet<ComponentId>) -> Result<Vec<Plan>> {
    let refs = RemoteRefs::new(repo);
    let ids: Vec<ComponentId> = match lane {
        Some(l) => l.components.keys().cloned().collect(),
        None => bitmap.entries.iter().filter(|e| e.is_available_on_current_lane() && !e.local_only() && !e.version().is_empty()).map(|e| e.id()).collect(),
    };
    let mut out = Vec::new();
    for id in ids {
        let Some(model) = ModelComponent::load(repo, &id)? else { continue };
        let heads = Heads::populate(&model, lane, &refs)?;
        let Some(head) = heads.local().map(String::from).or_else(|| model.head()) else { continue };
        let graph = VersionGraph::load(repo, &id)?;
        let mut versions: Vec<String> = graph.ancestors(&head)?.into_iter().filter(|v| repo.has(v)).collect();
        versions.reverse();
        let new_component = new_ids.contains(&id);
        out.push(Plan { id, model, head, versions, new_component });
    }
    Ok(out)
}

pub(crate) fn staged(repo: &Repository, bitmap: &crate::workspace::bitmap::BitMap, lane: Option<&Lane>) -> Result<Vec<Staged>> {
    staged_with(repo, bitmap, lane, false)
}

/// `scope_only`: on main, also components with local versions the local scope has but .bitmap no longer lists (legacy
/// exports those too, with a warning).
pub(crate) fn staged_with(repo: &Repository, bitmap: &crate::workspace::bitmap::BitMap, lane: Option<&Lane>, scope_only: bool) -> Result<Vec<Staged>> {
    let refs = RemoteRefs::new(repo);
    let mut candidates: Vec<ComponentId> = match lane {
        Some(l) => {
            let mut ids: Vec<ComponentId> = l.components.keys().chain(l.update_dependents.keys()).cloned().collect();
            ids.sort();
            ids.dedup();
            ids
        }
        None => bitmap
            .entries
            .iter()
            .filter(|e| e.is_available_on_current_lane() && !e.local_only() && !e.version().is_empty())
            .map(|e| e.id())
            .collect(),
    };
    if scope_only && lane.is_none() {
        let listed: BTreeSet<ComponentId> = bitmap.entries.iter().map(|e| e.id()).collect();
        let index = read_json_opt(&repo.path.join("index.json"))?.unwrap_or(Value::Null);
        for c in index["components"].as_array().into_iter().flatten() {
            let (Some(scope), Some(name)) = (c["id"]["scope"].as_str(), c["id"]["name"].as_str()) else { continue };
            let id = ComponentId::new(scope, name);
            if !listed.contains(&id) && !candidates.contains(&id) {
                candidates.push(id);
            }
        }
    }
    let mut out = Vec::new();
    for id in candidates {
        let Some(model) = ModelComponent::load(repo, &id)? else { continue };
        let heads = Heads::populate(&model, lane, &refs)?;
        let Some(local) = heads.local().map(String::from) else { continue };
        let graph = VersionGraph::load(repo, &id)?;
        let d = if lane.is_none() { crate::heads::diverge_unexported(repo, &graph, &model, Some(&local), heads.target())? } else { diverge(&graph, Some(&local), heads.target())? };
        let mut versions = d.source_only.clone();
        if lane.is_some() {
            versions.retain(|v| {
                *v == local
                    || repo.load(v).ok().flatten().and_then(|o| o.json_value().ok()).is_some_and(|ver| {
                        !ver["origin"]["lane"].is_null() || ver.get("squashed").is_some_and(|x| !x.is_null()) || ver.get("unrelated").is_some_and(|x| !x.is_null())
                    })
            });
        }
        // a detached head (tag --detach-head: a version off an older one, the head unchanged), not exported yet
        if lane.is_none() {
            if let Some(detached) = model.value["detachedHeads"]["current"].as_str().filter(|d| *d != local) {
                let tag = model.tag_of(detached).unwrap_or_else(|| detached.to_string());
                if model.value["state"]["versions"][&tag]["local"] == true {
                    let dd = crate::heads::diverge_unexported(repo, &graph, &model, Some(detached), heads.target())?;
                    for v in dd.source_only.iter().rev() {
                        if !versions.contains(v) {
                            versions.insert(0, v.clone());
                        }
                    }
                }
            }
        }
        if versions.is_empty() {
            continue;
        }
        versions.reverse(); // oldest first, like getLocalHashes
        out.push(Staged { id, model, head: local, versions, target: heads.target().map(String::from), lane_remote: heads.lane_head_remote.clone(),
            // on a lane, only the remote lane can be ahead: a lane forked from an older main version isn't behind main
            diverged: d.is_target_ahead() && (lane.is_none() || heads.lane_head_remote.is_some()) });
    }
    Ok(out)
}

pub fn resolve_target(ws: &Workspace, scope: &str) -> Result<Target> {
    resolve_target_in(&ws.scope_path, scope)
}

/// `resolve_target` for the scope at `scope_path` (a workspace's local scope, or a bare scope)
pub fn resolve_target_in(scope_path: &Path, scope: &str) -> Result<Target> {
    let sj = read_json_opt(&scope_path.join("scope.json"))?.unwrap_or(Value::Null);
    // the workspace's remote, else a global one (`bitx remote add <url> --global`)
    let global = crate::file_remote::global_remotes();
    if let Some(url) = sj["remotes"][scope].as_str().or_else(|| global[scope].as_str()) {
        if let Some(path) = url.strip_prefix("file://") {
            return Ok(Target::File(PathBuf::from(path)));
        }
        return Ok(Target::Direct(url.trim_end_matches('/').to_string()));
    }
    Ok(Target::Hub)
}

/// The component's VersionHistory with `versions` added (`{hash, parents}`; created when missing).
pub(crate) fn updated_version_history(repo: &Repository, id: &ComponentId, versions: &[String]) -> Result<RawObject> {
    let (hash, mut vh) = load_version_history(repo, id)?;
    for v in versions {
        // (one the local scope never fetched - the remote had it - isn't recorded here)
        let Some(obj) = repo.load(v)? else { continue };
        add_to_version_history(&mut vh, v, &obj.json_value()?)?;
    }
    RawObject::json(ObjectType::VersionHistory, hash, &vh)
}

/// The component's VersionHistory object (hash, value), a new empty one when missing.
pub(crate) fn load_version_history(repo: &Repository, id: &ComponentId) -> Result<(String, Value)> {
    let hash = sha1_hex(format!("{id}:VersionHistory").as_bytes());
    let vh = match repo.load(&hash)? {
        Some(o) => o.json_value()?,
        None => json!({ "name": id.name, "scope": id.scope, "versions": [], "graphCompleteRefs": [] }),
    };
    Ok((hash, vh))
}

/// A Version into a VersionHistory (legacy addFromVersionsObjects): `{hash, parents, unrelated?, squashed?}`,
/// an existing item's parents refreshed (a squash or merge rewrites them).
pub(crate) fn add_to_version_history(vh: &mut Value, hash: &str, version: &Value) -> Result<()> {
    let list = vh["versions"].as_array_mut().ok_or_else(|| anyhow!("malformed VersionHistory of {hash}"))?;
    let mut item = Map::new();
    item.insert("hash".into(), json!(hash));
    item.insert("parents".into(), version["parents"].clone());
    if let Some(h) = version["unrelated"].get("head").filter(|x| !x.is_null()) {
        item.insert("unrelated".into(), h.clone());
    }
    if let Some(p) = version["squashed"].get("previousParents").filter(|x| !x.is_null()) {
        item.insert("squashed".into(), p.clone());
    }
    match list.iter_mut().find(|x| x["hash"] == hash) {
        Some(x) => *x = Value::Object(item),
        None => list.push(Value::Object(item)),
    }
    Ok(())
}

/// The remote's side of an export into a scope directory (legacy saveObjects): plain objects stored as
/// received, Components merged (fast-forward only), VersionHistory updated, index.json extended.
/// Whether `from` descends from `target` (or is it), through the local scope's history, the objects being sent, then
/// the remote's own.
fn descends_from(local: &Repository, remote: &Repository, objects: &[Outgoing], id: &ComponentId, from: &str, target: &str) -> Result<bool> {
    let local_graph = VersionGraph::load(local, id)?;
    let remote_graph = VersionGraph::load(remote, id)?;
    // a version's links back: its parents, a squash's previous parents, an unrelated merge's other head
    let links_of = |v: &Value| -> Vec<String> {
        let mut out: Vec<String> = v["parents"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect();
        out.extend(v["squashed"]["previousParents"].as_array().into_iter().flatten().filter_map(|p| p["hash"].as_str().or(p.as_str()).map(String::from)));
        out.extend(v["unrelated"]["head"]["hash"].as_str().or(v["unrelated"]["head"].as_str()).map(String::from));
        out
    };
    let incoming: HashMap<&str, Vec<String>> = objects
        .iter()
        .filter(|o| o.kind == ObjectType::Version)
        .filter_map(|o| Some((o.hash.as_str(), links_of(&RawObject::decompress(&o.compressed).ok()?.json_value().ok()?))))
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![from.to_string()];
    while let Some(h) = stack.pop() {
        if h == target {
            return Ok(true);
        }
        if !seen.insert(h.clone()) {
            continue;
        }
        let mut ps = match local.load(&h)?.and_then(|o| o.json_value().ok()) {
            Some(v) => links_of(&v),
            None => incoming.get(h.as_str()).cloned().unwrap_or_default(),
        };
        if ps.is_empty() {
            ps = remote.load(&h)?.and_then(|o| o.json_value().ok()).map(|v| links_of(&v)).unwrap_or_default();
        }
        if ps.is_empty() {
            ps = local_graph.parents_of(&h)?;
            ps.extend(remote_graph.parents_of(&h)?);
        }
        stack.extend(ps);
    }
    Ok(false)
}

/// A scope directory takes one export at a time (legacy's scope server queues them - "server is busy by other
/// exports"): an exclusive lock on `<scope>/.bitx-export.lock` while an export checks and persists, so two exports
/// racing on one lane see each other's result instead of interleaving writes. The OS releases it with the process.
struct ScopeExportLock(#[allow(dead_code)] fs::File);

fn lock_scope_for_export(dir: &Path) -> Result<ScopeExportLock> {
    let path = dir.join(".bitx-export.lock");
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).with_context(|| format!("locking {} for the export", dir.display()))?;
    // (flock on Unix, LockFileEx on Windows; a wait logged with its holder)
    crate::diag::lock::flock(&f, &path, "the scope's export lock", None, || {}).with_context(|| format!("locking {} for the export", dir.display()))?;
    Ok(ScopeExportLock(f))
}

fn persist_to_scope(dir: &Path, local: &Repository, comps: &[&Plan], objects: &[Outgoing], lane: Option<&Lane>, sign: bool) -> Result<()> {
    let remote = Repository::open(dir).with_context(|| format!("{} is not a bit scope", dir.display()))?;
    let _lock = lock_scope_for_export(dir)?;
    // a shared scope (`bitx init --bare --shared <group>`): its group resolved before anything is written
    let gid = match remote.scope_json()?.as_ref().and_then(|sj| sj["groupName"].as_str().map(String::from)) {
        Some(group) => resolve_group_id(&group)?,
        None => None,
    };
    let mut txn = Transaction::new();
    // another lane by this name already there: not a second one under the same name (legacy refuses) - before
    // anything is written, so a retry after adopting the remote lane sends its rebased Versions
    if let Some(l) = lane {
        let index = read_json_opt(&remote.path.join("index.json"))?.unwrap_or(Value::Null);
        if index["lanes"].as_array().into_iter().flatten().any(|i| i["id"]["name"] == l.id.name.as_str() && i["id"]["scope"] == l.id.scope.as_str() && i["hash"] != l.hash.as_str()) {
            bail!("the remote {} already has a different lane named {}: rename this one ({BIT} lane rename) and export again", l.id.scope, l.id.name);
        }
    }
    // a lane the remote has: every head of ours builds on the remote's (another export moved it: refused, as legacy's
    // receiving scope does - nothing of theirs is overwritten); components only the remote lane has stay on it
    let mut lane_kept: Vec<Value> = Vec::new();
    if let Some(l) = lane {
        if let (Some(theirs), Some(ours)) = (remote.load(&l.hash)?.and_then(|o| o.json_value().ok()), objects.iter().find(|o| o.kind == ObjectType::Lane)) {
            let ours = RawObject::decompress(&ours.compressed)?.json_value()?;
            for field in ["components", "updateDependents"] {
                for t in theirs[field].as_array().into_iter().flatten() {
                    let id = ComponentId::new(t["id"]["scope"].as_str().unwrap_or_default(), t["id"]["name"].as_str().unwrap_or_default());
                    let Some(their_head) = t["head"].as_str() else { continue };
                    let ours_entry = ["components", "updateDependents"]
                        .iter()
                        .flat_map(|f| ours[*f].as_array().into_iter().flatten())
                        .find(|o| o["id"]["scope"] == t["id"]["scope"] && o["id"]["name"] == t["id"]["name"]);
                    match ours_entry.and_then(|o| o["head"].as_str()) {
                        None => lane_kept.push(json!({ "field": field, "entry": t })),
                        Some(our_head) if our_head == their_head => {}
                        Some(our_head) => {
                            if !descends_from(local, &remote, objects, &id, our_head, their_head)? {
                                bail!("merge conflict on remote: lane {}: {id} has a head ({their_head}) this export doesn't build on. run \"{BIT} import\" (or {BIT} lane merge) to merge the remote lane first", l.id);
                            }
                        }
                    }
                }
            }
        }
    }
    // components first: refuse before writing anything if the remote moved on
    let mut merged: Vec<(String, Value)> = Vec::new();
    // components whose remote head this export doesn't build on: all of them named at once (legacy MergeConflictOnRemote)
    let mut conflicts: Vec<String> = Vec::new();
    // the parents of the Versions being sent, read once for all the components (not once per component: a 200-component
    // merge's export parsed 40,000 Versions)
    let incoming_parents: std::cell::OnceCell<HashMap<&str, Vec<String>>> = std::cell::OnceCell::new();
    for o in objects.iter().filter(|o| o.kind == ObjectType::Component) {
        let ours = RawObject::decompress(&o.compressed)?.json_value()?;
        let Some(theirs) = remote.load(&o.hash)? else {
            // new to the remote: its whole history has to arrive with it (legacy ExportMissingVersions - a remote
            // re-created since the earlier versions were exported)
            if lane.is_none() {
                if let (Some(plan), Some(head)) = (comps.iter().find(|p| p.model.hash == o.hash), ours["head"].as_str()) {
                    let sent: std::collections::HashSet<&str> = objects.iter().filter(|x| x.kind == ObjectType::Version).map(|x| x.hash.as_str()).collect();
                    let missing: Vec<String> = VersionGraph::load(local, &plan.id)?
                        .ancestors(head)?
                        .into_iter()
                        .filter(|h| !sent.contains(h.as_str()) && !remote.has(h))
                        .map(|h| plan.model.tag_of(&h).unwrap_or(h))
                        .collect();
                    if !missing.is_empty() {
                        bail!("component \"{}\" was exported without the following version(s): {}.\nconsider adding \"--all-versions\" flag to the export command", plan.id, missing.join(", "));
                    }
                }
            }
            merged.push((o.hash.clone(), ours));
            continue;
        };
        if lane.is_some() {
            // a lane export doesn't move a component's main head: the remote keeps its Component
            continue;
        }
        let mut theirs = theirs.json_value()?;
        let plan = comps.iter().find(|p| p.model.hash == o.hash).ok_or_else(|| anyhow!("unplanned component {}", o.hash))?;
        if let Some(remote_head) = theirs["head"].as_str() {
            let ours_head = ours["head"].as_str().unwrap_or("");
            // the history behind our head, from the local scope, then what's being sent, then the remote itself (a
            // merged lane's snaps or a squash's old parents the local scope never fetched)
            let builds_on = |target: &str| -> Result<bool> {
                let local_graph = VersionGraph::load(local, &plan.id)?;
                let remote_graph = VersionGraph::load(&remote, &plan.id)?;
                let incoming = incoming_parents.get_or_init(|| {
                    objects
                        .iter()
                        .filter(|o| o.kind == ObjectType::Version)
                        .filter_map(|o| Some((o.hash.as_str(), crate::models::Version { hash: o.hash.clone(), value: RawObject::decompress(&o.compressed).ok()?.json_value().ok()? }.parents())))
                        .collect()
                });
                let mut seen = std::collections::HashSet::new();
                let mut stack = vec![ours_head.to_string()];
                while let Some(h) = stack.pop() {
                    if h == target {
                        return Ok(true);
                    }
                    if !seen.insert(h.clone()) {
                        continue;
                    }
                    let mut ps = local_graph.parents_of(&h)?;
                    if ps.is_empty() {
                        ps = incoming.get(h.as_str()).cloned().unwrap_or_default();
                    }
                    if ps.is_empty() {
                        ps = remote_graph.parents_of(&h)?;
                    }
                    stack.extend(ps);
                }
                Ok(false)
            };
            if remote_head != ours_head && !builds_on(remote_head)? {
                // the remote's head deletes the component: a new one can't take its id
                let deleted = remote.load(remote_head)?.and_then(|o| o.json_value().ok()).is_some_and(|v| {
                    v["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove") && e["config"]["removed"] == true)
                });
                if deleted {
                    bail!("{} was deleted on the remote: this is a different component with its id. rename yours ({BIT} rename), or import the deleted one to restore it", plan.id);
                }
                conflicts.push(format!("{} (remote head {remote_head})", plan.id));
                continue;
            }
        }
        // tags union, our head, our remotes list
        if let (Some(t), Some(o2)) = (theirs["versions"].as_object_mut(), ours["versions"].as_object()) {
            for (k, v) in o2 {
                t.insert(k.clone(), v.clone());
            }
        }
        theirs["head"] = ours["head"].clone();
        theirs["remotes"] = ours["remotes"].clone();
        merged.push((o.hash.clone(), crate::snap::component_order(theirs)));
    }
    if !conflicts.is_empty() {
        bail!("merge conflict on remote: the remote heads of these components aren't in the history being exported:\n  {}\nimport them ({BIT} import) and merge first", conflicts.join("\n  "));
    }
    for o in objects.iter().filter(|o| !matches!(o.kind, ObjectType::Component | ObjectType::Lane | ObjectType::LaneHistory)) {
        if !remote.has(&o.hash) {
            remote.write_compressed(&o.hash, &o.compressed)?;
        } else if sign && o.kind == ObjectType::Version {
            // a sign's Version replaces the scope's copy: only its build data may differ
            let theirs = remote.load_required(&o.hash)?.json_value()?;
            let ours = RawObject::decompress(&o.compressed)?.json_value()?;
            if !only_build_data_differs(&theirs, &ours) {
                bail!("the signed Version {} differs from the scope's in more than its build data: not replaced", o.hash);
            }
            remote.write_compressed(&o.hash, &o.compressed)?;
        } else if o.kind == ObjectType::Version {
            // a squash rewrote a Version the remote has (a lane's snap merged into main): its parents and `squashed`
            // replace the scope's copy, as legacy's receiving scope writes the Versions it gets
            let theirs = remote.load_required(&o.hash)?.json_value()?;
            let ours = RawObject::decompress(&o.compressed)?.json_value()?;
            if ours.get("squashed").is_some_and(|s| !s.is_null()) && (ours["parents"] != theirs["parents"] || ours["squashed"] != theirs["squashed"]) {
                // the scope's copy built later (signed since the lane's export, or again since ours was): its build stays
                match with_remote_build(&theirs, &ours) {
                    Some(merged) => remote.write_compressed(&o.hash, &RawObject::json(ObjectType::Version, o.hash.clone(), &merged)?.compress()?)?,
                    None => remote.write_compressed(&o.hash, &o.compressed)?,
                }
            }
        }
    }
    // a lane: the Lane as exported (its heads build on the remote's), LaneHistory entries merged
    for o in objects.iter().filter(|o| matches!(o.kind, ObjectType::Lane | ObjectType::LaneHistory)) {
        let ours = RawObject::decompress(&o.compressed)?.json_value()?;
        let value = match (o.kind, remote.load(&o.hash)?) {
            (ObjectType::LaneHistory, Some(existing)) => {
                let mut theirs = existing.json_value()?;
                if let (Some(t), Some(h)) = (theirs["history"].as_object_mut(), ours["history"].as_object()) {
                    for (k, v) in h {
                        t.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
                theirs
            }
            (ObjectType::Lane, existing) => {
                let mut ours = ours;
                // hidden updateDependents are Ripple's: an entry the remote lane no longer has (dropped there) isn't
                // brought back by this export (legacy)
                if let Some(theirs) = existing.and_then(|e| e.json_value().ok()) {
                    let remote_ids: Vec<String> = theirs["updateDependents"].as_array().into_iter().flatten().filter_map(|u| u.as_str()?.rsplit_once('@').map(|(i, _)| i.to_string())).collect();
                    if let Some(ud) = ours.get_mut("updateDependents").and_then(|u| u.as_array_mut()) {
                        ud.retain(|u| u.as_str().and_then(|x| x.rsplit_once('@')).is_some_and(|(i, _)| remote_ids.iter().any(|r| r == i)));
                    }
                }
                for k in &lane_kept {
                    if let Some(list) = ours[k["field"].as_str().unwrap_or("components")].as_array_mut() {
                        list.push(k["entry"].clone());
                    }
                }
                ours
            }
            _ => ours,
        };
        txn.replace_object(RawObject::json(o.kind, o.hash.clone(), &value)?);
    }
    let mut index_v = read_json_opt(&remote.path.join("index.json"))?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    for (hash, cv) in &merged {
        txn.replace_object(RawObject::json(ObjectType::Component, hash.clone(), cv)?);
        if let Some(items) = index_v["components"].as_array_mut() {
            if !items.iter().any(|i| i["hash"] == hash.as_str()) {
                items.push(json!({ "id": { "scope": cv["scope"], "name": cv["name"] }, "isSymlink": false, "hash": hash }));
            }
        }
    }
    for p in comps {
        // the remote's VersionHistory, built from the versions it now has
        let (vh_hash, mut vh) = load_version_history(&remote, &p.id)?;
        for v in &p.versions {
            // (a version the remote already had and the local scope never fetched: the remote's copy)
            let Some(obj) = local.load(v)?.or(remote.load(v)?) else { continue };
            add_to_version_history(&mut vh, v, &obj.json_value()?)?;
        }
        // a lane scope keeps the history closed without main's Version objects (legacy's lean lanes: the receiving
        // scope fills in the history the versions reach): the exporter's VersionHistory entries behind what was sent
        if lane.is_some() {
            let (_, local_vh) = load_version_history(local, &p.id)?;
            let entries: HashMap<String, Value> = local_vh["versions"].as_array().into_iter().flatten().filter_map(|e| Some((e["hash"].as_str()?.to_string(), e.clone()))).collect();
            let mut stack: Vec<String> = p.versions.clone();
            stack.extend(p.model.head());
            let mut seen_h = std::collections::HashSet::new();
            while let Some(h) = stack.pop() {
                if !seen_h.insert(h.clone()) {
                    continue;
                }
                let entry = match entries.get(&h) {
                    Some(e) => Some(e.clone()),
                    None => local.load(&h)?.and_then(|o| o.json_value().ok()).map(|v| json!({ "hash": h, "parents": v["parents"] })),
                };
                let Some(entry) = entry else { continue };
                for k in ["parents", "squashed"] {
                    stack.extend(entry[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)));
                }
                if let Some(list) = vh["versions"].as_array_mut() {
                    if !list.iter().any(|e| e["hash"] == h.as_str()) {
                        list.push(entry);
                    }
                }
            }
        }
        txn.replace_object(RawObject::json(ObjectType::VersionHistory, vh_hash, &vh)?);
    }
    if let Some(l) = lane {
        if let Some(items) = index_v["lanes"].as_array_mut() {
            match items.iter_mut().find(|i| i["hash"] == l.hash.as_str()) {
                // the same lane (its hash stays): its current name (a rename travels with the export)
                Some(i) => i["id"] = json!({ "name": l.id.name, "scope": l.id.scope }),
                None => items.push(json!({ "id": { "name": l.id.name, "scope": l.id.scope }, "hash": l.hash })),
            }
        }
    }
    txn.file(remote.path.join("index.json"), format!("{}\n", crate::json::stringify_indent(&index_v, 2)?));
    txn.commit(&remote)?;
    if let Some(gid) = gid {
        chown_group(&remote, objects, gid);
    }
    Ok(())
}

/// A scope server's ExportPersist: the objects an export put (`pending`, a directory laid out as a scope's
/// `objects/`) merged into the scope at `dir` exactly as an export to a scope directory merges them - the same
/// refusals (a remote head the export doesn't build on, another lane by the name, versions missing), the same
/// Component, Lane, LaneHistory and VersionHistory merges. What the exporter's workspace knew comes from the objects
/// alone: each component's versions are the Version objects sent that its head (or its lane head) reaches. The ids
/// persisted, `scope/name@head`.
pub fn persist_pending(dir: &Path, pending: &Path) -> Result<Vec<String>> {
    let (incoming, objects) = pending_objects(pending)?;
    let lane = match objects.iter().find(|o| o.kind == ObjectType::Lane) {
        Some(o) => Some(lane_from_object(&o.hash, &RawObject::decompress(&o.compressed)?.json_value()?)),
        None => None,
    };
    let mut plans = Vec::new();
    for o in objects.iter().filter(|o| o.kind == ObjectType::Component) {
        let model = ModelComponent::from_raw(&RawObject::decompress(&o.compressed)?)?;
        let id = model.id();
        let mut starts: Vec<String> = match lane.as_ref().and_then(|l| l.components.get(&id)) {
            Some(h) => vec![h.clone()],
            None => model.head().into_iter().chain(model.tags().into_iter().map(|(_, h)| h)).collect(),
        };
        let mut versions = Vec::new();
        let mut seen = BTreeSet::new();
        while let Some(h) = starts.pop() {
            if !seen.insert(h.clone()) {
                continue;
            }
            let Some(v) = crate::models::Version::load(&incoming, &h)? else { continue };
            starts.extend(v.parents());
            versions.push(h);
        }
        versions.reverse();
        let head = lane.as_ref().and_then(|l| l.components.get(&id).cloned()).or_else(|| model.head()).unwrap_or_default();
        plans.push(Plan { id, model, head, versions, new_component: false });
    }
    let comps: Vec<&Plan> = plans.iter().collect();
    persist_to_scope(dir, &incoming, &comps, &objects, lane.as_ref(), pending.join(SIGN_MARKER).exists())?;
    Ok(plans.iter().map(|p| format!("{}@{}", p.id, p.head)).collect())
}

/// A scope server's ExportValidate: every object a pending export put is what it claims to be.
pub fn validate_pending(pending: &Path) -> Result<()> {
    pending_objects(pending).map(|_| ())
}

/// The objects of a pending export, checked (each decompresses and matches its hash).
fn pending_objects(pending: &Path) -> Result<(Repository, Vec<Outgoing>)> {
    let incoming = Repository::open(pending).with_context(|| format!("no pending export at {}", pending.display()))?;
    let mut objects = Vec::new();
    for hash in incoming.list_hashes()? {
        let compressed = incoming.read_compressed(&hash)?.ok_or_else(|| anyhow!("pending object {hash} vanished"))?;
        let kind = RawObject::decompress(&compressed).with_context(|| format!("pending object {hash}"))?.kind;
        objects.push(Outgoing { hash, kind, compressed });
    }
    check_outgoing(&objects)?;
    Ok((incoming, objects))
}

/// A Lane object as received (no index entry to load it by): its id, hash and component heads.
fn lane_from_object(hash: &str, v: &Value) -> Lane {
    let id = LaneId { scope: v["scope"].as_str().unwrap_or_default().to_string(), name: v["name"].as_str().unwrap_or_default().to_string() };
    let components = v["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some((ComponentId::new(c["id"]["scope"].as_str()?, c["id"]["name"].as_str()?), c["head"].as_str()?.to_string())))
        .collect();
    Lane { id, hash: hash.to_string(), is_new: false, forked_from: None, components, update_dependents: HashMap::new() }
}

/// legacy's resolveGroupId: a shared scope's group id from /etc/group (None where there's no such thing: Windows).
fn resolve_group_id(group: &str) -> Result<Option<u32>> {
    if cfg!(windows) {
        return Ok(None);
    }
    let content = std::fs::read_to_string("/etc/group").map_err(|e| anyhow::anyhow!("unable to resolve group id of \"{group}\", got an error {e}"))?;
    let line = content.lines().find(|l| l.split(':').next() == Some(group)).ok_or_else(|| anyhow::anyhow!("unable to resolve group id of \"{group}\", the group does not exist"))?;
    let gid = line.split(':').nth(2).and_then(|g| g.trim().parse().ok()).ok_or_else(|| anyhow::anyhow!("unable to resolve group id of \"{group}\", got an error parsing /etc/group"))?;
    Ok(Some(gid))
}

/// The exported objects owned by the shared scope's group, so its other members can write them (legacy chowns every
/// object it writes). Like legacy, a user who may not chown leaves the files as they are.
fn chown_group(remote: &Repository, objects: &[Outgoing], gid: u32) {
    #[cfg(unix)]
    for o in objects {
        let _ = std::os::unix::fs::chown(remote.object_path(&o.hash), None, Some(gid));
    }
    #[cfg(not(unix))]
    let _ = (remote, objects, gid);
}

/// In a pending export: it's a sign's (`bitx sign --push`), whose Versions may replace the scope's copies
pub const SIGN_MARKER: &str = ".bitx-sign";

/// The build data a sign records on a Version (legacy SignMain/enrichComp): its `buildStatus`, `modified` log,
/// dependencies graph ref, and its extensions' `data`. Everything else of a Version is its content (files,
/// dependencies, parents, log): a sign that differs there isn't a sign.
/// The resent Versions (`ExportOptions::resend`) over a scope directory's copies: only when what differs is `hidden`
/// and the modification log (legacy's receiving scope takes a re-exported Version's hidden flag the same way).
fn replace_resent(dir: &Path, objects: &[Outgoing], resent: &BTreeSet<String>) -> Result<()> {
    if resent.is_empty() {
        return Ok(());
    }
    let remote = Repository::open(dir)?;
    let strip = |v: &Value| {
        let mut v = v.clone();
        if let Some(o) = v.as_object_mut() {
            o.remove("hidden");
            o.remove("modified");
        }
        v
    };
    for o in objects.iter().filter(|o| resent.contains(&o.hash)) {
        let Some(theirs) = remote.load(&o.hash)? else { continue };
        let ours = RawObject::decompress(&o.compressed)?.json_value()?;
        if strip(&theirs.json_value()?) == strip(&ours) {
            remote.write_compressed(&o.hash, &o.compressed)?;
        }
    }
    Ok(())
}

/// Main's export of versions a lane brought (a merged lane's snaps, a squashed head): the remote may have them
/// already, signed since the lane's export (Ripple's build recorded on its Version), while the local copy is still
/// the unbuilt one the lane's snap wrote, or one with an older build (signed again since). The remote's newer build is
/// never replaced by it: a local copy that differs only in build data isn't sent (its hash returned - the remote has
/// it) and is replaced by the remote's; one a squash rewrote gets the remote's build data ([`with_remote_build`])
/// before it goes. Legacy gets the same by re-fetching Versions not built successfully on import
/// (`reFetchUnBuiltVersion`), so its squash and export start from the signed Version. When the remote can't answer,
/// the versions go as they are; an object it answers with that isn't what it claims stops the export.
fn adopt_remote_builds(remote: &crate::remote::Remote, target: &Target, scope: &str, repo: &Repository, comps: &[&Plan], dry_run: bool) -> Result<BTreeSet<String>> {
    let mut skip = BTreeSet::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut candidates: Vec<String> = Vec::new();
    for v in comps.iter().flat_map(|p| p.versions.iter()) {
        if !seen.insert(v.as_str()) {
            continue;
        }
        let Some(ver) = crate::models::Version::load(repo, v)? else { continue };
        if ver.value["origin"]["lane"].is_object() || ver.value.get("squashed").is_some_and(|s| !s.is_null()) {
            candidates.push(v.clone());
        }
    }
    if candidates.is_empty() {
        return Ok(skip);
    }
    let wanted: HashSet<&str> = candidates.iter().map(String::as_str).collect();
    // (hash, the remote's copy compressed)
    let theirs: Vec<(String, Vec<u8>)> = match target {
        Target::File(dir) => match Repository::open(dir) {
            Ok(r) => candidates.iter().filter_map(|h| r.read_compressed(h).ok().flatten().map(|c| (h.clone(), c))).collect(),
            Err(_) => Vec::new(),
        },
        // (in batches of 50, as fetch_objects_into asks: --all-versions may bring a lane's whole history)
        _ => {
            let mut out = Vec::new();
            for batch in candidates.chunks(50) {
                match remote.fetch_direct(scope, batch, json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false })) {
                    Ok(got) => {
                        crate::remote::check_integrity(&got).with_context(|| format!("{scope}'s copies of the versions a lane brought: nothing was exported"))?;
                        out.extend(got.into_iter().filter(|f| f.object.kind == ObjectType::Version).map(|f| (f.hash, f.compressed)));
                    }
                    Err(e) => crate::progress::log(&format!("export: {scope} couldn't send its copies of {} versions a lane brought ({e:#}); they're sent as they are", batch.len())),
                }
            }
            out
        }
    };
    for (hash, compressed) in theirs {
        if !wanted.contains(hash.as_str()) {
            continue;
        }
        let Ok(their_value) = RawObject::decompress(&compressed).and_then(|o| o.json_value()) else { continue };
        let ours = repo.load_required(&hash)?.json_value()?;
        if !remote_build_is_newer(&their_value, &ours) {
            continue;
        }
        if only_build_data_differs(&their_value, &ours) {
            skip.insert(hash.clone());
            if !dry_run {
                repo.write_compressed(&hash, &compressed)?;
            }
        } else if let Some(merged) = with_remote_build(&their_value, &ours) {
            if !dry_run {
                repo.write_compressed(&hash, &RawObject::json(ObjectType::Version, hash.clone(), &merged)?.compress()?)?;
            }
        }
    }
    if !skip.is_empty() {
        crate::progress::log(&format!("export: {} versions {scope} already has with a newer build aren't sent again", skip.len()));
    }
    Ok(skip)
}

/// `theirs` has a build `ours` should take: ours has none (no `buildStatus`, or pending), or theirs was signed later.
/// Only the sign entries of their `modified` logs count (`sign. buildStatus: <status>`: legacy's SignMain.getModifiedLog,
/// teambit/bit scopes/scope/sign/sign.main.runtime.ts:202 before the sign aspect left the repository, which Ripple's
/// builds record to this day; bitx's sign writes the same) - a squash, a hidden flag or any other local change says nothing about whose build is newer: theirs is
/// newer when its last sign is later than ours, or (as late) when it has signs ours doesn't.
fn remote_build_is_newer(theirs: &Value, ours: &Value) -> bool {
    if crate::import::version_unbuilt(theirs) {
        return false;
    }
    if crate::import::version_unbuilt(ours) {
        return true;
    }
    let signs = |v: &Value| -> Vec<Value> { v["modified"].as_array().into_iter().flatten().filter(|m| m["message"].as_str().is_some_and(|x| x.starts_with("sign."))).cloned().collect() };
    let date = |m: &Value| m["date"].as_str().and_then(|s| s.parse::<i64>().ok()).or_else(|| m["date"].as_i64()).unwrap_or(0);
    let (theirs_signs, ours_signs) = (signs(theirs), signs(ours));
    let last = |l: &[Value]| l.iter().map(date).max();
    match last(&theirs_signs).cmp(&last(&ours_signs)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => theirs_signs.iter().any(|m| !ours_signs.contains(m)),
    }
}

/// A Version `ours` over a copy `theirs` with a newer build ([`remote_build_is_newer`]): `theirs` (its build status,
/// builder data, dependency graph, the `modified` entries of its signs) with what was changed locally - a squash's
/// parents and `squashed`, its log (a squash may replace the message) and the `modified` entries `theirs` doesn't
/// have, in date order. None when `theirs` has no newer build to keep.
pub(crate) fn with_remote_build(theirs: &Value, ours: &Value) -> Option<Value> {
    if !remote_build_is_newer(theirs, ours) {
        return None;
    }
    let mut v = theirs.clone();
    let o = v.as_object_mut()?;
    for k in ["parents", "squashed", "log"] {
        match ours.get(k) {
            Some(x) => {
                o.insert(k.to_string(), x.clone());
            }
            None => {
                o.shift_remove(k);
            }
        }
    }
    let mut modified: Vec<Value> = theirs["modified"].as_array().cloned().unwrap_or_default();
    for m in ours["modified"].as_array().into_iter().flatten() {
        if !modified.contains(m) {
            modified.push(m.clone());
        }
    }
    let date = |m: &Value| m["date"].as_str().and_then(|s| s.parse::<i64>().ok()).or_else(|| m["date"].as_i64()).unwrap_or(0);
    modified.sort_by_key(date);
    if !modified.is_empty() {
        o.insert("modified".into(), Value::Array(modified));
    }
    Some(crate::snap::reorder_version(v))
}

fn only_build_data_differs(theirs: &Value, ours: &Value) -> bool {
    let strip = |v: &Value| -> Value {
        let mut v = v.clone();
        if let Some(o) = v.as_object_mut() {
            for k in ["buildStatus", "modified", "dependenciesGraphRef"] {
                o.remove(k);
            }
            if let Some(exts) = o.get_mut("extensions").and_then(|e| e.as_array_mut()) {
                for e in exts.iter_mut() {
                    if let Some(e) = e.as_object_mut() {
                        e.remove("data");
                    }
                }
                // the build adds the aspects whose data it records (builder, pkg), with no config of their own
                exts.retain(|e| {
                    let recorded_by_build = matches!(crate::models::ext_id(e).as_deref(), Some("teambit.pipelines/builder" | "teambit.pkg/pkg"));
                    let configured = e["config"].as_object().is_some_and(|c| !c.is_empty());
                    !recorded_by_build || configured
                });
            }
        }
        v
    };
    strip(theirs) == strip(ours)
}

/// Pushes signed Versions (`bitx sign --push`, legacy SignMain.exportExtensionsDataIntoScopes): each with its
/// artifacts' files, to its component's scope - or, on a lane, the lane's scope. bit.cloud's central hub gets them in
/// one request with legacy's sign options (`origin: sign`, `signComponents`, `idsHashMaps`); a scope server or a
/// scope directory replaces its Versions' build data (`SIGN_MARKER`).
pub fn push_signed(scope_path: &Path, remote: &crate::remote::Remote, repo: &Repository, signed: &[(ComponentId, String, RawObject)], lane_scope: Option<&str>) -> Result<()> {
    let mut by_scope: BTreeMap<String, Vec<Outgoing>> = BTreeMap::new();
    for (id, _, version) in signed {
        let scope = lane_scope.unwrap_or(&id.scope).to_string();
        let objects = by_scope.entry(scope).or_default();
        let mut seen: BTreeSet<String> = objects.iter().map(|o| o.hash.clone()).collect();
        let value = version.json_value()?;
        push(objects, &mut seen, version.hash.clone(), ObjectType::Version, version.compress()?);
        for r in artifact_refs(&value).into_iter().chain(value["dependenciesGraphRef"].as_str().map(String::from)) {
            if let Some(raw) = repo.read_compressed(&r)? {
                let kind = RawObject::decompress(&raw).map(|o| o.kind).unwrap_or(ObjectType::Source);
                push(objects, &mut seen, r, kind, raw);
            }
        }
    }
    let mut hub: Vec<(String, Vec<u8>)> = Vec::new();
    for (scope, objects) in &by_scope {
        check_outgoing(objects)?;
        crate::progress::phase(format!("pushing {} signed object{} to {scope}", objects.len(), if objects.len() == 1 { "" } else { "s" }), 0);
        match resolve_target_in(scope_path, scope)? {
            Target::File(dir) => persist_to_scope(&dir, repo, &[], objects, None, true)?,
            Target::Direct(url) => crate::remote::push_direct_with(remote, &url, &objects.iter().map(|o| (o.hash.clone(), o.compressed.clone())).collect::<Vec<_>>(), &json!({ "sign": true }))?,
            Target::Hub => hub.extend(objects.iter().map(|o| (format!("{scope}/{}", o.hash), o.compressed.clone()))),
        }
    }
    if !hub.is_empty() {
        let options = sign_push_options(&signed.iter().map(|(id, v, o)| (id, v.as_str(), o.hash.as_str())).collect::<Vec<_>>());
        remote.push_hub_with(&hub, options.to_string())?;
    }
    Ok(())
}

/// bit.cloud's push options for signed Versions, as legacy's exportExtensionsDataIntoScopes sends them: each component
/// as `id.toString()` - `id@<tag>` for a tagged version, `id@<hash>` for a snap (bit.cloud's sign step looks the
/// components up by them) - and each Version hash mapped to it.
pub fn sign_push_options(signed: &[(&ComponentId, &str, &str)]) -> Value {
    let mut ids_hashes = serde_json::Map::new();
    let mut sign_components = Vec::new();
    for (id, version, hash) in signed {
        ids_hashes.insert(hash.to_string(), json!(format!("{id}@{version}")));
        sign_components.push(format!("{id}@{version}"));
    }
    json!({ "origin": "sign", "sign": true, "signComponents": sign_components, "idsHashMaps": ids_hashes })
}

#[cfg(test)]
mod failed_export_tests {
    use super::*;

    /// An export queued behind one that began while this workspace sent an export bit.cloud failed is queued behind
    /// that failed one (its failure said); behind one that began later, or another scope's, it isn't
    #[test]
    fn a_queue_held_by_this_workspaces_failed_export_is_recognized() {
        let dir = std::env::temp_dir().join(format!("bitx-failed-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("objects")).unwrap();
        let repo = Repository::open(&dir).unwrap();
        let now: u64 = crate::lane::now_ms().parse().unwrap();
        record_failed_export(&repo, "org.s", now - 5_000, "org.s: Persist failed: unable to save Version abc");
        assert_eq!(own_failed_export(&repo, "org.s", &format!("{}-3384443", now - 4_000)).as_deref(), Some("org.s: Persist failed: unable to save Version abc"));
        assert_eq!(own_failed_export(&repo, "org.s", &format!("{}-1", now + 10 * 60_000)), None);
        assert_eq!(own_failed_export(&repo, "org.other", &format!("{}-1", now - 4_000)), None);
        assert_eq!(own_failed_export(&repo, "org.s", "another export"), None);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod sign_tests {
    use super::*;

    #[test]
    fn sign_push_options_name_a_tag_by_its_tag_and_a_snap_by_its_hash() {
        let tagged = ComponentId { scope: "org.s".into(), name: "a".into() };
        let snapped = ComponentId { scope: "org.s".into(), name: "b".into() };
        let snap = "b".repeat(40);
        let tag_hash = "a".repeat(40);
        let o = sign_push_options(&[(&tagged, "0.0.1", &tag_hash), (&snapped, &snap, &snap)]);
        assert_eq!(o["origin"], "sign");
        assert_eq!(o["signComponents"], json!(["org.s/a@0.0.1", format!("org.s/b@{snap}")]));
        assert_eq!(o["idsHashMaps"][&tag_hash], "org.s/a@0.0.1");
        assert_eq!(o["idsHashMaps"][&snap], format!("org.s/b@{snap}"));
    }

    #[test]
    fn a_sign_may_change_only_the_build_data() {
        let pending = json!({ "files": [{ "name": "index.ts", "file": "a" }], "log": { "message": "first" }, "buildStatus": "pending",
            "extensions": [{ "name": "teambit.envs/envs", "config": { "env": "x" }, "data": {} }] });
        let mut signed = pending.clone();
        signed["buildStatus"] = json!("succeed");
        signed["modified"] = json!([{ "message": "sign. buildStatus: succeed" }]);
        signed["extensions"][0]["data"] = json!({ "id": "x" });
        signed["extensions"].as_array_mut().unwrap().push(json!({ "name": "teambit.pipelines/builder", "config": {}, "data": { "pipeline": [] } }));
        assert!(only_build_data_differs(&pending, &signed));
        let mut tampered = signed.clone();
        tampered["files"][0]["file"] = json!("b");
        assert!(!only_build_data_differs(&pending, &tampered));
        let mut reconfigured = signed;
        reconfigured["extensions"][0]["config"] = json!({ "env": "y" });
        assert!(!only_build_data_differs(&pending, &reconfigured));
    }

    #[test]
    fn a_squash_over_a_signed_copy_keeps_its_build() {
        let signed = json!({ "log": { "message": "lane", "date": "1" }, "buildStatus": "succeed", "parents": ["p1"],
            "extensions": [{ "name": "teambit.pipelines/builder", "config": {}, "data": { "pipeline": [1] } }],
            "modified": [{ "date": "5", "message": "sign. buildStatus: succeed" }] });
        let squashed = json!({ "log": { "message": "lane", "date": "1" }, "buildStatus": "pending", "parents": ["main"],
            "squashed": { "previousParents": ["p1"] }, "extensions": [{ "name": "teambit.pipelines/builder", "config": {}, "data": {} }],
            "modified": [{ "date": "3", "message": "squashed during merge from s/dev" }] });
        let v = with_remote_build(&signed, &squashed).unwrap();
        assert_eq!(v["buildStatus"], "succeed");
        assert_eq!(v["extensions"][0]["data"]["pipeline"], json!([1]));
        assert_eq!(v["parents"], json!(["main"]));
        assert_eq!(v["squashed"]["previousParents"], json!(["p1"]));
        let messages: Vec<&str> = v["modified"].as_array().unwrap().iter().map(|m| m["message"].as_str().unwrap()).collect();
        assert_eq!(messages, ["squashed during merge from s/dev", "sign. buildStatus: succeed"]);
        // nothing to keep: the remote's copy unbuilt, or ours built
        assert!(with_remote_build(&squashed, &squashed).is_none());
        assert!(with_remote_build(&signed, &signed).is_none());
        // ours built too (a failed sign, then squashed): a newer sign on theirs wins, an older one doesn't
        let mut ours_failed = squashed.clone();
        ours_failed["buildStatus"] = json!("failed");
        ours_failed["modified"] = json!([{ "date": "2", "message": "sign. buildStatus: failed" }, { "date": "3", "message": "squashed during merge from s/dev" }]);
        let v = with_remote_build(&signed, &ours_failed).unwrap();
        assert_eq!(v["buildStatus"], "succeed");
        assert_eq!(v["parents"], json!(["main"]));
        assert_eq!(v["modified"].as_array().unwrap().len(), 3);
        let mut older = signed.clone();
        older["modified"] = json!([{ "date": "2", "message": "sign. buildStatus: failed" }]);
        assert!(with_remote_build(&older, &ours_failed).is_none());
    }

    #[test]
    fn only_signs_decide_whose_build_is_newer() {
        let sign = |d: &str| json!({ "date": d, "message": "sign. buildStatus: succeed" });
        let squash = |d: &str| json!({ "date": d, "message": "squashed during merge from s/dev" });
        let v = |m: Value| json!({ "buildStatus": "succeed", "modified": m });
        // re-signed on the remote, then the stale local copy squashed: the squash (later) doesn't make ours newer
        assert!(remote_build_is_newer(&v(json!([sign("1"), sign("5")])), &v(json!([sign("1"), squash("9")]))));
        // ours squashed after the only sign there is: theirs isn't newer
        assert!(!remote_build_is_newer(&v(json!([sign("1")])), &v(json!([sign("1"), squash("9")]))));
        // ours signed later (locally): ours stays
        assert!(!remote_build_is_newer(&v(json!([sign("3")])), &v(json!([sign("7")]))));
        // the same time, a sign ours doesn't have: theirs
        let other = json!({ "date": "3", "message": "sign. buildStatus: failed" });
        assert!(remote_build_is_newer(&v(json!([sign("3")])), &v(json!([other]))));
        // ours failed (a sign, then the merge's squash), theirs signed again by Ripple's legacy sign and succeeded:
        // the log entries as legacy writes them (getBasicLog's username, email, date)
        let legacy = |d: &str, status: &str| json!({ "username": "ripple", "email": "ripple@bit.cloud", "date": d, "message": format!("sign. buildStatus: {status}") });
        let ours_failed = json!({ "buildStatus": "failed", "modified": [legacy("100", "failed"), squash("200")] });
        let theirs_succeed = json!({ "buildStatus": "succeed", "modified": [legacy("100", "failed"), legacy("300", "succeed")] });
        assert!(remote_build_is_newer(&theirs_succeed, &ours_failed));
        assert_eq!(with_remote_build(&theirs_succeed, &ours_failed).unwrap()["buildStatus"], "succeed");
        assert!(!remote_build_is_newer(&ours_failed, &theirs_succeed));
        // ours never built: any build of theirs; theirs never built: never
        assert!(remote_build_is_newer(&v(json!([])), &json!({ "buildStatus": "pending" })));
        assert!(!remote_build_is_newer(&json!({ "buildStatus": "pending", "modified": [sign("9")] }), &v(json!([]))));
    }
}
