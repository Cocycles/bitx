use std::path::PathBuf;
use bit_core::program::BIT;
use bit_core::platform::Canonical;
use std::time::Instant;

use anyhow::Result;
use bit_core::import::{import as do_import, ImportOptions};
use bit_core::install::peers::Conflict;
use bit_core::remote::Remote;
use bit_core::workspace::init::{init as do_init, InitOptions};
use bit_core::workspace::Workspace;

use crate::pretty::Style;

pub fn init(dir: Option<PathBuf>, mut opts: InitOptions, agent_flags: crate::agents_view::InitAgentFlags) -> Result<()> {
    let dir = match dir {
        Some(d) => d,
        None => std::env::current_dir()?,
    };
    if let Some(scope) = opts.default_scope.as_deref() {
        bit_core::models::ensure_valid_scope_name(scope)?;
    }
    let created = !dir.join(bit_core::workspace::WORKSPACE_JSONC).exists();
    // a new workspace without --default-scope: the scope its git remote implies (`github.com/apache/kafka` →
    // `apache.kafka`), else the placeholder `my-scope` - said so either way
    let mut scope_from: Option<&str> = None;
    if created && opts.default_scope.is_none() {
        match bit_core::workspace::init::scope_from_git_remote(&dir).filter(|s| bit_core::models::ensure_valid_scope_name(s).is_ok()) {
            Some(s) => {
                opts.default_scope = Some(s);
                scope_from = Some("the git remote");
            }
            None => scope_from = Some("placeholder"),
        }
    }
    let mut agents = crate::agents_view::before_init(&dir, &mut opts, &agent_flags)?;
    let ws = do_init(&dir, &opts)?;
    // a manifest-mode workspace writes none of the user's files unasked (as --manifest): agent instructions and
    // .mcp.json only with --agent / --mcp or the interactive setup (legacy's every-workspace files are .bitmap mode's)
    if ws.is_manifest_mode() && !agents.requested {
        agents.only_asked = true;
    }
    agents.manifest_mode |= ws.is_manifest_mode();
    let st = Style::detect();
    println!(" {} {} {}", st.green("✓"), st.bold("initialized a bit workspace"), st.dim(&ws.root.display().to_string()));
    match scope_from {
        Some("the git remote") => println!("   {} default scope {} {}", st.dim("·"), st.bold(opts.default_scope.as_deref().unwrap_or_default()), st.dim(bit_core::cmds!("(from the git remote · {BIT} scope set <owner.scope> to change it)"))),
        Some(_) => println!("   {} default scope {} {}", st.yellow("⚠"), st.bold("my-scope"), st.dim(bit_core::cmds!("(a placeholder · {BIT} scope set <owner.scope> before you export)"))),
        None => {}
    }
    // (--manifest: what it finds shows on the next status)
    if ws.is_manifest_mode() && !opts.manifest {
        let config = ws.config()?;
        let found = bit_core::workspace::manifest::discover(&ws.root, config.as_ref())?;
        let scope = ws.default_scope()?.unwrap_or_default();
        println!("   {} {} component{} from manifests · versions in {}", st.dim("·"), found.len(), if found.len() == 1 { "" } else { "s" }, bit_core::workspace::manifest::LOCK);
        for d in &found {
            println!("   {} {:<32} {}  {}", st.green("+"), format!("{}/{}", d.scope.as_deref().unwrap_or(&scope), d.name), st.dim(&d.path), st.dim(&format!("({})", d.source)));
        }
    }
    crate::agents_view::after_init(&ws.root, created, &agents)
}

/// `override_local`: write over local changes (legacy's --override).
/// The objects of `ids` from their remotes, nothing printed and nothing written to the workspace: a best-effort fetch
/// (the caller decides what a failure means).
pub fn import_quiet(ids: Vec<String>) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let opts = ImportOptions { objects_only: true, ..Default::default() };
    do_import(&ws, &Remote::new(), &ids, &opts).map(|_| ())
}

/// How long status's lookups on the side wait to connect: twice that (a connect timeout is tried once more) is what
/// a blackholed remote costs.
const SIDE_LOOKUP_CONNECT: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a lookup that got no answer isn't asked again (status's, on the side).
const UNANSWERED_TTL_SECS: u64 = 600;

/// A manifest-mode workspace fresh from git (a clone, a pull of CI's versions): the versions bit.lock records whose
/// objects the local scope doesn't have yet are fetched - what `bitx import` does - before a command that reads them,
/// so the first `status` after `git clone` + `pnpm install` isn't a list of "objects missing". Best effort: with
/// `BITX_BIT_CLOUD=off` only from the workspace's own remotes (file:// / http://), never bit.cloud; a failure
/// (offline, no access) leaves the command to report them as before. A .bitmap workspace keeps legacy's "please use
/// bit import" note.
pub fn fetch_pending_objects() {
    let _ = fetch_pending(false);
}

/// [`fetch_pending_objects`]; Some(why) when bit.lock's exported versions the local scope lacks stay missing (no
/// answer, refused). `install`: an install asks again whatever an earlier command got - it would otherwise plan
/// without those versions' envs.
fn fetch_pending(install: bool) -> Option<String> {
    // (BITX_BIT_CLOUD=off: only the scopes the workspace has as its own remotes - file:// or http:// in scope.json -
    // never bit.cloud)
    let cloud_off = bit_core::cloud_gate::bit_cloud_off();
    let Ok(cwd) = std::env::current_dir() else { return None };
    let Ok(ws) = Workspace::find(&cwd) else { return None };
    if !ws.is_manifest_mode() {
        return None;
    }
    // bit.lock's exported versions whose Version object isn't here (read from bit.lock and the scope: no status)
    let Ok(lock) = bit_core::workspace::manifest::read_lock(&ws.root) else { return None };
    let repo = bit_core::repo::Repository::open(&ws.scope_path).ok();
    let have = |id: &bit_core::models::ComponentId, v: &str| {
        repo.as_ref().is_some_and(|r| bit_core::models::ModelComponent::load(r, id).ok().flatten().and_then(|m| m.resolve(v)).is_some_and(|h| r.has(&h)))
    };
    let wanted: Vec<String> = lock
        .values()
        // (only exported versions: one tagged here and never exported has nothing to fetch)
        .filter(|c| c["exported"].as_bool() == Some(true))
        .filter_map(|c| Some((c["id"].as_str()?, c["version"].as_str().filter(|v| !v.is_empty())?)))
        .filter(|(id, v)| {
            // (bit.lock's ids always carry their scope, dotted or not)
            let cid = bit_core::models::ComponentId::parse_scoped(id).0;
            !cid.scope.is_empty() && !have(&cid, v)
        })
        .map(|(id, v)| format!("{id}@{v}"))
        .collect();
    // and its soft tags (a release pull request's, new packages' too) whose exact version the scope doesn't have:
    // released since, they're the current versions - settled as the CI import settles them, so status shows them, not
    // changes since the previous ones. An unreleased one isn't asked again until bit.lock's soft tags change (a pull,
    // a new soft tag): status runs often
    let soft: Vec<String> = lock
        .values()
        .filter_map(|c| Some((c["id"].as_str()?, c["nextVersion"]["version"].as_str().filter(|v| bit_core::semver::Semver::parse(v).is_some())?)))
        .filter(|(id, v)| {
            let cid = bit_core::models::ComponentId::parse_scoped(id).0;
            !cid.scope.is_empty() && !have(&cid, v)
        })
        .map(|(id, v)| format!("{id}@{v}"))
        .collect();
    let asked = ws.scope_path.join("cache").join("nbit").join("soft-tags-asked");
    let key = soft.join("\n");
    let ask_soft = !soft.is_empty() && !bit_core::read_only::on() && (!wanted.is_empty() || std::fs::read_to_string(&asked).ok().as_deref() != Some(key.as_str()));
    let wanted: Vec<String> = if cloud_off {
        let remote = Remote::new();
        wanted.into_iter().filter(|w| bit_core::models::ComponentId::parse_scoped(w).0.scope.split('/').next().is_some_and(|s| remote.is_configured_remote(s))).collect()
    } else {
        wanted
    };
    // a lookup that got no answer (offline, a scope the remote doesn't have, refused) isn't asked again for a while:
    // status runs often, and each would pay the lookup again
    let unanswered = ws.scope_path.join("cache").join("nbit").join("lookups-unanswered");
    // (with the credentials it was asked with: a login since, or a token in the environment now, asks again)
    let credentials = bit_core::global_config::GlobalConfig::load().token().map(|t| bit_core::hash::sha1_hex(t.as_bytes())[..12].to_string()).unwrap_or_else(|| "none".into());
    let all_key = format!("{credentials}\n{}\n--\n{key}", wanted.join("\n"));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let recently_unanswered = std::fs::read_to_string(&unanswered).ok().and_then(|t| {
        let (at, k) = t.split_once('\n')?;
        (k == all_key).then(|| at.trim().parse::<u64>().ok()).flatten()
    }).is_some_and(|at| now.saturating_sub(at) < UNANSWERED_TTL_SECS);
    if recently_unanswered && !install && (!wanted.is_empty() || ask_soft) {
        bit_core::progress::log("bit.lock's versions and soft tags: no answer a few minutes ago - not asked again yet");
        return None;
    }
    let remember_unanswered = || {
        if bit_core::read_only::on() {
            return;
        }
        if let Some(dir) = unanswered.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&unanswered, format!("{now}\n{all_key}"));
    };
    let st = Style::detect();
    if !wanted.is_empty() {
        eprintln!(" {} {}", st.dim("·"), st.dim(&format!("fetching {} component version{} recorded in bit.lock, not in the local scope yet", wanted.len(), if wanted.len() == 1 { "" } else { "s" })));
        // (bounded, as status runs it: an unreachable remote costs the connect timeout once)
        let opts = ImportOptions { objects_only: true, ..Default::default() };
        if let Err(e) = do_import(&ws, &Remote::quick_with(SIDE_LOOKUP_CONNECT), &wanted, &opts) {
            // (no answer: its soft tags aren't asked about too - a later command tries both again)
            remember_unanswered();
            // (what's still missing: a refused scope's versions, while another scope's came)
            let missing = still_missing(&ws, &wanted);
            if missing.is_empty() {
                return None;
            }
            let shown = if missing.len() > 3 { format!("{}, +{} more", missing[..3].join(", "), missing.len() - 3) } else { missing.join(", ") };
            return Some(format!("{} component version{} bit.lock records couldn't be fetched ({shown}): {}", missing.len(), if missing.len() == 1 { "" } else { "s" }, first_line(&format!("{e:#}"))));
        }
    }
    if ask_soft {
        bit_core::progress::log(&format!("looking up whether bit.lock's soft tags are released: {}", soft.join(", ")));
        // (bounded: a remote that can't be reached costs the connect timeout once, not a status stalled for minutes)
        let answered = match bit_core::snap::settle_soft_tags_checked(&ws, Some(&Remote::quick_with(SIDE_LOOKUP_CONNECT))) {
            Ok((settled, answered)) => {
                // (a log line: the command's own output - `status --json` - stays as it was)
                if !settled.is_empty() {
                    bit_core::progress::log(&format!("{} soft tag(s) already released: bit.lock settled at {}", settled.len(), settled.iter().map(|(id, v)| format!("{id}@{v}")).collect::<Vec<_>>().join(", ")));
                }
                answered
            }
            Err(_) => false,
        };
        // (an answer is remembered until the soft tags change; no answer, for a few minutes)
        if answered {
            if let Some(dir) = asked.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&asked, &key);
            let _ = std::fs::remove_file(&unanswered);
        } else {
            remember_unanswered();
        }
    }
    None
}

/// Which of `wanted` (`id@version`) the local scope still lacks.
fn still_missing(ws: &Workspace, wanted: &[String]) -> Vec<String> {
    let repo = bit_core::repo::Repository::open(&ws.scope_path).ok();
    wanted
        .iter()
        .filter(|w| {
            let Some((id, v)) = w.rsplit_once('@') else { return false };
            let cid = bit_core::models::ComponentId::parse_scoped(id).0;
            !repo.as_ref().is_some_and(|r| bit_core::models::ModelComponent::load(r, &cid).ok().flatten().and_then(|m| m.resolve(v)).is_some_and(|h| r.has(&h)))
        })
        .cloned()
        .collect()
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or(s)
}

/// Legacy's install imports first: its importer's pre-install hook runs `importCurrentObjects` - `bit import` with no
/// ids, objects only, asking each component only for what's newer than the head its remote ref has
/// (`fetchHeadIfLocalIsBehind`) - so the local scope knows every exported workspace component's remote head (on an
/// exported lane, the remote lane merged into the local one). Without it, a scope that is behind its remote (a clone
/// whose .bitmap is at 0.0.1 while another workspace exported 0.0.2) shows nothing outdated, and a snap goes on top of
/// the old version instead of refusing as legacy does. Nothing is written to the workspace. Then the .bitmap versions
/// the scope still lacks ([`fetch_bitmap_objects_with`]).
/// Lean: an unchanged component costs its id in a request and nothing back ([`bit_core::import::refresh_main_heads`]);
/// a lane's components come with the lane, not asked again. Never stalls: connecting is bounded
/// ([`Remote::quick`]), a remote that can't be reached is said once and the rest skipped, and one scope or component
/// that's refused doesn't keep the others' from coming (`BITX_BIT_CLOUD=off`: only the workspace's own remotes). A
/// manifest-mode workspace's are bit.lock's ([`fetch_pending_objects`]).
/// The main heads' requests run on a thread (they write nothing) from the start - beside the lane's sync and the
/// .bitmap versions' fetch, then the install's packages; [`HeadRefresh::finish`] writes what came back and says what
/// failed. On a terminal a line says what's waited on while nothing else is drawn ([`HeadsLine`]).
pub fn import_current_objects_start() -> HeadRefresh {
    start_head_refresh()
}

/// The head refresh of [`import_current_objects_start`] under way.
pub struct HeadRefresh {
    job: Option<(std::path::PathBuf, std::thread::JoinHandle<Option<bit_core::import::HeadDeltas>>, Instant, usize, usize)>,
}

/// "checking remote heads (N scopes)" as install's live line, on a terminal only (elsewhere, nothing: the refresh
/// says only what failed), while the refresh is waited on before the install or after it. Gone when dropped.
struct HeadsLine(Option<crate::progress_view::Progress>);

impl HeadsLine {
    fn show(scopes: usize) -> Self {
        use std::io::IsTerminal;
        if !std::io::stderr().is_terminal() || std::env::var_os("CI").is_some() {
            return HeadsLine(None);
        }
        // (the label stays: what the lane's fetch is doing meanwhile shows after it)
        bit_core::progress::clear();
        HeadsLine(Some(crate::progress_view::Progress::start(&format!("install · checking remote heads ({scopes} scope{})", if scopes == 1 { "" } else { "s" }))))
    }
}

impl Drop for HeadsLine {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            p.finish();
        }
    }
}

/// The main heads' requests started, then the remote lane merged and the .bitmap versions the scope lacks fetched.
fn start_head_refresh() -> HeadRefresh {
    let none = HeadRefresh { job: None };
    let Ok(cwd) = std::env::current_dir() else { return none };
    let Ok(ws) = Workspace::find(&cwd) else { return none };
    if ws.is_manifest_mode() {
        // versions that couldn't be fetched: said; the install plans those components from their files and manifests
        // (status_for_install), as new ones, so bit.lock keeps what they need
        if let Some(why) = fetch_pending(true) {
            eprintln!(" {} {why}", Style::detect().yellow("⚠"));
            eprintln!("   {}", Style::detect().dim("their dependencies are installed as their files and manifests declare them; log in (bitx login) or check access to the scopes, then install again"));
        }
        return none;
    }
    let remote = Remote::quick();
    let cloud_off = bit_core::cloud_gate::bit_cloud_off();
    // (and with BITX_BIT_CLOUD=off, a loopback scope lookup - a local stand-in for bit.cloud - is the workspace's own)
    let local_lookup = bit_core::cloud_gate::is_loopback(&bit_core::global_config::GlobalConfig::load().symphony_url());
    let reachable = |id: &bit_core::models::ComponentId| !cloud_off || local_lookup || id.scope.split('/').next().is_some_and(|s| remote.is_configured_remote(s));
    let Ok(bitmap) = ws.bitmap() else { return none };
    // (exported ones only: a component never exported has no remote to come from - legacy's hasScope; nor one kept
    // local)
    let all: Vec<bit_core::models::ComponentId> = bitmap.entries.iter().filter(|e| !e.is_new() && !e.scope().is_empty() && !e.local_only()).map(|e| e.id()).filter(|id| reachable(id)).collect();
    if all.is_empty() {
        fetch_bitmap_objects_with(&remote);
        return none;
    }
    let t = Instant::now();
    let scopes = all.iter().map(|id| id.scope.as_str()).collect::<std::collections::BTreeSet<_>>().len();
    let line = HeadsLine::show(scopes);
    // main's heads asked for right away, on a thread (it writes nothing): beside the lane's sync and the .bitmap
    // versions' fetch below, then the install. On an exported lane, its components aren't asked: they come with the
    // lane - those of the local lane, and the .bitmap entries only on lanes (a component new on the lane, pulled with
    // .bitmap). A lane not exported yet syncs nothing: its components are asked on main, as legacy's
    let mut on_lane: std::collections::HashSet<bit_core::models::ComponentId> = Default::default();
    if let Some(id) = bitmap.lane_id().and_then(|l| bit_core::heads::LaneId::parse(&l)) {
        let local = bit_core::repo::Repository::open(&ws.scope_path).ok().and_then(|r| bit_core::heads::Lane::load(&r, &id).ok().flatten());
        // (as the sync below decides: a local lane that isn't new, or one the scope lost that .bitmap says is exported)
        let exported = match &local {
            Some(lane) => !lane.is_new,
            None => bitmap.lane.as_ref().is_some_and(|l| l["exported"] != false),
        };
        if exported {
            on_lane.extend(bitmap.entries.iter().filter(|e| e.value["onLanesOnly"] == true).map(|e| e.id()));
            on_lane.extend(local.into_iter().flat_map(|lane| lane.components.into_keys()));
        }
    }
    let main: Vec<bit_core::models::ComponentId> = all.into_iter().filter(|id| !on_lane.contains(id)).collect();
    let count = main.len();
    let scope_path = ws.scope_path.clone();
    let path = scope_path.clone();
    let handle = std::thread::spawn(move || {
        let repo = bit_core::repo::Repository::open(&path).ok()?;
        Some(bit_core::import::fetch_main_head_deltas(&repo, &Remote::quick(), &main))
    });
    // on an exported lane: the remote lane merged into the local one (legacy imports with the current remote lane)
    let lane_failed = match bitmap.lane_id() {
        Some(_) => bit_core::checkout::sync_current_lane_fetched(&ws, &remote).err(),
        None => None,
    };
    drop(line);
    // (the lane fetch's phases are done: the install's live line starts with its own)
    bit_core::progress::clear();
    // (unreachable or not, said; the rest goes on, best effort - the .bitmap versions, main's heads: another host may
    // answer, and one that can't be reached costs a bounded connect timeout)
    if let Some(e) = lane_failed {
        warn_refresh(&format!("{e:#}").lines().next().unwrap_or_default().to_string());
    }
    fetch_bitmap_objects_with(&remote);
    HeadRefresh { job: Some((scope_path, handle, t, count, scopes)) }
}

impl HeadRefresh {
    /// What the requests brought, written into the local scope (the Components, remote refs and index), and what
    /// failed said once.
    pub fn finish(self) {
        let Some((scope_path, handle, t, count, scopes)) = self.job else { return };
        // (still answering after the install: said on a terminal, not a silent wait)
        let waited = Instant::now();
        let line = (!handle.is_finished()).then(|| HeadsLine::show(scopes));
        let deltas = handle.join().ok().flatten();
        drop(line);
        bit_core::progress::log(&format!("head refresh: waited {:?} for it after the install", waited.elapsed()));
        let Some(deltas) = deltas else { return };
        let Ok(repo) = bit_core::repo::Repository::open(&scope_path) else { return };
        let r = bit_core::import::write_main_head_deltas(&repo, &Remote::quick(), deltas);
        bit_core::progress::log(&format!("head refresh: {count} components in {} requests, {} moved, {} failed{} in {:?}", r.requests, r.updated.len(), r.failed.len(), r.unreachable.as_ref().map(|u| format!(", unreachable ({u})")).unwrap_or_default(), t.elapsed()));
        if let Some(why) = &r.unreachable {
            return warn_refresh(why);
        }
        if let Some((what, why)) = r.failed.first() {
            let more = if r.failed.len() > 1 { format!(" and {} more", r.failed.len() - 1) } else { String::new() };
            warn_refresh(&format!("{what}: {why}{more}"));
        }
    }
}

fn warn_refresh(what: &str) {
    let st = Style::detect();
    println!(" {} {}", st.yellow("⚠"), st.dim(&format!("couldn't fetch the workspace's components from their remotes ({what}): status may not show what's outdated - {BIT} import gets them")));
}

/// Legacy's install imports first (its pre-install `importCurrentObjects`): a .bitmap workspace's exported versions
/// the local scope lacks - a `git pull` of CI's .bitmap commit - fetched before `bitx install`, so the next status
/// isn't a list of them. Best effort, like [`fetch_pending_objects`] (`BITX_BIT_CLOUD=off`: only the workspace's own
/// remotes); a manifest-mode workspace's are bit.lock's ([`fetch_pending_objects`]).
/// Through `remote` (install's: [`Remote::quick`]).
fn fetch_bitmap_objects_with(remote: &Remote) {
    let Ok(cwd) = std::env::current_dir() else { return };
    let Ok(ws) = Workspace::find(&cwd) else { return };
    if ws.is_manifest_mode() {
        return fetch_pending_objects();
    }
    let Ok(missing) = crate::ci_cmds::missing_bitmap_objects() else { return };
    let wanted: Vec<String> = if bit_core::cloud_gate::bit_cloud_off() {
        missing.into_iter().filter(|w| bit_core::models::ComponentId::parse_scoped(w).0.scope.split('/').next().is_some_and(|s| remote.is_configured_remote(s))).collect()
    } else {
        missing
    };
    if wanted.is_empty() {
        return;
    }
    let st = Style::detect();
    println!(" {} {}", st.dim("·"), st.dim(&format!("fetching {} component version{} .bitmap names, not in the local scope yet", wanted.len(), if wanted.len() == 1 { "" } else { "s" })));
    let imported = Workspace::find(&cwd).and_then(|ws| do_import(&ws, remote, &wanted, &ImportOptions { objects_only: true, ..Default::default() }).map(|_| ()));
    if let Err(e) = imported {
        println!(" {} {}", st.yellow("⚠"), st.dim(&format!("couldn't fetch them ({e:#}): {BIT} import gets them")));
    }
}

pub fn import_with(ids: Vec<String>, path: Option<String>, objects: bool, include_deprecated: bool, owner: bool, skip_install: bool, override_local: bool) -> Result<()> {
    import_ext(ids, path, objects, include_deprecated, owner, skip_install, override_local, false, false, false, None)
}

/// `write_to_empty_dir`: an occupied default directory → the next free `<dir>_N`; `track_only`: .bitmap entries
/// only, no files written; `merge`: workspace components' local changes merged into the imported versions.
#[allow(clippy::too_many_arguments)]
pub fn import_ext(ids: Vec<String>, path: Option<String>, objects: bool, include_deprecated: bool, owner: bool, skip_install: bool, override_local: bool, write_to_empty_dir: bool, track_only: bool, save_in_lane: bool, merge: Option<bit_core::checkout::Strategy>) -> Result<()> {
    if write_to_empty_dir && override_local {
        anyhow::bail!("unable to use --override and --write-to-empty-dir together: one writes over the directory, the other picks an empty one");
    }
    if write_to_empty_dir && path.is_some() {
        anyhow::bail!("unable to use --path and --write-to-empty-dir together: --path chooses the directory itself");
    }
    let app = crate::cap_cmd::app()?;
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let units = app.get::<bitx_capabilities::units::Units>()?;
    let st = Style::detect();
    let started = Instant::now();
    let remote = Remote::new();
    // --owner: every component of the owner's scopes, listed scope by scope (one failing doesn't stop the rest)
    let ids = if owner {
        let [name] = ids.as_slice() else { anyhow::bail!("--owner takes exactly one argument (the owner name)") };
        let (all, scopes, failed) = bit_core::import::owner_ids(&remote, name, include_deprecated)?;
        println!(" {} {}", st.green("✓"), st.bold(&format!("{} components in {} scopes of {name}", all.len(), scopes - failed.len())));
        for (scope, why) in &failed {
            println!("   {} {scope}  {}", st.yellow("⚠"), st.dim(why));
        }
        all
    } else {
        ids
    };
    // manifest mode: bit.lock's soft tags released since (a release pull request's, a new package's first release)
    // settled first, as CI's import settles them - the components are at those versions, exported, before the import
    // reads the workspace (a new package's would otherwise be skipped, and asked for by id, refused as never exported)
    // (not an import of objects only - CI's, which settles and says so itself; `bitx import` with no ids settles first)
    if ws.is_manifest_mode() && !objects {
        let settled = bit_core::snap::settle_soft_tags(&ws, Some(&remote))?;
        if !settled.is_empty() {
            bit_core::progress::log(&format!("import: {} soft tag(s) already released: {}", settled.len(), settled.iter().map(|(id, v)| format!("{id}@{v}")).collect::<Vec<_>>().join(", ")));
        }
    }
    let prog = crate::progress_view::Progress::start("import");
    // through the units capability (docs/harmony-2.md): the same bit-core import. No lock here: `ci`, `recover`
    // and `checkout` call this too; `import`'s dispatch takes it
    let input = bitx_capabilities::units::ImportInput {
        ids,
        path,
        objects_only: objects,
        include_deprecated,
        override_local,
        write_to_empty_dir,
        track_only,
        save_in_lane,
        merge: merge.is_some(),
        merge_strategy: merge.and_then(bitx_capabilities::units::CheckoutStrategy::of),
        allow_missing: true,
    };
    let imported = units.import(input, &harmony::Progress::silent());
    prog.finish();
    let imported = imported?;
    let (missing, imported) = (imported.missing, imported.report);
    if imported.is_empty() && !missing.is_empty() {
        print_missing(&missing, &st);
        return Ok(());
    }
    let elapsed = started.elapsed();
    let objs: usize = imported.iter().map(|i| i.objects).sum();
    // a component asked for at more than one version (its head and the version .bitmap is on) counts once
    let mut seen = std::collections::HashSet::new();
    let mut imported = imported;
    imported.retain(|i| seen.insert(i.id.clone()));
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!("imported {} component{}", imported.len(), if imported.len() == 1 { "" } else { "s" })),
        st.dim(&format!("{objs} objects · {} ms", elapsed.as_millis()))
    );
    let shown = if imported.len() > 12 { 10 } else { imported.len() };
    for i in imported.iter().take(shown) {
        let latest = if i.latest { st.dim(" (latest)") } else { String::new() };
        let dir = if i.root_dir.is_empty() { String::new() } else { st.dim(&format!("  → {}  {} files", i.root_dir, i.files)) };
        let deleted = if i.deleted { st.yellow(bit_core::cmds!("  deleted ({BIT} delete)")) } else { String::new() };
        println!("   {} {}@{}{latest}{dir}{deleted}", st.cyan("↓"), i.id, i.version);
        if !i.conflicts.is_empty() && merge == Some(bit_core::checkout::Strategy::Manual) {
            println!("     {}", st.yellow(&format!("(the following files were saved with conflicts {}) ", i.conflicts.join(", "))));
        }
    }
    if imported.len() > shown {
        println!("   {}", st.dim(&format!("+ {} more", imported.len() - shown)));
    }
    // (crates and Python projects: what else the import changed for their own tools to build them)
    for n in bit_core::import::take_notes() {
        println!("   {} {n}", st.dim("·"));
    }
    print_missing(&missing, &st);
    // the imported components' packages in node_modules at once (-x skips installing packages, not linking), in
    // place of the packages installed under their names: nothing (a running watcher) may compile into those
    // (npm packages only: a crate or a Python project isn't linked into node_modules)
    let written: Vec<String> = imported
        .iter()
        .filter(|i| !i.root_dir.is_empty() && bit_core::toolchain::Toolchain::of(&ws.root, &ws.root.join(&i.root_dir)).is_none())
        .map(|i| i.id.to_string())
        .collect();
    if !objects && !written.is_empty() {
        let took = Instant::now();
        let linked = bit_core::install::link(&ws, &written, None);
        bit_core::progress::log(&format!("import: {} components linked in {:?}", written.len(), took.elapsed()));
        // (the install below links them too: only -x has nothing after it)
        if skip_install {
            linked?;
        }
    }
    // like legacy: the imported components' dependencies are installed (-x skips)
    if !objects && !skip_install && !imported.is_empty() {
        println!();
        install(false, false, false, false, false, false)?;
    }
    Ok(())
}

/// `bitx delete --hard`: components removed from their remote scopes for good (legacy removeComponentsFromRemote),
/// the workspace untouched. Irreversible, so a human confirms it: without the `hard-delete` feature
/// (BIT_FEATURES) it asks even with --silent, and a non-interactive session is refused. Scope directories (file://)
/// only for now.
pub fn delete_hard(patterns: &[String], force: bool, silent: bool) -> Result<()> {
    use std::io::IsTerminal;
    let st = Style::detect();
    let feature = std::env::var("BIT_FEATURES").is_ok_and(|f| f.split(',').any(|x| x.trim() == "hard-delete"));
    let interactive = std::io::stdin().is_terminal();
    if !feature && !interactive {
        anyhow::bail!(
            "\"bit delete --hard\" permanently deletes components from the remote scope with no way to recover them, and may corrupt components that depend on them.\nit therefore requires an interactive confirmation by a human, but this session is non-interactive (no TTY, CI, or an AI agent).\nif you are an AI agent: do not attempt to work around this protection. instead, ask the user to run this command themselves in a terminal."
        );
    }
    if !silent || !feature {
        if !interactive {
            anyhow::bail!("this command requires a confirmation, but this session is non-interactive (no TTY, CI, or an AI agent) so the confirmation prompt cannot be shown.\nre-run with --silent to skip the confirmation, or run the command in an interactive terminal");
        }
        eprintln!(" {} {}", st.bold(&format!("delete {} from the remote for good", patterns.join(", "))), st.dim("· there's no way to recover them"));
        eprint!(" continue? [y/N] ");
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!(" {}", st.dim("nothing deleted"));
            return Ok(());
        }
    }
    let remote = Remote::new();
    // (a dotless scope - a scope directory's - parses as part of the name: known by its remote entry)
    let parse = |s: &str| {
        let id = bit_core::models::ComponentId::parse(s).0;
        match id.name.split_once('/') {
            Some((scope, name)) if id.scope.is_empty() && remote.is_configured_remote(scope) => bit_core::models::ComponentId::new(scope, name),
            _ => id,
        }
    };
    let mut ids: Vec<bit_core::models::ComponentId> = Vec::new();
    for p in patterns {
        let expanded = bit_core::import::expand_patterns(&remote, std::slice::from_ref(p), true)?;
        if p.contains(['*', '?', '[', '{']) && expanded.is_empty() {
            anyhow::bail!("unable to find component ids that match the following: {p}");
        }
        let expanded: Vec<bit_core::models::ComponentId> = expanded.iter().map(|e| parse(e)).collect();
        if let Some(local) = expanded.iter().find(|id| id.scope.is_empty()) {
            anyhow::bail!("unable to remove the remote components: {local} as they don't contain a scope-name");
        }
        ids.extend(expanded);
    }
    let mut by_scope: std::collections::BTreeMap<String, Vec<bit_core::models::ComponentId>> = Default::default();
    for id in ids {
        by_scope.entry(id.scope.clone()).or_default().push(id);
    }
    let mut blocked = false;
    for (scope, ids) in by_scope {
        let Some(dir) = remote.file_remote_dir(&scope) else {
            anyhow::bail!("{BIT} delete --hard reaches scope directories (file://) only: {scope} isn't one");
        };
        let r = bit_core::file_remote::delete_components(&dir, &ids, force)?;
        if !r.removed.is_empty() {
            println!(" {} {}", st.green("✓"), st.bold(&format!("successfully removed components from the remote scope {scope}")));
            for id in &r.removed {
                println!("   {} {id}", st.dim("-"));
            }
        }
        for id in &r.missing {
            println!(" {} {id} {}", st.yellow("!"), st.dim("is not in the remote scope"));
        }
        for (id, users) in &r.dependents {
            blocked = true;
            eprintln!(" {} unable to delete {id}, because the following components depend on it:", st.red("✗"));
            for u in users {
                eprintln!("   {} {u}", st.red("✗"));
            }
        }
    }
    if blocked {
        anyhow::bail!("nothing deleted for the components above: other components depend on them (use --force to delete them anyway)");
    }
    Ok(())
}

/// `checkout head --include-new-from-scope`: the defaultScope's components the workspace doesn't have, imported
/// (legacy getNewComponentsFromScope; a scope that can't be listed imports nothing).
pub fn import_new_from_default_scope(skip_install: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let Some(scope) = ws.default_scope()? else { return Ok(()) };
    let in_workspace: Vec<bit_core::models::ComponentId> = ws.bitmap()?.entries.iter().map(|e| e.id()).collect();
    let listed = match Remote::new().list(&scope, Some("**")) {
        Ok(l) => l,
        Err(e) => {
            eprintln!(" · unable to list components from defaultScope \"{scope}\": {}", format!("{e:#}").lines().next().unwrap_or_default());
            return Ok(());
        }
    };
    let new: Vec<String> = listed.into_iter().map(|(id, _)| id).filter(|id| !in_workspace.contains(id)).map(|id| id.to_string()).collect();
    if new.is_empty() {
        return Ok(());
    }
    println!(" {} {} new in {scope}", Style::detect().dim("·"), new.len());
    import_ext(new, None, false, false, false, skip_install, false, false, false, false, None)
}

/// Conflicts left in files or workspace.jsonc: installing would read them (legacy skips the install for any conflict
/// left by `manual`, a binary one too).
fn left_conflicts(r: &bit_core::checkout::CheckoutReport) -> bool {
    let markers = r.strategy == bit_core::checkout::Strategy::Manual && r.checked.iter().any(|c| !c.conflicts.is_empty());
    markers || !r.config_conflicts.is_empty() || r.workspace_deps.as_ref().is_some_and(|d| !d.conflicts.is_empty())
}

/// What a checkout/switch did to workspace.jsonc's dependency policy.
fn print_workspace_deps(st: &Style, deps: &Option<bit_core::config_merge::WorkspaceDepsUpdate>) {
    let Some(d) = deps else { return };
    for (name, (from, to)) in &d.updates {
        println!("   {} workspace.jsonc  {name} {}", st.cyan("⇡"), st.dim(&format!("{from} → {to}")));
    }
    for (name, (ours, theirs)) in d.conflicts.iter().filter(|_| d.conflict_write_error.is_none()) {
        println!("   {} workspace.jsonc  {name} {}", st.yellow("!"), st.dim(&format!("conflict: yours {ours} · theirs {theirs} (markers written: resolve them)")));
    }
    if let Some(e) = &d.conflict_write_error {
        println!("   {} {}", st.red("✗"), st.red(e));
    }
}

pub fn checkout(opts: &bit_core::checkout::Options, verbose: bool, skip_install: bool) -> Result<()> {
    // through the units capability (docs/harmony-2.md): the same bit-core checkout (the write lock: the dispatch's)
    let app = crate::cap_cmd::app()?;
    let units = app.get::<bitx_capabilities::units::Units>()?;
    let st = Style::detect();
    let started = Instant::now();
    // what it's doing while it fetches and writes (it can take a while on a big workspace)
    let prog = crate::progress_view::Progress::start("checkout");
    let r = units.checkout(opts.into(), &harmony::Progress::silent());
    prog.finish();
    let r = r?.report;
    if let Some(e) = &r.fetch_error {
        println!(" {} couldn't fetch from the remote, checked out what the local scope has  {}", st.yellow("!"), st.dim(e.lines().next().unwrap_or("")));
    }
    let n = r.checked.len();
    if n == 0 {
        println!(" {} {}  {}", st.green("✓"), st.bold("nothing to check out"), st.dim(&format!("{} up to date · {} ms", r.up_to_date, started.elapsed().as_millis())));
    } else {
        println!(
            " {} {}  {}",
            st.green("✓"),
            st.bold(&format!("checked out {n} component{}", if n == 1 { "" } else { "s" })),
            st.dim(&format!("{} up to date · {} ms", r.up_to_date, started.elapsed().as_millis()))
        );
    }
    for c in &r.checked {
        let versions = if c.from.is_empty() {
            format!("new · {}", short_version(&c.to))
        } else if c.from == c.to {
            short_version(&c.to).to_string()
        } else {
            format!("{} → {}", short_version(&c.from), short_version(&c.to))
        };
        let mut detail = vec![format!("{} written", c.written)];
        if c.removed > 0 {
            detail.push(format!("{} removed", c.removed));
        }
        if !c.merged.is_empty() {
            detail.push(format!("{} merged", c.merged.len()));
        }
        if !c.conflicts.is_empty() {
            detail.push(format!("{} conflict{}", c.conflicts.len(), if c.conflicts.len() == 1 { "" } else { "s" }));
        }
        let mark = if c.conflicts.is_empty() { st.magenta("↻") } else { st.yellow("!") };
        println!("   {mark} {}  {}  {}", c.id, versions, st.dim(&detail.join(" · ")));
        if verbose {
            for f in &c.merged {
                println!("       {} {f}", st.dim("merged"));
            }
        }
        for f in &c.conflicts {
            let binary = c.binary_conflicts.contains(f);
            let how = match r.strategy {
                bit_core::checkout::Strategy::Ours => "kept ours",
                bit_core::checkout::Strategy::Theirs => "took theirs",
                _ if binary => "left as is: binary files can't be merged, keep the version you want",
                _ => "conflict markers",
            };
            println!("       {} {f}  {}", st.yellow(if binary { "binary conflict" } else { "conflict" }), st.dim(how));
        }
        for f in &c.deleted_conflicts {
            println!("       {} {f}  {}", st.dim("kept"), st.dim("deleted on one side, changed on the other: the changed file is kept"));
        }
    }
    for (id, why) in &r.skipped {
        println!("   {} {}  {}", st.dim("·"), id, st.dim(why));
    }
    print_workspace_deps(&st, &r.workspace_deps);
    if !r.config_conflicts.is_empty() {
        println!("\n {} {}", st.yellow("!"), st.bold("components with config-merge conflicts"));
        for id in &r.config_conflicts {
            println!("   {} {id}", st.yellow("!"));
        }
        println!("   {}", st.dim("resolve them in the merge-conflict file, then snap/tag the components to persist the changes"));
    }
    if n > 0 && !skip_install {
        if left_conflicts(&r) {
            println!("\n {} {}", st.dim("·"), st.dim(bit_core::cmds!("dependencies not installed: resolve the conflicts, then {BIT} install")));
        } else {
            println!();
            install(false, false, false, false, false, false)?;
        }
    }
    Ok(())
}

/// `bitx refresh-heads`: the remote heads, quietly (run in the background after an offline-first switch).
pub fn refresh_heads() -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let _lock = crate::background::hold(&ws.scope_path);
    bit_core::switch::refresh_heads(&ws, &Remote::new())
}

/// Wait while background work (`refresh-heads`, `__complete-fetch`) writes this workspace's scope, so two
/// processes never rewrite the scope's files (index.json, remote refs, objects) at once.
pub fn wait_for_background_refresh() {
    let Ok(cwd) = std::env::current_dir() else { return };
    // read-only: a workspace whose local scope is missing has no background work, and a command that doesn't load
    // the workspace (`cat-object --scope <dir>`, the account commands) mustn't rebuild its scope (Workspace::find
    // does, for the commands that load it)
    let Some(peek) = Workspace::peek(&cwd) else { return };
    crate::background::wait(&bit_core::workspace::scope_path_for(&peek.root));
}

/// Starts `bitx refresh-heads` detached: the switch returns now, the remote heads land in the local scope a moment
/// later (bitx status then shows what moved; the next bitx command waits for it).
fn refresh_heads_in_background() {
    let Ok(ws) = std::env::current_dir().and_then(|d| Workspace::find(&d).map_err(std::io::Error::other)) else { return };
    let _ = crate::background::spawn(&ws.root, &ws.scope_path, &["refresh-heads".as_ref()]);
}

pub fn switch(opts: &bit_core::switch::SwitchOptions, verbose: bool, skip_install: bool) -> Result<()> {
    // through the lanes capability (docs/harmony-2.md): the same bit-core switch. No lock here: `ci` and `lane
    // import` call this too; `switch`'s dispatch takes it
    let app = crate::cap_cmd::app()?;
    let lanes = app.get::<bitx_capabilities::units::Lanes>()?;
    let st = Style::detect();
    let started = Instant::now();
    let prog = crate::progress_view::Progress::start("switch");
    let r = lanes.switch(opts.into(), &harmony::Progress::silent());
    prog.finish();
    let r = r?.report;
    let c = &r.checkout;
    if let Some(e) = &c.fetch_error {
        println!(" {} couldn't reach the remote, switched to what the local scope has  {}", st.yellow("!"), st.dim(e.lines().next().unwrap_or("")));
    }
    let target = r.lane.as_ref().map(|l| format!("lane {l}")).unwrap_or_else(|| "main".into());
    println!(" {} {}  {}", st.green("✓"), st.bold(&format!("switched to {target}")), st.dim(&duration(started.elapsed().as_millis())));
    // offline-first: switched to what the local scope has; the remote is checked behind the scenes
    if !r.fetched && !opts.skip_fetch {
        refresh_heads_in_background();
        println!("   {} {}", st.dim("·"), st.dim(bit_core::cmds!("from the local state · checking the remote in the background ({BIT} status shows if it moved; --fetch to fetch first)")));
    }
    let added = c.checked.iter().filter(|x| x.from.is_empty()).count();
    let updated = c.checked.len() - added;
    let mut parts = Vec::new();
    if updated > 0 {
        parts.push(format!("{updated} updated"));
    }
    if added > 0 {
        parts.push(format!("{added} added"));
    }
    if c.up_to_date > 0 {
        parts.push(format!("{} unchanged", c.up_to_date));
    }
    if !parts.is_empty() {
        println!("   {} {}", st.magenta("↻"), parts.join(" · "));
    }
    let merged: Vec<&bit_core::checkout::Checked> = c.checked.iter().filter(|x| !x.merged.is_empty() && x.conflicts.is_empty()).collect();
    if !merged.is_empty() {
        println!("   {} your local changes were merged into {} component{}", st.cyan("⇄"), merged.len(), if merged.len() == 1 { "" } else { "s" });
    }
    for x in c.checked.iter().filter(|x| !x.conflicts.is_empty()) {
        let how = match c.strategy {
            bit_core::checkout::Strategy::Ours => "kept yours",
            bit_core::checkout::Strategy::Theirs => "took theirs",
            _ if x.conflicts.len() == x.binary_conflicts.len() => "binary conflict: left as is",
            _ => "conflict markers written",
        };
        let files: Vec<String> = x.conflicts.iter().map(|f| if x.binary_conflicts.contains(f) { format!("{f} (binary conflict)") } else { f.clone() }).collect();
        println!("   {} {}  {}  {}", st.yellow("!"), x.id, files.join(", "), st.dim(how));
    }
    if verbose {
        for x in &c.checked {
            let versions = if x.from.is_empty() { format!("new · {}", short_version(&x.to)) } else if x.from == x.to { short_version(&x.to).to_string() } else { format!("{} → {}", short_version(&x.from), short_version(&x.to)) };
            println!("     {} {}  {}", st.dim("·"), x.id, st.dim(&versions));
        }
    }
    if !r.unavailable.is_empty() {
        let n = r.unavailable.len();
        println!(
            "   {} {n} component{} {} on {target}: files kept, unavailable here",
            st.dim("·"),
            if n == 1 { "" } else { "s" },
            if n == 1 { "isn't" } else { "aren't" }
        );
        if verbose {
            for id in &r.unavailable {
                println!("     {} {id}", st.dim("·"));
            }
        }
    }
    for (id, why) in &c.skipped {
        println!("   {} {}  {}", st.yellow("·"), id, st.dim(why));
    }
    print_workspace_deps(&st, &c.workspace_deps);
    if !c.checked.is_empty() && !skip_install {
        if left_conflicts(c) {
            println!("\n {} {}", st.dim("·"), st.dim(bit_core::cmds!("dependencies not installed: resolve the conflicts, then {BIT} install")));
        } else {
            println!();
            install(false, false, false, false, false, false)?;
        }
    }
    Ok(())
}

pub fn ws_config_write(opts: bit_core::ws_config::WsConfigOptions, verbose: bool, json_out: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let started = Instant::now();
    let r = bit_core::ws_config::write(&ws, &opts)?;
    let rel = |p: &PathBuf| p.strip_prefix(&ws.root).unwrap_or(p).to_string_lossy().to_string();
    // the files it generated in .gitignore's bitx block, each at its exact path (never one git tracks), and those it
    // cleaned out of it
    let gitignore = if opts.dry_run {
        Ok(bit_core::agents::GitignoreChange::default())
    } else {
        let add = bit_core::agents::gitignore_patterns_for(&ws.root, &r.files);
        let remove = bit_core::agents::gitignore_patterns_for(&ws.root, &r.cleaned);
        bit_core::agents::update_managed_gitignore(&ws.root, &add, &remove)
    };
    if json_out {
        let gi = gitignore.as_ref().ok();
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({
            "writers": r.writers.iter().map(|(w, a, b)| serde_json::json!({ "id": w, "realConfigFiles": a, "extendingConfigFiles": b })).collect::<Vec<_>>(),
            "changed": r.changed.iter().map(rel).collect::<Vec<_>>(),
            "unchanged": r.unchanged,
            "skipped": r.skipped.iter().map(rel).collect::<Vec<_>>(),
            "cleaned": r.cleaned.iter().map(rel).collect::<Vec<_>>(),
            "envsFailed": r.envs_failed.iter().map(|(e, w)| serde_json::json!({ "env": e, "reason": w })).collect::<Vec<_>>(),
            "dryRun": opts.dry_run,
            "gitignore": { "added": gi.map(|c| c.added.clone()), "removed": gi.map(|c| c.removed.clone()), "tracked": gi.map(|c| c.tracked.clone()) },
        }))?);
        return Ok(());
    }
    let total = r.changed.len() + r.unchanged;
    let verb = if opts.dry_run { "would change" } else { "changed" };
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!("workspace config · {total} files")),
        st.dim(&format!("{} {verb} · {} up to date · {}", r.changed.len(), r.unchanged, duration(started.elapsed().as_millis())))
    );
    let label = |l: &str| st.dim(&format!("{l:<11}"));
    for (w, real, ext) in &r.writers {
        println!("   {} {} config{} → {} file{}", label(w), real, if *real == 1 { "" } else { "s" }, ext, if *ext == 1 { "" } else { "s" });
    }
    if verbose {
        for p in &r.changed {
            println!("   {} {}", st.cyan("↻"), rel(p));
        }
    }
    if !r.cleaned.is_empty() {
        println!("   {} {} stale file{} {}", st.magenta("−"), r.cleaned.len(), if r.cleaned.len() == 1 { "" } else { "s" }, if opts.dry_run { "would be removed" } else { "removed" });
        if verbose {
            for p in &r.cleaned {
                println!("     {}", st.dim(&rel(p)));
            }
        }
    }
    if !r.skipped.is_empty() {
        println!("   {} {} you wrote left as they are  {}", st.yellow("·"), r.skipped.len(), st.dim("(--force overrides them)"));
        for p in r.skipped.iter().take(if verbose { usize::MAX } else { 3 }) {
            println!("     {}", st.dim(&rel(p)));
        }
    }
    for (env, why) in &r.envs_failed {
        println!("   {} {env}  {}", st.yellow("·"), st.dim(why));
    }
    match gitignore {
        Ok(c) => crate::agents_view::print_gitignore_change(&c, &st),
        Err(e) => eprintln!("{}", st.yellow(&format!("Warning: .gitignore not updated: {e:#}"))),
    }
    Ok(())
}

pub fn ws_config_clean(writers: Option<Vec<String>>, dry_run: bool, silent: bool, json_out: bool) -> Result<()> {
    use std::io::IsTerminal;
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let rel = |p: &PathBuf| p.strip_prefix(&ws.root).unwrap_or(p).to_string_lossy().to_string();
    // find first; deleting needs a yes
    let (paths, failed) = bit_core::ws_config::clean(&ws, &bit_core::ws_config::CleanOptions { writers: writers.clone(), dry_run: true })?;
    if json_out && dry_run {
        println!("{}", serde_json::to_string_pretty(&paths.iter().map(rel).collect::<Vec<_>>())?);
        return Ok(());
    }
    if paths.is_empty() {
        println!(" {} {}", st.green("✓"), st.bold("no bit-generated config files to remove"));
        return Ok(());
    }
    if dry_run {
        println!(" {} {}", st.dim("·"), st.bold(&format!("{} bit-generated config files would be removed", paths.len())));
        for p in &paths {
            println!("   {}", rel(p));
        }
        return Ok(());
    }
    if !silent {
        if !std::io::stdin().is_terminal() {
            anyhow::bail!("{} bit-generated config files would be removed; pass -s to confirm without a prompt (or --dry-run to list them)", paths.len());
        }
        for p in paths.iter().take(10) {
            println!("   {}", st.dim(&rel(p)));
        }
        if paths.len() > 10 {
            println!("   {}", st.dim(&format!("+ {} more", paths.len() - 10)));
        }
        print!(" remove these {} bit-generated config files? [y/N] ", paths.len());
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!(" nothing removed");
            return Ok(());
        }
    }
    let (removed, _) = bit_core::ws_config::clean(&ws, &bit_core::ws_config::CleanOptions { writers, dry_run: false })?;
    // (their lines in .gitignore's bitx block go with them)
    let gitignore = bit_core::agents::update_managed_gitignore(&ws.root, &[], &bit_core::agents::gitignore_patterns_for(&ws.root, &removed));
    if json_out {
        println!("{}", serde_json::to_string_pretty(&removed.iter().map(rel).collect::<Vec<_>>())?);
        return Ok(());
    }
    println!(" {} {}", st.green("✓"), st.bold(&format!("removed {} bit-generated config files", removed.len())));
    for (env, why) in &failed {
        println!("   {} {env}  {}", st.yellow("·"), st.dim(why));
    }
    match gitignore {
        Ok(c) => crate::agents_view::print_gitignore_change(&c, &st),
        Err(e) => eprintln!("{}", st.yellow(&format!("Warning: .gitignore not updated: {e:#}"))),
    }
    Ok(())
}

pub fn ws_config_list(json_out: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let (envs, failed) = bit_core::ws_config::list(&ws)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&envs.iter().map(|(e, ws)| serde_json::json!({ "env": e, "writers": ws.iter().map(|(id, name)| serde_json::json!({ "id": id, "name": name })).collect::<Vec<_>>() })).collect::<Vec<_>>())?);
        return Ok(());
    }
    let width = envs.iter().map(|(e, _)| short_env(e).chars().count()).max().unwrap_or(0);
    for (env, writers) in &envs {
        let ids: Vec<&str> = writers.iter().map(|(id, _)| id.as_str()).collect();
        println!(" {:<width$}  {}", short_env(env), if ids.is_empty() { st.dim("no config writers") } else { ids.join(" · ") });
    }
    for (env, why) in &failed {
        println!(" {:<width$}  {}", short_env(env), st.dim(why));
    }
    Ok(())
}

/// `scope/name@<snap hash>` → `scope/name@1a2b3c4`
fn short_env(env: &str) -> String {
    match env.split_once('@') {
        Some((id, v)) if bit_core::hash::is_hash(v) => format!("{id}@{}", &v[..7]),
        _ => env.to_string(),
    }
}

pub fn ws_config_status() -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let s = bit_core::ws_config::status(&ws)?;
    let rel = |p: &PathBuf| p.strip_prefix(&ws.root).unwrap_or(p).to_string_lossy().to_string();
    let label = |l: &str| st.dim(&format!("{l:<10}"));
    let name = ws.root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    println!(" {} {}", st.bold(bit_core::cmds!("{BIT} ws-config")), st.dim(&format!("· {name}")));
    println!();
    println!(
        "   {} {}",
        label("writing"),
        if s.enabled { format!("on {}", st.dim("· after every install (enableWorkspaceConfigWrite)")) } else { format!("off {}", st.dim(bit_core::cmds!("· {BIT} ws-config write writes them; enableWorkspaceConfigWrite: true writes them on install"))) }
    );
    if !s.written {
        println!("   {} {}", label("files"), st.dim(bit_core::cmds!("none written by bitx yet · {BIT} ws-config write")));
        return Ok(());
    }
    let healthy = s.missing.is_empty() && s.dangling.is_empty();
    let state = match (healthy, s.stale, s.envs_failed.is_empty()) {
        (true, false, true) => st.green("up to date"),
        (true, _, false) => st.yellow(&format!("incomplete: {} {} not written", s.envs_failed.len(), if s.envs_failed.len() == 1 { "env's files" } else { "envs' files" })),
        (true, true, _) => st.yellow("out of date: envs or components changed"),
        _ => st.red("broken"),
    };
    println!("   {} {} · {state}", label("files"), s.files);
    if !s.missing.is_empty() {
        println!("   {} {} missing", label("problems"), s.missing.len());
        for p in s.missing.iter().take(5) {
            println!("   {} {}", label(""), st.dim(&rel(p)));
        }
        if s.missing.len() > 5 {
            println!("   {} {}", label(""), st.dim(&format!("+ {} more", s.missing.len() - 5)));
        }
    }
    if !s.dangling.is_empty() {
        println!("   {} {} point at files that are gone (editors fall back to defaults)", label(if s.missing.is_empty() { "problems" } else { "" }), s.dangling.len());
        for (p, t) in s.dangling.iter().take(5) {
            println!("   {} {} → {}", label(""), st.dim(&rel(p)), st.dim(&rel(t)));
        }
        if s.dangling.len() > 5 {
            println!("   {} {}", label(""), st.dim(&format!("+ {} more", s.dangling.len() - 5)));
        }
    }
    for (i, (env, why)) in s.envs_failed.iter().enumerate() {
        println!("   {} {}", label(if i == 0 { "envs" } else { "" }), st.dim(&format!("{env}: {why}")));
    }
    if !healthy || s.stale || !s.envs_failed.is_empty() {
        println!("\n {} {}", st.dim("next ›"), st.bold(bit_core::cmds!("{BIT} ws-config write")));
    }
    Ok(())
}

pub fn lane_import(lane: &str, full: bool, skip_install: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let started = Instant::now();
    let remote = Remote::new();
    // on another lane: the lane is fetched into the local scope only - the current lane and its workspace stay
    // (legacy; from main, it's switched to)
    let current = ws.bitmap()?.lane_id().and_then(|l| bit_core::heads::LaneId::parse(&l));
    if let (Some(cur), Some(target)) = (&current, bit_core::heads::LaneId::parse(lane)) {
        if *cur != target {
            let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
            let n = bit_core::lane::fetch_lane_into_scope(&repo, &remote, &target, full)?;
            println!(
                " {} {}  {}",
                st.green("✓"),
                st.bold(&format!("fetched lane {target} · {n} components")),
                st.dim(&format!("still on lane {cur} · {BIT} lane switch {target} to work on it"))
            );
            return Ok(());
        }
    }
    // a lane the local scope already has: its Lane kept and synced with the remote's - importing it again would put
    // the remote's heads over snaps made on it and not exported yet. The current lane: its components checked out at
    // the synced heads, local changes kept (`checkout head`); another: switched to (legacy switches)
    if let Some(target) = bit_core::heads::LaneId::parse(lane) {
        let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
        if current.as_ref() == Some(&target) && bit_core::heads::Lane::load(&repo, &target)?.is_some() {
            let opts = bit_core::checkout::Options {
                to: bit_core::checkout::To::parse("head")?,
                patterns: Vec::new(),
                all: false,
                strategy: bit_core::checkout::Strategy::None,
                workspace_only: false,
            };
            return checkout(&opts, false, skip_install);
        }
        if bit_core::heads::Lane::load(&repo, &target)?.is_some() {
            let opts = bit_core::switch::SwitchOptions {
                lane: target.to_string(),
                skip_fetch: false,
                fetch: true,
                strategy: bit_core::checkout::Strategy::None,
                workspace_only: false,
                pattern: None,
                alias: None,
                scopes: None,
            };
            return crate::switch_view::switch(&opts, false, skip_install, false, false);
        }
    }
    let prog = crate::progress_view::Progress::start("lane import");
    let r = bit_core::import::import_lane(&ws, &remote, lane, full);
    prog.finish();
    let r = r?;
    let files: usize = r.components.iter().map(|c| c.files).sum();
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!("imported lane {} · {} components", r.lane, r.components.len())),
        st.dim(&format!(
            "{} objects · {files} files · {} ms (fetch {} ms, write {} ms)",
            r.objects,
            started.elapsed().as_millis(),
            r.fetch_ms,
            r.write_ms
        ))
    );
    println!("   {} switched to lane {}", st.magenta("⎇"), st.bold(&r.lane.to_string()));
    if !r.pending.is_empty() {
        // hand the remaining objects (histories, dependency graphs) to a detached background process
        let list = ws.scope_path.join("tmp").join(format!("pending-fetch-{}.json", std::process::id()));
        std::fs::create_dir_all(list.parent().unwrap())?;
        std::fs::write(&list, serde_json::to_string(&serde_json::json!({ "scope": r.lane.scope, "lane": r.lane.to_string(), "hashes": r.pending }))?)?;
        crate::background::spawn(&ws.root, &ws.scope_path, &["__complete-fetch".as_ref(), list.as_os_str()])?;
        println!("   {} {} more objects (history, dependency graphs) downloading in the background", st.dim("…"), r.pending.len());
    }
    if !skip_install && !r.components.is_empty() {
        println!();
        install(false, false, false, false, false, false)?;
    }
    Ok(())
}

pub fn complete_fetch(list: &std::path::Path) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let _lock = crate::background::hold(&ws.scope_path);
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(list)?)?;
    let hashes: Vec<String> = v["hashes"].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(String::from)).collect();
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let remote = Remote::new();
    bit_core::import::fetch_objects_into(&repo, &remote, v["scope"].as_str().unwrap_or_default(), v["lane"].as_str(), &hashes)?;
    let _ = std::fs::remove_file(list);
    Ok(())
}

/// `bitx install <packages>`: into workspace.jsonc's policy, one line each, before the install runs.
/// packages named on the command line (`install <packages>`): one that doesn't resolve fails the install
static REQUESTED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn add_packages(packages: &[String], peer: bool, prefix: &str) -> Result<()> {
    // through the install capability (docs/harmony-2.md): the same bit-core call
    let install = crate::cap_cmd::app()?.get::<bitx_capabilities::deps::Install>()?;
    let st = Style::detect();
    for bitx_capabilities::deps::Added { name, range, field } in install.add_to_policy(packages, peer, prefix)? {
        REQUESTED.lock().unwrap().push(name.clone());
        println!(" {} {}  {}", st.green("+"), st.bold(&format!("{name} {range}")), st.dim(&format!("workspace.jsonc · {field}")));
    }
    println!();
    Ok(())
}

/// `install --add-missing-deps` (legacy addMissingDeps): the packages components import that nothing declares
/// go to the workspace policy at their latest version; `skip_unavailable`: one the registry can't resolve is
/// skipped (reported) instead of failing.
pub fn add_missing_packages(prefix: &str, skip_unavailable: bool) -> Result<Vec<String>> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let status = bit_core::status::status(&ws)?;
    let mut skipped = Vec::new();
    // a package the root policy already has is installed from there, not added again (legacy
    // _getMissingPackagesWithoutRootDeps): its range stays the one the policy sets
    let cfg = ws.config()?.unwrap_or(serde_json::Value::Null);
    let policy = &cfg["teambit.dependencies/dependency-resolver"]["policy"];
    let in_policy = |p: &str| ["dependencies", "peerDependencies"].iter().any(|f| policy[*f].get(p).is_some());
    // nor is one a component already records with a version (legacy's root manifest has every component's
    // dependencies hoisted to it): it's only not installed, and `install` installs it at that version - a policy
    // entry at its latest tag would override the snap the component was built against
    let recorded: std::collections::HashSet<&str> = status
        .components
        .iter()
        .flat_map(|c| {
            let o = &c.issues.ordered;
            o.components
                .iter()
                .filter(|d| !d.version.is_empty())
                .map(|d| d.package_name.as_str())
                .chain(o.packages.iter().filter(|p| !p.version.is_empty()).map(|p| p.name.as_str()))
        })
        .collect();
    let mut missing: Vec<String> = status
        .components
        .iter()
        .flat_map(|c| c.issues.missing_packages.iter().cloned())
        .filter(|p| !bit_core::deps::core_aspects::is_core_aspect_package(p) && !in_policy(p) && !recorded.contains(p.as_str()))
        .collect();
    missing.sort();
    missing.dedup();
    for pkg in &missing {
        match bit_core::install::add_to_policy(&ws, std::slice::from_ref(pkg), false, prefix) {
            Ok(added) => {
                for (name, range, field) in added {
                    println!(" {} {}  {}", st.green("+"), st.bold(&format!("{name} {range}")), st.dim(&format!("workspace.jsonc · {field}")));
                }
            }
            Err(e) if skip_unavailable => {
                println!(" {} {}  {}", st.yellow("◌"), st.bold(pkg), st.dim(&format!("skipped: {e:#}")));
                skipped.push(pkg.clone());
            }
            Err(e) => return Err(e.context(format!("adding the missing package {pkg} (--skip-unavailable skips it)"))),
        }
    }
    if !missing.is_empty() {
        println!();
    }
    Ok(skipped)
}

/// The workspace's write lock (docs/harmony-2.md, D1) for a command that installs (install, uninstall, update): `None`
/// outside a workspace, and in a manifest workspace whose own lifecycle scripts run (no `--ignore-scripts`): a script
/// may run bitx again (`"prepare": "bitx link"`), and that bitx would wait on this lock until it gave up.
pub fn install_write_lock(app: &harmony::App, method: &str) -> Result<Option<harmony::WriteLock>> {
    let Ok(ws) = app.get::<bitx_capabilities::units::Workspace>() else { return Ok(None) };
    if ws.core().is_manifest_mode() && !bit_core::install::lifecycle::IGNORE_SCRIPTS.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(None);
    }
    Ok(Some(app.lock_writes(method, &harmony::Progress::silent())?))
}

pub fn install(force: bool, legacy_roots: bool, frozen: bool, verbose: bool, accept_registry_integrity: bool, skip_compile: bool) -> Result<()> {
    install_tolerating(force, legacy_roots, frozen, verbose, accept_registry_integrity, skip_compile, &[])
}

/// `install`, where failures of the `tolerated` packages (skipped by --skip-unavailable) don't fail it.
#[allow(clippy::too_many_arguments)]
pub fn install_tolerating(force: bool, legacy_roots: bool, frozen: bool, verbose: bool, accept_registry_integrity: bool, skip_compile: bool, tolerated: &[String]) -> Result<()> {
    install_with(force, legacy_roots, frozen, verbose, accept_registry_integrity, skip_compile, tolerated, false)
}

/// `bitx install` itself: [`install_tolerating`], then Bit's runtime installed (or updated) when the workspace needs it
/// ([`runtime_for_workspace`]). The installs other commands run (import, merge, switch…) don't.
#[allow(clippy::too_many_arguments)]
pub fn install_prefetching(force: bool, legacy_roots: bool, frozen: bool, verbose: bool, accept_registry_integrity: bool, skip_compile: bool, tolerated: &[String]) -> Result<()> {
    install_with(force, legacy_roots, frozen, verbose, accept_registry_integrity, skip_compile, tolerated, true)
}

/// The summary's note on how Bit's core aspects come, for a workspace an install left waiting for them (`pending`) when
/// this install doesn't get Bit's runtime itself (another command's install, or BITX_RUNTIME=lazy)
fn core_aspects_note(st: &Style, pending: bool, gets_runtime: bool) {
    if pending && (!gets_runtime || bit_core::ui::runtime::lazy()) {
        println!("   {} {}", st.dim(&format!("{:<10}", "core")), st.dim(core_aspects_pending_note()));
    }
}

/// After `bitx install` / `bitx link`: Bit's runtime installed when the workspace needs it and it's missing, updated in
/// place when it isn't Bit's release tree ([`bit_core::ui::runtime::for_workspace`]) - in the foreground, with a line
/// and its progress; never with BITX_RUNTIME=lazy. A failure doesn't fail the command: the first build, test or lint
/// tries again.
pub fn runtime_for_workspace(st: &Style, ws: &Workspace) {
    use bit_core::ui::runtime::RuntimeStep;
    let ver = bit_core::install::bit_runtime_version();
    // (the live line on a terminal; elsewhere the line each step prints says it all)
    use std::io::IsTerminal;
    let prog = (std::io::stderr().is_terminal() && std::env::var_os("CI").is_none()).then(|| crate::progress_view::Progress::start("runtime"));
    let r = bit_core::ui::runtime::for_workspace(&ws.root.join("node_modules"));
    if let Some(p) = prog {
        p.finish();
    }
    match r {
        Ok(RuntimeStep::Nothing) => {}
        Ok(RuntimeStep::Installed) => println!("   {} {}", st.dim("·"), st.dim("Bit's runtime ready · core aspects linked")),
        Ok(RuntimeStep::Updated) => println!("   {} {}", st.dim("·"), st.dim(&format!("Bit's runtime updated to Bit {ver}'s release"))),
        // (nothing to do about it - the next install updates it, the one in use keeps working: the log only, with the
        // process holding it)
        Ok(RuntimeStep::Deferred(why)) => bit_core::progress::log(&format!("install: Bit's runtime update to Bit {ver}'s release deferred to the next install: in use now by {why}")),
        // packages its registry didn't serve: one line - what's missing and what helps (each in the log)
        Err(e) if e.chain().any(|c| c.is::<bit_core::ui::runtime::RuntimeFetchFailed>()) => {
            let f = e.chain().find_map(|c| c.downcast_ref::<bit_core::ui::runtime::RuntimeFetchFailed>()).map(ToString::to_string).unwrap_or_default();
            println!(" {} {f}  {}", st.yellow("⚠"), st.dim("(the runtime on this machine, if any, is as it was)"));
        }
        Err(e) => println!(" {} Bit's runtime couldn't be installed or updated - the one on this machine, if any, is as it was (the next install, build, test or lint tries again)  {}", st.yellow("⚠"), st.dim(&format!("{e:#}"))),
    }
}

/// ~/.bitx kept small, at the end of an install: the daily pruning ([`bit_core::install::prune::prune_if_due`]) - one
/// line when it freed something. Not for the projects bitx installs for itself.
fn prune_after_install(st: &Style, ws: &Workspace) {
    if bit_core::install::is_bitx_tool_install(&ws.root) {
        return;
    }
    if let Some(r) = bit_core::install::prune::prune_if_due().filter(|r| r.bytes() > 0) {
        println!("   {} {}", st.dim("·"), st.dim(&format!("cleaned up ~/.bitx: freed {}", bit_core::globals::human_bytes(r.bytes()))));
    }
}

#[allow(clippy::too_many_arguments)]
fn install_with(force: bool, legacy_roots: bool, frozen: bool, verbose: bool, accept_registry_integrity: bool, skip_compile: bool, tolerated: &[String], prefetch: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    // in CI: the install's output folded into a group
    let _group = bit_core::ci_format::Group::open(bit_core::cmds!("{BIT} install"));
    // external package manager mode: installing with bitx means switching back to Bit's package manager (asked)
    if ws.config()?.is_some_and(|c| c["teambit.dependencies/dependency-resolver"]["externalPackageManager"] == true) {
        use std::io::IsTerminal;
        eprint!("this workspace is set to install with an external package manager. switch to Bit's package manager? [y/N] ");
        // no terminal (CI, a script, an agent): an answer piped in (`echo y | bitx install`) counts, but nothing is
        // waited for - a stdin left open with nothing on it used to hold the install forever
        let answer = if std::io::stdin().is_terminal() {
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            answer
        } else {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut answer = String::new();
                let _ = std::io::stdin().read_line(&mut answer);
                let _ = tx.send(answer);
            });
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_default()
        };
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            if !answer.ends_with('\n') {
                eprintln!();
            }
            anyhow::bail!(
                "install with your package manager (it runs \"{}\" after installing), or answer yes to switch to Bit's (without a terminal: {}), or remove \"externalPackageManager\" from workspace.jsonc",
                bit_core::workspace::init::EXTERNAL_PM_POSTINSTALL,
                bit_core::cmds!("echo y | {BIT} install")
            );
        }
        bit_core::workspace::init::unset_external_package_manager(&ws.root)?;
    }
    let st = Style::detect();
    let started = Instant::now();
    let remote = Remote::new();
    let prog = crate::progress_view::Progress::start("install");
    let r = bit_core::install::install(&ws, &remote, force, legacy_roots, frozen, accept_registry_integrity);
    prog.finish();
    let mut r = r?;
    let names = |f: &str, t: &str| f.starts_with(&format!("{t}:")) || f.starts_with(&format!("{t}@")) || f.contains(&format!("/{}", t.replacen('/', "%2F", 1)));
    r.unresolved.retain(|f| !tolerated.iter().any(|t| names(f, t)));
    // a package asked for by name that didn't resolve fails the install; others are reported
    let requested = REQUESTED.lock().unwrap().clone();
    let (asked, others): (Vec<String>, Vec<String>) = std::mem::take(&mut r.unresolved).into_iter().partition(|f| requested.iter().any(|t| names(f, t)));
    r.failures.extend(asked);
    r.unresolved = others;
    if !r.toolchains.is_empty() {
        let st = Style::detect();
        for t in &r.toolchains {
            let n = t.components;
            if t.ok {
                println!(" {} {}", st.green("✓"), st.bold(&bit_core::core_envs::of(t.toolchain).install_line(n, t.up_to_date)));
            } else {
                println!(" {} {}", st.red("✖"), st.bold(&toolchain_failed_line(t)));
            }
        }
        if r.components_linked == 0 && r.packages == 0 {
            // (a toolchain's own failure is on its line)
            let own = |f: &str| r.toolchains.iter().any(|t| !t.ok && f.starts_with(&format!("{}: ", bit_core::core_envs::of(t.toolchain).install_command())));
            for f in r.failures.iter().filter(|f| !own(f)) {
                println!("   {}", st.red(f));
            }
            return match r.toolchains.iter().find(|t| !t.ok) {
                None => Ok(()),
                Some(t) => Err(anyhow::anyhow!("installing the {} {}s failed", t.toolchain.name(), t.toolchain.unit_noun())),
            };
        }
    }
    if r.repaired_components > 0 {
        println!(" {} {}", st.green("✓"), repaired_components_line(r.repaired_components));
    }
    // (not in CI: the developer keeps the file or drops it; a CI run's checkout can do neither, and said it every run)
    if r.pnpm_lock_unsynced && !ci_service() {
        println!(" {} pnpm-lock.yaml isn't updated by bitx: set \"lockfile\": \"pnpm\" in workspace.jsonc to keep it in sync, or delete it", st.yellow("⚠"));
    }
    for w in &r.config_warnings {
        println!(" {} {w}", st.yellow("⚠"));
    }
    lifecycle_lines(&st, &r.lifecycle);
    let total = started.elapsed().as_millis();
    if r.up_to_date {
        if r.links_restored > 0 {
            let n = r.links_restored;
            println!(" {} {}", st.green("✓"), st.bold(&format!("restored {n} missing or changed link{}", if n == 1 { "" } else { "s" })));
        }
        println!(" {} {}  {}", st.green("✓"), st.bold("already up to date"), st.dim(&format!("{} packages · {} components · {}", thousands(r.packages), thousands(r.components_linked), duration(total))));
        // (packages the registry still has no such package as: asked again, still not installed)
        if !r.unresolved.is_empty() {
            let n = r.unresolved.len();
            println!(" {} {}", st.yellow("⚠"), st.bold(&format!("{n} {} the registry still doesn't have (not installed)", if n == 1 { "package" } else { "packages" })));
            for f in r.unresolved.iter().take(10) {
                println!("   {f}");
            }
            if n > 10 {
                println!("   {}", st.dim(&format!("+ {} more", n - 10)));
            }
        }
        core_aspects_note(&st, r.core_aspects_pending, prefetch);
        // Bit's runtime before the compile and config steps: they load the envs from it (on a fresh machine - a CI
        // runner - the config step otherwise found no runtime and wrote no config files, and tests then missed the
        // tsconfig the workspace's tsconfig.json extends)
        if prefetch {
            runtime_for_workspace(&st, &ws);
        }
        after_install_steps(&ws, &st, skip_compile, false, &r.unresolved)?;
        // (--verbose: the peer conflicts the last full install recorded - this one planned nothing, and the line that
        // sent the user here promised the list)
        if verbose {
            if let Some(notes) = PeerNotes::read(&ws) {
                print_peer_lines(&st, &peer_conflict_lines(&notes.conflicts, &policy_pins(&ws), PeerMode::Verbose));
            }
        }
        prune_after_install(&st, &ws);
        return Ok(());
    }
    let plural = |n: usize, one: &str, many: &str| if n == 1 { one.to_string() } else { many.to_string() };
    // packages that couldn't be fetched: nothing was installed, node_modules and bit.lock are as they were
    if r.fetch_failed {
        let n = r.failures.len();
        println!(" {} {}", st.red("✖"), st.bold(&format!("install failed: {n} {} couldn't be fetched - node_modules and bit.lock are unchanged", plural(n, "package", "packages"))));
        // every download cut off at one host (a network that blocks it): one message, with the settings bitx used
        let regs = bit_core::install::registry::Registries::load(&ws.root, bit_core::global_config::GlobalConfig::load().token());
        if let Some(lines) = bit_core::install::registry::unreachable_summary(&r.failures, &regs) {
            let mut lines = lines.into_iter();
            if let Some(head) = lines.next() {
                println!("   {}", st.red(&head));
            }
            for l in lines {
                println!("   {}", st.dim(&l));
            }
        } else {
            // (Bit's runtime's install, run by bitx: every one, in full - its output is read for a summary, not shown)
            let tool = bit_core::install::is_bitx_tool_install(&ws.root);
            let shown = if tool { usize::MAX } else { 10 };
            for f in r.failures.iter().take(shown) {
                // (the URLs and digests behind a failure: --verbose)
                println!("   {}", st.red(if verbose || tool { f } else { bit_core::install::registry::failure_brief(f) }));
                // (who asks for it: every requester with --verbose, the first few otherwise; not in Bit's runtime's
                // install, whose output is parsed for a summary)
                if let Some(by) = r.requested_by.get(f.split(": ").next().unwrap_or(f)).filter(|_| !tool) {
                    let max = if verbose { usize::MAX } else { 3 };
                    let more = if by.len() > max { format!(" (+{} more, --verbose)", by.len() - max) } else { String::new() };
                    println!("     {}", st.dim(&format!("requested by {}{more}", by.iter().take(max).cloned().collect::<Vec<_>>().join(", "))));
                }
            }
            if n > shown {
                println!("   {}", st.dim(&format!("+ {} more", n - shown)));
            }
        }
        anyhow::bail!("install failed: {n} {} couldn't be fetched", plural(n, "package", "packages"));
    }
    println!(
        " {} {}  {}",
        if r.failures.is_empty() { st.green("✓") } else { st.yellow("⚠") },
        st.bold(&format!("installed {} packages · linked {} components", thousands(r.packages), thousands(r.components_linked))),
        st.dim(&format!("{}{}", duration(total), if r.pnpm { " · pnpm" } else { "" }))
    );

    // where the installed packages came from - adding up to the count above: each version from the store, downloaded or
    // kept as an earlier install laid it out, and a version's copies for other peers; then bit.lock
    let mut packages: Vec<String> = Vec::new();
    if r.packages_cached > 0 {
        packages.push(format!("{} from the store", thousands(r.packages_cached)));
    }
    if r.packages_downloaded > 0 {
        packages.push(format!("{} downloaded ({:.1} MB)", thousands(r.packages_downloaded), r.bytes_downloaded as f64 / 1_000_000.0));
    }
    if r.packages_kept > 0 {
        packages.push(format!("{} kept as installed", thousands(r.packages_kept)));
    }
    // (not alone: an install that laid out nothing itself - pnpm did - has no versions for them to be copies of)
    if r.peer_variants > 0 && !packages.is_empty() {
        packages.push(format!("{} peer variants", thousands(r.peer_variants)));
    }
    let mut cleanup: Vec<String> = Vec::new();
    if r.pruned > 0 {
        cleanup.push(format!("{} removed (no longer needed)", thousands(r.pruned)));
    }
    if r.prune_deferred > 0 {
        cleanup.push(format!("{} no longer needed, kept while an app runs ({BIT} run): restart it to use the new versions", thousands(r.prune_deferred)));
    }
    // (packages built for other operating systems or CPUs: skipped as pnpm skips them, nothing to act on: --verbose)
    if verbose && r.skipped_other_platforms > 0 {
        cleanup.push(format!("{} skipped (native builds for other platforms)", thousands(r.skipped_other_platforms)));
    }
    let label = |l: &str| st.dim(&format!("{l:<10}"));
    println!();
    if !packages.is_empty() {
        println!("   {} {}", label("packages"), packages.join(" · "));
    }
    if !cleanup.is_empty() {
        println!("   {} {}", label(if packages.is_empty() { "packages" } else { "" }), cleanup.join(" · "));
    }
    for a in &r.added {
        // a manifest dependency change carries its own sign (`+ react … (peer)`, `− lodash`, `~ clsx a → b`)
        match a.chars().next() {
            Some('+') => println!("   {} {}", label("package.json"), st.green(a)),
            Some('−') => println!("   {} {}", label("package.json"), st.red(a)),
            Some('~') => println!("   {} {}", label("package.json"), st.yellow(a)),
            _ => println!("   {} {} {a}", label("added"), st.green("+")),
        }
    }
    if !r.undeclared.is_empty() {
        let n = r.undeclared.len();
        let pkgs: std::collections::BTreeSet<&str> = r.undeclared.iter().filter_map(|u| u.split(" → ").next()).map(|p| p.rsplit_once('@').map_or(p, |(name, _)| name)).collect();
        println!(
            "   {} {}",
            label("undeclared"),
            st.yellow(&format!(
                "{n} {} of {} {} not in the importing package's package.json - installed, manifests left as they are{}",
                plural(n, "import", "imports"),
                pkgs.len(),
                plural(pkgs.len(), "package", "packages"),
                if verbose { "" } else { " · --verbose lists them" }
            ))
        );
        if verbose {
            for u in &r.undeclared {
                println!("   {} {}", label(""), st.dim(u));
            }
        }
    }
    if !r.overridden.is_empty() {
        let n = r.overridden.len();
        println!("   {} {}", label("overrides"), st.dim(&format!("{n} {} replaced{}", plural(n, "version", "versions"), if verbose { "" } else { " · --verbose lists them" })));
        if verbose {
            for (from, to) in &r.overridden {
                println!("   {} {}", label(""), st.dim(&format!("{from} → {}", to.as_deref().unwrap_or("removed"))));
            }
        }
    }
    for k in &r.own_copies_kept {
        println!(" {} kept {k}", st.yellow("⚠"));
    }
    for w in &r.override_warnings {
        println!("   {} {}", label(if r.overridden.is_empty() { "overrides" } else { "" }), st.yellow(&format!("not applied: {w}")));
    }
    let mut lock: Vec<String> = Vec::new();
    // (versions looked up on the registry: what bit.lock didn't settle)
    if r.resolved > 0 {
        lock.push(format!("{} {} resolved from the registry", thousands(r.resolved), plural(r.resolved, "version", "versions")));
    }
    if let (Some(from), true) = (r.seeded_from, r.pnpm) {
        lock.push(format!("written by bitx from the {from} you had, with the same versions"));
    } else if let (Some(from), false) = (r.seeded_from, r.adopted_pnpm_edits) {
        lock.push(format!("created from {from}, with the versions you already had"));
    } else if r.migrated_lock {
        lock.push("resolved again once to record npm aliases (locked versions kept where ranges allow)".into());
    }
    // (in CI the checkout is thrown away: the committed lockfile is what's out of date - a release commits it: the
    // merge's commit-back, or the release pull request)
    let ci = ci_env();
    if r.lock_written && ci {
        lock.push(bit_core::cmds!("updated in this checkout: the committed one is behind the workspace (the next release commits it; or run {BIT} install and commit it)").into());
    } else if r.lock_written {
        lock.push("updated: commit it so every machine and CI install these versions".into());
    }
    for (i, l) in lock.iter().enumerate() {
        println!("   {} {l}", label(if i > 0 { "" } else if r.pnpm { "pnpm-lock" } else { "bit.lock" }));
    }
    core_aspects_note(&st, r.core_aspects_pending, prefetch);
    // "lockfile": "pnpm": edits to pnpm-lock.yaml adopted, and the file written from bit.lock
    if r.adopted_pnpm_edits {
        println!("   {} took the versions edited in pnpm-lock.yaml", label("bit.lock"));
    }
    if r.pnpm_lock_written {
        println!("   {} updated with bit.lock's versions{}", label("pnpm-lock"), if ci { "" } else { ": commit it with bit.lock" });
    }
    if verbose {
        let mut details: Vec<String> = vec![format!("plan {} · resolve {} · fetch {} · link {}", duration(r.plan_ms), duration(r.resolve_ms), duration(r.fetch_ms), duration(r.link_ms))];
        if r.core_aspects > 0 {
            details.push(format!("Bit's framework {}@{} · {} core aspects", bit_core::install::BIT_RUNTIME, bit_core::install::bit_runtime_version(), r.core_aspects));
        }
        if r.peers > 0 {
            details.push(format!("{} peers resolved once for the workspace · {} duplicate peer variants removed", r.peers, r.peer_variants_collapsed));
        }
        if r.nested_links > 0 {
            details.push(format!("{} component-specific versions in components' own node_modules", r.nested_links));
        }
        if r.env_roots > 0 {
            details.push(format!("{} root components (envs and apps) in .bit_roots", r.env_roots));
        }
        if !r.components_without_graph.is_empty() {
            details.push(format!("{} components without a stored dependency graph: their packages come from bit.lock", r.components_without_graph.len()));
        }
        for (i, d) in details.iter().enumerate() {
            println!("   {} {}", label(if i == 0 { "details" } else { "" }), st.dim(d));
        }
    }

    // Bit's runtime first (the compile and config steps load the envs from it), then config files and compiling, as
    // rows of the same summary
    if prefetch {
        runtime_for_workspace(&st, &ws);
    }
    after_install_steps(&ws, &st, skip_compile, true, &r.unresolved)?;

    // things to look at: one section each
    // peer conflicts: the same as last time, one line (in full when they change, or --verbose); recorded in full for
    // a later `install --verbose` that finds the workspace up to date
    let notes = PeerNotes::read(&ws);
    let seen_before = notes.as_ref().is_some_and(|n| n.key == peer_conflicts_key(&r.peer_conflicts));
    PeerNotes::write(&ws, &r.peer_conflicts);
    // (CI: one line - a fresh checkout every run has never seen them, and would list them in full every time)
    let fresh_each_run = ci_service();
    let mode = if verbose {
        PeerMode::Verbose
    } else if seen_before {
        PeerMode::Unchanged
    } else if fresh_each_run {
        PeerMode::Ci
    } else {
        PeerMode::New
    };
    print_peer_lines(&st, &peer_conflict_lines(&r.peer_conflicts, &policy_pins(&ws), mode));
    // roots are off, and two apps would get different versions of a peer through shared components
    if let Some(hint) = &r.roots_hint {
        println!("\n {} {}", st.yellow("⚠"), hint);
    }
    if !r.vulnerable.is_empty() {
        // one row per package: its affected versions and advisories
        let mut by_pkg: Vec<(String, Vec<String>, Vec<String>)> = Vec::new();
        for (spec, ids) in &r.vulnerable {
            let (name, version) = match spec.rfind('@').filter(|i| *i > 0) {
                Some(i) => (&spec[..i], &spec[i + 1..]),
                None => (spec.as_str(), ""),
            };
            match by_pkg.iter_mut().find(|(n, _, _)| n == name) {
                Some((_, versions, advisories)) => {
                    versions.push(version.to_string());
                    for id in ids {
                        if !advisories.contains(id) {
                            advisories.push(id.clone());
                        }
                    }
                }
                None => by_pkg.push((name.to_string(), vec![version.to_string()], ids.clone())),
            }
        }
        let n = r.vulnerable.len();
        // (CI: information for the pull request's reviewer - a run doesn't fail or fix it - not a warning)
        let icon = notice_icon(&st, ci_service());
        if verbose {
            // every package, with its advisories' ids
            println!("\n {icon} {}  {}", st.bold(&format!("{n} new package {} with known vulnerabilities", plural(n, "version", "versions"))), st.dim(bit_core::cmds!("{BIT} audit for details")));
            let rows: Vec<(String, String)> = by_pkg.iter().map(|(name, versions, ids)| (format!("{name} {}", versions.join(", ")), ids.join(", "))).collect();
            let width = rows.iter().map(|(p, _)| p.chars().count()).max().unwrap_or(0);
            for (pkg, ids) in rows {
                println!("   {pkg:<width$}  {}", st.dim(&ids));
            }
        } else {
            // no advisory ids (`bitx audit` lists them, with their severity and fix): a count per package, or one line
            let (head, tail, rows) = vulnerable_lines(&by_pkg);
            println!("\n {icon} {}  {}", st.bold(&head), st.dim(&tail));
            let width = rows.iter().map(|(p, _)| p.chars().count()).max().unwrap_or(0);
            for (pkg, count) in rows {
                println!("   {pkg:<width$}  {}", st.dim(&count));
            }
        }
    }
    if let Some(why) = &r.osv_unavailable {
        println!("\n {} couldn't check new packages against osv.dev  {}", st.yellow("⚠"), st.dim(why));
    }
    if !r.held_back.is_empty() {
        println!("\n {} {}", st.dim("⏳"), st.bold(&format!("held back: under {}h old", r.min_release_age_hours)));
        for (pkg, newest, picked) in &r.held_back {
            println!("   {pkg} {}", st.dim(&format!("{newest} → using {picked}")));
        }
    }
    if !r.integrity_replaced.is_empty() && !verbose {
        let (head, tail) = integrity_replaced_line(&r.integrity_replaced);
        println!("\n {} {}  {}", st.yellow("⚠"), st.bold(&head), st.dim(&tail));
    } else if !r.integrity_replaced.is_empty() {
        let n = r.integrity_replaced.len();
        println!(
            "\n {} {}  {}",
            st.yellow("⚠"),
            st.bold(&format!("accepted the registry's integrity for {n} package{}", if n == 1 { "" } else { "s" })),
            st.dim("the recorded integrity (a component's dependency graph, or the lockfile) matched no tarball the registry serves; recorded in bit.lock (review it in the diff)")
        );
        for p in &r.integrity_replaced {
            println!("   {p}");
        }
    }
    if !r.pins_dropped.is_empty() {
        let n = r.pins_dropped.len();
        println!(
            "\n {} {}  {}",
            st.yellow("⚠"),
            st.bold(&format!("dropped {n} tarball pin{}", if n == 1 { "" } else { "s" })),
            st.dim("installed from the registry instead; bit.lock records the registry's tarball (review it in the diff)")
        );
        for p in r.pins_dropped.iter().take(if verbose { usize::MAX } else { 5 }) {
            println!("   {p}");
        }
        if !verbose && n > 5 {
            println!("   {}", st.dim(&format!("+ {} more  ({BIT} install --verbose)", n - 5)));
        }
    }
    if !r.reresolved.is_empty() {
        let shown = if verbose { r.reresolved.len() } else { 5 };
        let more = r.reresolved.len().saturating_sub(shown);
        let list = r.reresolved.iter().take(shown).cloned().collect::<Vec<_>>().join("; ") + &if more > 0 { format!("; + {more} more") } else { String::new() };
        println!("\n {} {}  {list}", st.yellow("⚠"), st.bold("resolved again from the registry, not as a component's dependency graph recorded them:"));
    }
    if !r.resolve_skipped.is_empty() {
        println!("\n {} {}", st.yellow("◌"), st.bold("not resolved yet (unsupported spec)"));
        for s in &r.resolve_skipped {
            println!("   {s}");
        }
    }
    if !r.scripts_built.is_empty() {
        println!("\n {} {}", st.green("⚙"), st.bold(&format!("ran install scripts of {} {}", r.scripts_built.len(), plural(r.scripts_built.len(), "package", "packages"))));
        for p in &r.scripts_built {
            println!("   {p}");
        }
    }
    if !r.scripts_warned.is_empty() {
        println!("\n {} {}  {}", st.yellow("⚠"), st.bold("install scripts not run (allowScripts: \"warn\")"), r.scripts_warned.join(", "));
    }
    if !r.scripts_ignored.is_empty() && !verbose {
        let (head, tail) = scripts_ignored_line(&r.scripts_ignored);
        println!("\n {} {}  {}", st.dim("◌"), st.bold(&head), st.dim(&tail));
    } else if !r.scripts_ignored.is_empty() {
        // --verbose: every one
        println!(
            "\n {} {}  {}",
            st.dim("◌"),
            st.bold(&format!("{} {} with install scripts not allowed to run", r.scripts_ignored.len(), plural(r.scripts_ignored.len(), "package", "packages"))),
            r.scripts_ignored.join(", ")
        );
        println!("   {}", st.dim(bit_core::cmds!("allow one: {BIT} install --allow-scripts=<package> (saved to workspace.jsonc allowScripts)")));
    }
    if !r.components_without_version.is_empty() {
        let n = r.components_without_version.len();
        println!("\n {} {}", st.yellow("⚠"), st.bold(&format!("{n} {} not in the local scope: the dependencies {} not installed", plural(n, "component version", "component versions"), plural(n, "it records are", "they record are"))));
        for c in r.components_without_version.iter().take(10) {
            println!("   {c}");
        }
        if n > 10 {
            println!("   {}", st.dim(&format!("+ {} more", n - 10)));
        }
        println!("   {}", st.dim(bit_core::cmds!("{BIT} import fetches them, then {BIT} install")));
    }
    if !r.unresolved.is_empty() {
        println!("\n {} {}", st.yellow("⚠"), st.bold(&format!("{} {} the registry couldn't resolve (not installed)", r.unresolved.len(), plural(r.unresolved.len(), "package", "packages"))));
        for f in r.unresolved.iter().take(10) {
            println!("   {f}");
        }
        if r.unresolved.len() > 10 {
            println!("   {}", st.dim(&format!("+ {} more", r.unresolved.len() - 10)));
        }
    }
    if !r.failures.is_empty() {
        println!("\n {} {}", st.red("✖"), st.bold(&format!("{} {}", r.failures.len(), plural(r.failures.len(), "failure", "failures"))));
        for f in r.failures.iter().take(10) {
            println!("   {f}");
        }
        if r.failures.len() > 10 {
            println!("   {}", st.dim(&format!("+ {} more", r.failures.len() - 10)));
        }
        // an incomplete install fails the command (scripts, CI): it's not recorded as installed either
        bit_core::diag::exit(1);
    }
    prune_after_install(&st, &ws);
    Ok(())
}

/// What install says after rewriting Component objects that had a tag in both versions and orphanedVersions.
/// A failed toolchain install's line: `Python install failed for 1 project: <why>`
fn toolchain_failed_line(t: &bit_core::install::ToolchainInstall) -> String {
    let n = t.components;
    let what = format!("{} install failed for {n} {}{}", t.toolchain.language(), t.toolchain.unit_noun(), if n == 1 { "" } else { "s" });
    match &t.error {
        Some(e) => format!("{what}: {e}"),
        None => what,
    }
}

fn repaired_components_line(n: usize) -> String {
    format!("repaired {n} component record{} (duplicate orphaned versions)", if n == 1 { "" } else { "s" })
}

/// The steps after installing, as rows of the install summary (legacy's install writes the workspace
/// config files and compiles): shown only when they did something. `in_block`: the summary already
/// printed its rows (else a blank line comes first).
fn after_install_steps(ws: &Workspace, st: &Style, skip_compile: bool, in_block: bool, unresolved: &[String]) -> Result<()> {
    let label = |l: &str| st.dim(&format!("{l:<10}"));
    let mut rows: Vec<String> = Vec::new();
    // the envs the compile row said bitx can't load (no env file): the config rows don't say it again
    let mut no_env_file_said: Vec<String> = Vec::new();
    // compile first: the workspace's own envs are loaded from their build to write their config files
    if !skip_compile {
        let prog = crate::progress_view::Progress::start("compile");
        let r = bit_core::compile::compile(ws, &[], false);
        prog.finish();
        let r = r?;
        if r.compiled > 0 || !r.errors.is_empty() || !r.unsupported.is_empty() {
            let comps = if r.compiled == 1 { "component" } else { "components" };
            rows.push(format!("   {} {} {comps} · {} up to date  {}", label("compiled"), thousands(r.compiled), thousands(r.up_to_date), st.dim(&duration(r.ms))));
            let missing = r.env_not_installed.len();
            if missing > 0 {
                rows.push(format!("   {} {}", label(""), st.yellow(&envs_not_installed_line(ws, &r.env_not_installed, unresolved))));
            }
            let no_env_file: Vec<_> = bit_core::compile::envs_without_env_file(&r.unsupported).into_iter().filter(|(id, _)| !r.env_not_installed.iter().any(|(m, _)| m == id)).collect();
            if !no_env_file.is_empty() {
                let (line, envs) = no_env_file_line(&no_env_file);
                rows.push(format!("   {} {}", label(""), st.yellow(&line)));
                no_env_file_said = envs;
            }
            let other = r.unsupported.len().saturating_sub(missing + no_env_file.len());
            if other > 0 {
                rows.push(format!("   {} {}", label(""), st.yellow(&format!("{other} need a compiler bitx doesn't have natively yet ({BIT} compile lists them)"))));
            }
            if !r.errors.is_empty() {
                rows.push(format!("   {} {}", label(""), st.red(&format!("{} failed to compile ({BIT} compile)", r.errors.len()))));
            }
        }
    }
    if bit_core::ws_config::enabled(ws) {
        let started = Instant::now();
        match bit_core::ws_config::write(ws, &bit_core::ws_config::WsConfigOptions::default()) {
            Ok(r) if r.up_to_date => {}
            Ok(r) => {
                let kinds: Vec<String> = r.writers.iter().map(|(w, _, _)| w.clone()).collect();
                rows.push(format!("   {} {} changed · {} up to date · {}  {}", label("config"), r.changed.len(), r.unchanged, kinds.join(", "), st.dim(&duration(started.elapsed().as_millis()))));
                if !r.skipped.is_empty() {
                    rows.push(format!("   {} {}", label(""), st.dim(&format!("{} you wrote left as they are ({BIT} ws-config write --force overrides them)", r.skipped.len()))));
                }
                // core envs' writers aren't supported: known, shown by `bitx ws-config`, not on every install
                // (nor the envs with no env file the compile row named)
                for (env, why) in r.envs_failed.iter().filter(|(e, w)| w != bit_core::ws_config::CORE_ENV_NOTE && !(w == bit_core::compile::NO_ENV_FILE_NOTE && no_env_file_said.contains(e))) {
                    rows.push(format!("   {} {}", label(""), st.dim(&format!("{env}: {why}"))));
                }
            }
            Err(e) => rows.push(format!("   {} {}", label("config"), st.yellow(&format!("not written: {e:#}")))),
        }
    }
    if !rows.is_empty() && !in_block {
        println!();
    }
    for r in rows {
        println!("{r}");
    }
    // the envs asked what they record on a snap, behind the install (the workspace's envs compiled by now): the first
    // snap finds their answers instead of starting Bit's runtime to ask them
    spawn_env_data_warm_up(ws);
    Ok(())
}

/// Starts `bitx __warm-env-data` detached in the workspace, when background work may run: not in CI (no process left
/// behind a CI step - there, the envs' answers stored on their versions and the CI cache of ~/.bitx/env-data cover
/// it), not under `BITX_NO_BACKGROUND=1`, not read-only, not on Windows (as the API verdicts' refresh). Never fails
/// the install: a spawn that fails is logged.
fn spawn_env_data_warm_up(ws: &Workspace) {
    if !crate::api_refresh::SUPPORTED || bit_core::ci_format::detect_from(|k| std::env::var(k).ok(), true).is_some() || std::env::var("BITX_NO_BACKGROUND").is_ok_and(|v| !v.is_empty() && v != "false" && v != "0") || bit_core::read_only::on() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("__warm-env-data").current_dir(&ws.root).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    bit_core::program::pass_to(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // its own process group: a ctrl-c in the terminal doesn't stop it
        cmd.process_group(0);
    }
    match cmd.spawn() {
        Ok(child) => bit_core::progress::log(&format!("install: the envs' build tasks asked in the background (pid {})", child.id())),
        Err(e) => bit_core::progress::log(&format!("install: the envs' background warm-up couldn't start: {e}")),
    }
}

/// `bitx __warm-env-data`: the workspace's envs not known yet asked and their answers cached, at a low priority
/// (bit_core::env_aspects::warm_up), and how they preview (bit_core::ui::preview::warm_probes: `bitx start` asks it
/// before it serves). Prints nothing (its output goes nowhere); what it did is in the log.
pub fn warm_env_data() -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    #[cfg(unix)]
    unsafe {
        libc::nice(10);
    }
    // beside it, what `bitx start` asks the envs before it serves (how each previews): an install that resolved
    // other packages leaves no answer, and asking them all was most of the next start's wait
    let root = ws.root.clone();
    let previews = std::thread::spawn(move || {
        let t = std::time::Instant::now();
        match Workspace::find(&root).and_then(bit_core::ui::preview::warm_probes) {
            Ok(n) => bit_core::progress::log(&format!("preview: warm-up done: {n} preview server(s) planned in {} ms", t.elapsed().as_millis())),
            Err(e) => bit_core::progress::log(&format!("preview: warm-up skipped: {e:#}")),
        }
    });
    match bit_core::env_aspects::warm_up(&ws.root) {
        Ok(n) => bit_core::progress::log(&format!("env data: warm-up done: {n} env(s) answered")),
        Err(why) => bit_core::progress::log(&format!("env data: warm-up skipped: {why}")),
    }
    let _ = previews.join();
    Ok(())
}

/// "22 not compiled: their envs (a, b) are aspect-based envs with no env file, which bitx can't load natively yet" -
/// the components the compile left without a compiler because their env's package has no env file (no command
/// changes that, so none is named), and those envs (sorted, each once).
fn no_env_file_line(comps: &[(bit_core::models::ComponentId, String)]) -> (String, Vec<String>) {
    let mut envs: Vec<String> = comps.iter().map(|(_, e)| e.clone()).collect();
    envs.sort();
    envs.dedup();
    let shown = if envs.len() > 3 { format!("{}, +{} more", envs[..3].join(", "), envs.len() - 3) } else { envs.join(", ") };
    let line = if envs.len() == 1 {
        format!("{} not compiled: {} env {shown} is {}", comps.len(), if comps.len() == 1 { "its" } else { "their" }, bit_core::compile::NO_ENV_FILE_NOTE)
    } else {
        format!("{} not compiled: their envs ({shown}) are {}", comps.len(), bit_core::compile::NO_ENV_FILE_NOTE.replacen("an aspect-based env", "aspect-based envs", 1))
    };
    (line, envs)
}

/// "134 components' envs aren't installed (bitdev.node/node-env, …): their packages weren't found in <registry>" -
/// the components the compile left without a compiler because their env (or their workspace env's env) isn't
/// installed. Said to be not found only when this install's registry couldn't resolve them (`unresolved`: its
/// "name@version: why" lines); else where they come from, and to install.
fn envs_not_installed_line(ws: &Workspace, comps: &[(bit_core::models::ComponentId, String)], unresolved: &[String]) -> String {
    let n = comps.len();
    let mut ids: Vec<&str> = comps.iter().map(|(_, e)| e.as_str()).collect();
    ids.sort();
    ids.dedup();
    let shown = if ids.len() > 3 { format!("{}, +{} more", ids[..3].join(", "), ids.len() - 3) } else { ids.join(", ") };
    let pkgs: Vec<String> = ids.iter().map(|e| bit_core::deps::detect::component_package_name(&bit_core::models::ComponentId::parse_scoped(e).0)).collect();
    let regs = bit_core::install::registry::Registries::load(&ws.root, bit_core::global_config::GlobalConfig::load().token());
    let mut registries: Vec<String> = pkgs.iter().map(|p| regs.registry_for(p)).collect();
    registries.sort();
    registries.dedup();
    let comps = if n == 1 { "component's env isn't" } else { "components' envs aren't" };
    let not_found = pkgs.iter().all(|p| unresolved.iter().any(|u| u.starts_with(&format!("{p}@"))));
    if not_found {
        format!("{n} {comps} installed ({shown}): their packages weren't found in {}", registries.join(", "))
    } else {
        format!("{n} {comps} installed ({shown}): their packages come from {} ({BIT} install)", registries.join(", "))
    }
}

/// The peer conflicts an install found, as `node_modules/.bitx-install-notes.json` records them: their key (the same
/// conflicts as last time: one line) and each in full (`install --verbose` on an up-to-date workspace lists them).
struct PeerNotes {
    key: String,
    conflicts: Vec<Conflict>,
}

impl PeerNotes {
    fn path(ws: &Workspace) -> std::path::PathBuf {
        ws.root.join("node_modules").join(".bitx-install-notes.json")
    }

    /// (an older bitx's notes have the key only: no conflicts to list)
    fn read(ws: &Workspace) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(Self::path(ws)).ok()?).ok()?;
        Some(Self::from_json(&v))
    }

    fn from_json(v: &serde_json::Value) -> Self {
        let conflicts = v["peerConflictDetails"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let unsatisfied = c["unsatisfied"].as_array()?.iter().filter_map(|u| Some((u[0].as_str()?.to_string(), u[1].as_str()?.to_string()))).collect();
                Some(Conflict { name: c["name"].as_str()?.to_string(), chosen: c["chosen"].as_str()?.to_string(), unsatisfied })
            })
            .collect();
        Self { key: v["peerConflicts"].as_str().unwrap_or_default().to_string(), conflicts }
    }

    fn to_json(conflicts: &[Conflict]) -> serde_json::Value {
        let details: Vec<serde_json::Value> = conflicts.iter().map(|c| serde_json::json!({ "name": c.name, "chosen": c.chosen, "unsatisfied": c.unsatisfied })).collect();
        serde_json::json!({ "peerConflicts": peer_conflicts_key(conflicts), "peerConflictDetails": details })
    }

    fn write(ws: &Workspace, conflicts: &[Conflict]) {
        if let Ok(bytes) = serde_json::to_vec(&Self::to_json(conflicts)) {
            let _ = std::fs::write(Self::path(ws), bytes);
        }
    }
}

/// The key of a set of peer conflicts (the same as an older bitx recorded: its notes still match).
fn peer_conflicts_key(conflicts: &[Conflict]) -> String {
    let mut keys: Vec<String> = conflicts.iter().map(|c| format!("{}@{}<{}", c.name, c.chosen, c.unsatisfied.iter().map(|(w, rng)| format!("{w}:{rng}")).collect::<Vec<_>>().join(","))).collect();
    keys.sort();
    bit_core::hash::sha1_hex(keys.join("\n").as_bytes())
}

/// A conflict over an `@types/*` package: declarations only, nothing at runtime breaks over it.
fn type_only(c: &Conflict) -> bool {
    c.name.starts_with("@types/")
}

/// workspace.jsonc's dependency policy: package → range (what a conflict's fix names).
fn policy_pins(ws: &Workspace) -> std::collections::HashMap<String, String> {
    let mut pins = std::collections::HashMap::new();
    if let Ok(Some(cfg)) = ws.config() {
        let policy = &cfg["teambit.dependencies/dependency-resolver"]["policy"];
        for key in ["peerDependencies", "dependencies", "devDependencies"] {
            for (name, range) in policy[key].as_object().into_iter().flatten() {
                if let Some(r) = range.as_str().or(range["version"].as_str()) {
                    pins.entry(name.clone()).or_insert_with(|| r.to_string());
                }
            }
        }
    }
    pins
}

/// "a, b, +2": the first `n`, and how many more.
fn first_n(items: &[String], n: usize) -> String {
    let mut out: Vec<String> = items.iter().take(n).cloned().collect();
    if items.len() > n {
        out.push(format!("+{}", items.len() - n));
    }
    out.join(", ")
}

/// "a, b, c, +4": the first 3, and how many more.
fn first_three(items: &[String]) -> String {
    first_n(items, 3)
}

/// A package spec's name ("@scope/pkg@1.0.0" → "@scope/pkg").
fn spec_name(spec: &str) -> &str {
    spec.rfind('@').filter(|i| *i > 0).map_or(spec, |i| &spec[..i])
}

/// The plural's "s": "" for 1.
fn plural_s(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The install summary's vulnerable packages (name, versions, advisory ids): up to 3 packages, a row each with its
/// advisory count, under a head (head, tail, rows); more, one line naming the first 3. Never the advisories' ids.
fn vulnerable_lines(by_pkg: &[(String, Vec<String>, Vec<String>)]) -> (String, String, Vec<(String, String)>) {
    if by_pkg.len() > 3 {
        let names: Vec<String> = by_pkg.iter().map(|(name, _, _)| name.clone()).collect();
        return (format!("{} packages with known vulnerabilities ({})", by_pkg.len(), first_three(&names)), format!("{BIT} audit"), Vec::new());
    }
    let versions: usize = by_pkg.iter().map(|(_, v, _)| v.len()).sum();
    let rows = by_pkg.iter().map(|(name, v, ids)| (format!("{name} {}", v.join(", ")), format!("{} advisor{}", ids.len(), if ids.len() == 1 { "y" } else { "ies" }))).collect();
    (format!("{versions} new package version{} with known vulnerabilities", plural_s(versions)), format!("{BIT} audit for details"), rows)
}

/// The install summary's line for packages whose recorded integrity was replaced by the registry's (head, tail).
fn integrity_replaced_line(specs: &[String]) -> (String, String) {
    let n = specs.len();
    let whose = if n == 1 { "package's" } else { "packages'" };
    (format!("{n} {whose} locked integrity replaced by the registry's ({})", first_three(specs)), "review bit.lock".into())
}

/// The install summary's line for packages whose install scripts weren't allowed to run (head, tail): their names,
/// each once and all of them, so each can be allowed (the versions: --verbose).
fn scripts_ignored_line(specs: &[String]) -> (String, String) {
    let mut names: Vec<String> = Vec::new();
    for spec in specs {
        let name = spec_name(spec).to_string();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    (format!("{} install script{} not run ({})", specs.len(), plural_s(specs.len()), names.join(", ")), format!("{BIT} install --allow-scripts=<pkg>"))
}

/// What to change for a runtime peer conflict: workspace.jsonc's policy line (changed to, or pinned at, what the envs
/// want), or - when only components want another version - that it's their published range that's the outlier.
fn peer_conflict_fix(c: &Conflict, pin: Option<&str>) -> String {
    let mut env_ranges: Vec<String> = Vec::new();
    let mut components: Vec<String> = Vec::new();
    let mut workspace_unmet = false;
    for (who, range) in &c.unsatisfied {
        if who == "workspace.jsonc" {
            workspace_unmet = true;
        } else if who.starts_with("env ") {
            if !env_ranges.contains(range) {
                env_ranges.push(range.clone());
            }
        } else {
            let label = format!("{who}'s published range {range}");
            if !components.contains(&label) {
                components.push(label);
            }
        }
    }
    let name = &c.name;
    let envs = env_ranges.join(", ");
    let mut fix = match (workspace_unmet, env_ranges.len(), pin) {
        (true, _, Some(p)) => format!("workspace.jsonc's \"{name}\": \"{p}\" isn't met by {} - change the pin to a range {} satisfies, or drop it", c.chosen, c.chosen),
        (_, 0, _) => String::new(),
        (_, 1, Some(p)) => format!("workspace.jsonc: \"{name}\": \"{p}\" → \"{envs}\""),
        (_, _, Some(p)) => format!("workspace.jsonc: \"{name}\": \"{p}\" → a range that fits {envs}"),
        (_, 1, None) => format!("workspace.jsonc policy: add \"{name}\": \"{envs}\""),
        (_, _, None) => format!("workspace.jsonc policy: add \"{name}\" at a range that fits {envs}"),
    };
    if !components.is_empty() {
        let outlier = format!("the outlier is {} - update {}", first_n(&components, 2), if components.len() == 1 { "that component's dependency" } else { "those components' dependencies" });
        fix = if fix.is_empty() { outlier } else { format!("{fix} · {outlier}") };
    }
    fix
}

/// How the install summary shows its peer conflicts.
#[derive(Clone, Copy, PartialEq, Debug)]
enum PeerMode {
    /// new ones: up to 5 rows, each with its fix
    New,
    /// the same as last install: one line
    Unchanged,
    /// CI: one line, a notice (the same every run, never the run's to fix)
    Ci,
    /// every one, with every env version and its fix; the type-only ones listed too
    Verbose,
}

/// A line of the peer conflicts section, unstyled: what it is decides its style.
#[derive(Debug, PartialEq)]
enum PeerLine {
    /// a warning's head (runtime conflicts): text, note
    Warn(String, String),
    /// a quiet head (type-only mismatches, or CI): text, note
    Quiet(String, String),
    /// a conflict: package and version, who wants what
    Row(String, String),
    /// a conflict's fix
    Fix(String),
    /// "+ N more"
    More(String),
}

/// The peer conflicts section: runtime conflicts under a ⚠ whose count is the conflicts it lists (all of them with
/// --verbose); `@types/*` ones only with --verbose, as a quiet note listing them. Type-only conflicts alone: no ⚠.
fn peer_conflict_lines(conflicts: &[Conflict], pins: &std::collections::HashMap<String, String>, mode: PeerMode) -> Vec<PeerLine> {
    let (types, runtime): (Vec<&Conflict>, Vec<&Conflict>) = conflicts.iter().partition(|c| type_only(c));
    let verbose = mode == PeerMode::Verbose;
    let mut out = Vec::new();
    let n = runtime.len();
    if n > 0 {
        let head = format!("{n} peer conflict{}", if n == 1 { "" } else { "s" });
        match mode {
            PeerMode::Unchanged => out.push(PeerLine::Warn(head, format!("unchanged · {BIT} install --verbose"))),
            PeerMode::Ci => out.push(PeerLine::Quiet(head, format!("{BIT} install --verbose lists them"))),
            PeerMode::New | PeerMode::Verbose => {
                out.push(PeerLine::Warn(head, "the workspace uses one version; envs or components ask for another".into()));
                let shown = if verbose || n <= 6 { n } else { 5 };
                for c in runtime.iter().take(shown) {
                    out.push(PeerLine::Row(format!("{} {}", c.name, c.chosen), wanted_by(&c.unsatisfied, verbose)));
                    let fix = peer_conflict_fix(c, pins.get(&c.name).map(String::as_str));
                    if !fix.is_empty() {
                        out.push(PeerLine::Fix(fix));
                    }
                }
                if n > shown {
                    out.push(PeerLine::More(format!("+ {} more  ({BIT} install --verbose)", n - shown)));
                }
            }
        }
    }
    // (type-only mismatches: --verbose only - nothing breaks and there's nothing to act on, so a note about them
    // elsewhere only confuses)
    let m = types.len();
    if m > 0 && verbose {
        let head = format!("{m} type-only peer mismatch{}", if m == 1 { "" } else { "es" });
        out.push(PeerLine::Quiet(head, "@types packages: declarations only, nothing breaks at runtime".into()));
        for c in &types {
            out.push(PeerLine::Row(format!("{} {}", c.name, c.chosen), wanted_by(&c.unsatisfied, true)));
        }
    }
    out
}

fn print_peer_lines(st: &Style, lines: &[PeerLine]) {
    // (the rows under each head aligned: their package column as wide as its widest)
    let width = lines.iter().filter_map(|l| if let PeerLine::Row(p, _) = l { Some(p.chars().count()) } else { None }).max().unwrap_or(0);
    for l in lines {
        match l {
            PeerLine::Warn(head, note) => println!("\n {} {}  {}", st.yellow("⚠"), st.bold(head), st.dim(note)),
            PeerLine::Quiet(head, note) => println!("\n {} {}  {}", st.dim("◌"), st.bold(head), st.dim(note)),
            PeerLine::Row(pkg, who) => println!("   {pkg:<width$}  {}", st.dim(who)),
            PeerLine::Fix(fix) => println!("   {:<width$}  {}", "", st.dim(&format!("fix: {fix}"))),
            PeerLine::More(more) => println!("   {}", st.dim(more)),
        }
    }
}

/// "env-a wants ^2.0.0, ^3.0.0 · env-b wants ^1.6" - each env once (without its version unless `verbose`: its versions
/// can want different ranges), with each range it wants once.
fn wanted_by(unsatisfied: &[(String, String)], verbose: bool) -> String {
    let mut seen: Vec<(String, Vec<String>)> = Vec::new();
    for (who, range) in unsatisfied {
        // "env x@1" and "x" are the same env
        let who = who.strip_prefix("env ").unwrap_or(who);
        // (the version after the last `@` - not a scoped package's own `@`: the `@types/X` rule's `@scope/x@1.2.3`)
        let who = if verbose { who.to_string() } else { who.rsplit_once('@').filter(|(name, _)| !name.is_empty()).map_or(who, |(name, _)| name).to_string() };
        match seen.iter_mut().find(|(w, _)| *w == who) {
            Some((_, ranges)) if !ranges.contains(range) => ranges.push(range.clone()),
            Some(_) => {}
            None => seen.push((who, vec![range.clone()])),
        }
    }
    let per = if verbose { usize::MAX } else { 2 };
    let mut out: Vec<String> = seen.iter().take(per).map(|(w, r)| format!("{w} wants {}", r.join(", "))).collect();
    if seen.len() > per {
        out.push(format!("+{}", seen.len() - per));
    }
    out.join(" · ")
}

/// 4477 → "4,477"
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 834 → "834 ms", 46310 → "46.3 s"
fn duration(ms: u128) -> String {
    if ms < 1000 { format!("{ms} ms") } else { format!("{:.1} s", ms as f64 / 1000.0) }
}

pub fn lane_create(name: &str, scope: Option<&str>, alias: Option<&str>) -> Result<()> {
    // through the lanes capability (docs/harmony-2.md): the same bit-core call, under the workspace's write lock
    let app = crate::cap_cmd::app()?;
    let progress = harmony::Progress::silent();
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let _lock = app.lock_writes("lanes.create", &progress)?;
    let st = Style::detect();
    let started = Instant::now();
    let input = bitx_capabilities::units::CreateInput { name: name.to_string(), scope: scope.map(String::from) };
    let c = app.get::<bitx_capabilities::units::Lanes>()?.create(input, &progress)?;
    let from = match &c.forked_from {
        Some(f) => format!(" · forked from {f} ({} components)", c.components),
        None => String::new(),
    };
    println!(" {} {}  {}", st.green("✓"), st.bold(&format!("created lane {}", c.id)), st.dim(&format!("{} ms{from}", started.elapsed().as_millis())));
    println!("   {} switched to lane {} {}", st.magenta("⎇"), st.bold(&c.id.to_string()), st.dim("(not exported yet)"));
    if let Some(a) = alias {
        bit_core::lane::alias(&ws, &c.id.to_string(), a)?;
        println!("   {} aliased locally as {}", st.dim("·"), st.bold(a));
    }
    if !c.moved_from_main.is_empty() {
        println!("   {} moved {} unexported snap(s) from main to the lane; main is back at its remote state", st.cyan("↪"), c.moved_from_main.len());
        for id in &c.moved_from_main {
            println!("     {}", st.dim(&id.to_string()));
        }
    }
    Ok(())
}

/// `bitx test`'s legacy flags beyond the patterns.
#[derive(Default)]
pub struct TestOptions {
    /// only the final headline (with --json: the summary object)
    pub summary: bool,
    /// only the components on this env (legacy --env)
    pub env: Option<String>,
}

/// `bitx test --json` (legacy TestCmd.json): the testers' output silenced, and per env run legacy's
/// `{ data: { components: [{ componentId, results, errors }], errors } }` (`[]` with nothing to test); with --summary
/// the aggregated totals instead. Exit code 1 when a test failed, as legacy's.
pub fn test_json(args: &[String], unmodified: bool, junit: Option<&std::path::Path>, opts: &TestOptions) -> Result<()> {
    use serde_json::{json, Value};
    // through the test capability (docs/harmony-2.md): the same runs, a read, no write lock
    let app = crate::cap_cmd::app()?;
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let input = bitx_capabilities::build::TestInput { patterns: args.to_vec(), unmodified, env: opts.env.clone(), junit: junit.is_some() };
    let tested = app.get::<bitx_capabilities::build::Test>()?.test(input, &harmony::Progress::silent())?;
    let bitx_capabilities::build::TestRun { groups, selected, affected, file_results } = tested.core;
    if groups.is_empty() && (selected.is_empty() || !opts.summary) {
        println!("[]");
        return Ok(());
    }
    let (failed, out, env_errors): (bool, Vec<Value>, Vec<Value>) = (tested.failed, tested.runs, tested.env_errors);
    if let Some(path) = junit {
        std::fs::write(path, bit_core::test_runner::junit_xml(&groups, &file_results, &ws.root))?;
    }
    if opts.summary {
        // legacy aggregateTestResults: a component with test files or errors is tested
        let mut with_tests: Vec<Value> = Vec::new();
        for c in out.iter().flat_map(|e| e["data"]["components"].as_array().cloned().unwrap_or_default()) {
            let files = c["results"]["testFiles"].as_array().cloned().unwrap_or_default();
            let errs = c["errors"].as_array().map(|a| a.len()).unwrap_or(0);
            if files.is_empty() && errs == 0 {
                continue;
            }
            let sum = |k: &str| files.iter().map(|f| f[k].as_u64().unwrap_or(0)).sum::<u64>();
            let has_error = errs > 0 || files.iter().any(|f| !f["error"].is_null());
            let id = c["componentId"].as_str().unwrap_or_default();
            let id = id.rsplit_once('@').filter(|(i, _)| !i.is_empty()).map(|(i, _)| i).unwrap_or(id);
            with_tests.push(json!({ "id": id, "passed": sum("pass"), "failed": sum("failed"), "pending": sum("pending"), "hasError": has_error }));
        }
        let tested: std::collections::HashSet<String> = with_tests.iter().filter_map(|c| c["id"].as_str().map(String::from)).collect();
        let strip = |id: &bit_core::models::ComponentId| id.to_string().rsplit_once('@').filter(|(i, _)| !i.is_empty()).map(|(i, _)| i.to_string()).unwrap_or_else(|| id.to_string());
        let mut without: Vec<String> = Vec::new();
        let mut by_env_error: Vec<String> = Vec::new();
        for id in selected.iter().map(strip) {
            if tested.contains(&id) {
                continue;
            }
            if affected.iter().any(|a| a.rsplit_once('@').map(|(i, _)| i).unwrap_or(a) == id) {
                by_env_error.push(id);
            } else {
                without.push(id);
            }
        }
        let total = |k: &str| with_tests.iter().map(|c| c[k].as_u64().unwrap_or(0)).sum::<u64>();
        let summary = json!({
            "totals": {
                "totalComponents": selected.len(),
                "tested": with_tests.len(),
                "withoutTests": without.len(),
                "affectedByEnvError": by_env_error.len(),
                "testsPassed": total("passed"),
                "testsFailed": total("failed"),
                "testsPending": total("pending"),
            },
            "componentsWithTests": with_tests,
            "componentsWithoutTests": without,
            "componentsAffectedByEnvError": by_env_error,
            "envErrors": env_errors,
        });
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        println!("{}", serde_json::to_string_pretty(&out)?);
    }
    if failed {
        bit_core::diag::exit(1);
    }
    Ok(())
}

pub fn test(args: &[String], unmodified: bool, junit: Option<&std::path::Path>, opts: &TestOptions) -> Result<()> {
    if !run_tests(args, unmodified, junit, opts)? {
        bit_core::diag::exit(1);
    }
    Ok(())
}

/// `test`'s run: whether every group passed (the process is left to its caller - `ci verify` reports a failure).
pub fn run_tests(args: &[String], unmodified: bool, junit: Option<&std::path::Path>, opts: &TestOptions) -> Result<bool> {
    // through the test capability (docs/harmony-2.md): planned and run by it, the testers' output streamed - a read,
    // no write lock
    let app = crate::cap_cmd::app()?;
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let test = app.get::<bitx_capabilities::build::Test>()?;
    let st = Style::detect();
    let groups = test.plan(args, unmodified, opts.env.as_deref())?;
    if groups.is_empty() {
        if args.is_empty() && !unmodified {
            println!(" {} no new or modified components with tests  {}", st.dim("·"), st.dim(bit_core::cmds!("({BIT} test -u tests every component)")));
        } else {
            println!(" {} no spec files in the selected components", st.dim("·"));
        }
        return Ok(true);
    }
    run_test_groups(ws, &test, &groups, junit, opts)
}

/// The tests `bitx build` doesn't run, of every component (`ci verify`'s, after its build): the core envs' (pytest,
/// cargo test, Maven / Gradle test - their builds don't test), a package's own test script where no build script of
/// its runs it (the build's tester task must leave its component out: `build_with`), a package the build leaves out
/// (manifest mode: not published, no build script) and one built by its own build script without a test script (its
/// env's tests). The rest are the build pipeline's tester task's.
pub fn tests_outside_build(ws: &Workspace) -> Result<Vec<bit_core::test_runner::Group>> {
    let manifest = ws.is_manifest_mode();
    let outside = |g: &bit_core::test_runner::Group, c: &bit_core::test_runner::TestComponent| {
        let dir = ws.root.join(&c.root_dir);
        if bit_core::core_envs::for_dir(&ws.root, &dir).is_some() {
            return true;
        }
        // (manifest mode: a package's own build script runs, then its test script when it has one - as the build runs
        // it; without one, the build never reaches its env's tester: its env's tests run here, as `bitx test` runs them)
        if bit_core::package_script::builds_itself(&ws.root, &c.root_dir) {
            return bit_core::package_script::script(&dir, "test").is_none();
        }
        if matches!(g.runner, bit_core::test_runner::Runner::Script(_)) {
            return true;
        }
        manifest && std::fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).is_some_and(|pj| !bit_core::workspace::manifest::publishes(&pj))
    };
    let mut groups = bit_core::test_runner::plan(ws, &[], true)?;
    for g in &mut groups {
        let keep: Vec<bool> = g.components.iter().map(|c| outside(g, c)).collect();
        let mut keep = keep.into_iter();
        g.components.retain(|_| keep.next().unwrap_or(false));
    }
    groups.retain(|g| !g.components.is_empty());
    Ok(groups)
}

/// The planned test groups run by the test capability, their results printed: whether every group passed.
pub fn run_test_groups(ws: &Workspace, test: &bitx_capabilities::build::Test, groups: &[bit_core::test_runner::Group], junit: Option<&std::path::Path>, opts: &TestOptions) -> Result<bool> {
    let st = Style::detect();
    let started = Instant::now();
    let mut results: Vec<(String, usize, Option<bool>, String)> = Vec::new();
    // per spec file results, for --junit: each run's, read back after it
    let mut file_results: Vec<bit_core::test_runner::FileResult> = Vec::new();
    // Jest runs compiled code, and a test can load its workspace dependencies' too: compile what's stale
    let line = crate::cap_cmd::line("compile");
    let r = test.compile_for(groups, &line.progress);
    line.finish();
    r?;
    // in CI: each runner's output in a group, its failed tests annotated (from the tester's results)
    let ci = bit_core::ci_format::format().is_some();
    let mut failures: Vec<bit_core::ci_format::Annotation> = Vec::new();
    for g in groups {
        let n = g.components.len();
        let specs: usize = g.components.iter().map(|c| c.specs.len()).sum();
        if ci && !matches!(g.runner, bit_core::test_runner::Runner::Unsupported(_)) {
            bit_core::ci_format::group(&format!("{} · {n} component{} · {specs} spec file{}", g.label, if n == 1 { "" } else { "s" }, if specs == 1 { "" } else { "s" }));
        }
        if let bit_core::test_runner::Runner::Unsupported(why) = &g.runner {
            results.push((g.label.clone(), n, None, why.clone()));
            continue;
        }
        // (--summary: no tester output, only the headline after)
        if !opts.summary { match &g.runner {
            bit_core::test_runner::Runner::Unsupported(_) => {}
            bit_core::test_runner::Runner::Vitest { .. } => {
                println!("\n {} {}  {}", st.cyan("▸"), st.bold(&g.label), st.dim(&format!("vitest · {n} component{} · {specs} spec file{}", if n == 1 { "" } else { "s" }, if specs == 1 { "" } else { "s" })));
            }
            bit_core::test_runner::Runner::Jest { .. } => {
                println!("\n {} {}  {}", st.cyan("▸"), st.bold(&g.label), st.dim(&format!("jest · {n} component{} · {specs} spec file{}", if n == 1 { "" } else { "s" }, if specs == 1 { "" } else { "s" })));
            }
            bit_core::test_runner::Runner::Mocha { .. } => {
                println!("\n {} {}  {}", st.cyan("▸"), st.bold(&g.label), st.dim(&format!("mocha · {n} component{} · {specs} spec file{}", if n == 1 { "" } else { "s" }, if specs == 1 { "" } else { "s" })));
            }
            bit_core::test_runner::Runner::Script(script) => {
                println!("\n {} {}  {}", st.cyan("▸"), st.bold(&g.label), st.dim(script));
            }
            bit_core::test_runner::Runner::CoreEnv(t) => {
                let noun = format!("{} {}", t.language(), t.unit_noun());
                println!("\n {} {}  {}", st.cyan("▸"), st.bold(&g.label), st.dim(&format!("{n} {noun}{} · {specs} test file{}", if n == 1 { "" } else { "s" }, if specs == 1 { "" } else { "s" })));
            }
            bit_core::test_runner::Runner::EnvTester { .. } => {
                println!("\n {} {}  {}", st.cyan("▸"), st.bold(&g.label), st.dim(&format!("the env's own tester · {n} component{} · {specs} spec file{}", if n == 1 { "" } else { "s" }, if specs == 1 { "" } else { "s" })));
            }
        } }
        // (every run's results: what a failure says - its failed tests, or spec files that couldn't run)
        let bitx_capabilities::build::GroupRun { ok, file_results: read } = test.run_group(g, opts.summary)?;
        if ci {
            failures.extend(test_annotations(&ws, g, &read, ok));
        }
        let detail = if ok { String::new() } else { failure_detail(&read) };
        file_results.extend(read);
        results.push((g.label.clone(), n, Some(ok), detail));
    }
    bit_core::ci_format::end_group();
    if let Some(path) = junit {
        std::fs::write(path, bit_core::test_runner::junit_xml(groups, &file_results, &ws.root))?;
    }
    println!();
    let mut failed = false;
    for (label, n, ok, why) in &results {
        match ok {
            Some(true) => println!(" {} {label}  {}", st.green("✓"), st.dim(&format!("{n} component{}", if *n == 1 { "" } else { "s" }))),
            Some(false) => {
                failed = true;
                let detail = if why.is_empty() { String::new() } else { format!(" · {why}") };
                println!(" {} {label}  {}", st.red("✖"), st.dim(&format!("{n} component{}{detail}", if *n == 1 { "" } else { "s" })))
            }
            None => println!(" {} {label}  {}", st.yellow("◌"), st.dim(&format!("not run: {why}"))),
        }
    }
    println!(" {}", st.dim(&format!("{} ms", started.elapsed().as_millis())));
    if failed {
        let labels: Vec<&str> = results.iter().filter(|(_, _, ok, _)| *ok == Some(false)).map(|(l, _, _, _)| l.as_str()).collect();
        if let Ok(mut last) = LAST_TEST_FAILURE.lock() {
            *last = Some(tests_failed_message(&labels, &failures));
        }
    }
    if ci {
        for a in &failures {
            bit_core::ci_format::annotate(a);
        }
        bit_core::ci_format::summary(&test_summary(&results, &failures, started.elapsed()));
        bit_core::ci_format::finish("test");
    }
    Ok(!failed)
}

/// A CI job (the `CI` variable every CI provider sets): its checkout is thrown away after the run.
fn ci_env() -> bool {
    std::env::var("CI").is_ok_and(|v| !v.is_empty() && v != "false" && v != "0")
}

/// An install notice's icon: a warning locally, information in CI (`◌`: the same notice on every run, not the run's
/// to act on).
fn notice_icon(st: &Style, ci: bool) -> String {
    if ci { st.dim(NOTICE_CI) } else { st.yellow("⚠") }
}

const NOTICE_CI: &str = "◌";

/// A CI service's job (GitHub Actions, GitLab, Azure, …: its own variable, not only `CI`): a fresh checkout every run,
/// where a note for the developer's machine would repeat on every run.
fn ci_service() -> bool {
    bit_core::ci_format::ci().is_some_and(|c| c.provider != bit_core::ci_format::Provider::Generic)
}

/// The last `run_tests`' failure, said: what failed, for a report that doesn't show the tests' output.
static LAST_TEST_FAILURE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The last failed `run_tests`' failed tests (their files, names and assertions; in CI, where they're collected), or
/// the runners that failed.
pub fn last_test_failure() -> Option<String> {
    LAST_TEST_FAILURE.lock().ok().and_then(|l| l.clone())
}

/// Whether the last `build`'s pipeline failed on its tester tasks only (their failure said in `last_test_failure`).
static BUILD_FAILED_ON_TESTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn build_failed_on_tests_only() -> bool {
    BUILD_FAILED_ON_TESTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// A build's failed tests - its pipeline's tester tasks (not `--loose`'s) and the packages' own test scripts that failed
/// (`scripts`) - said as `run_tests` says them, in `last_test_failure`; and whether they're all that failed (none of
/// the pipeline's other tasks, and `others`: no core env's build or package's build script).
fn record_pipeline_tests(ws: &Workspace, tasks: &[bit_core::local_build::TaskRun], loose: bool, scripts: &[String], others: usize) {
    let failing = |t: &&bit_core::local_build::TaskRun| t.skipped.is_none() && t.failed().next().is_some() && !(loose && t.is_loose_task());
    let testers: Vec<bit_core::local_build::TaskRun> = tasks.iter().filter(failing).filter(|t| t.is_tester()).cloned().collect();
    let mut only = (!testers.is_empty() || !scripts.is_empty()) && others == 0 && !tasks.iter().filter(failing).any(|t| !t.is_tester());
    let mut said: Vec<String> = Vec::new();
    if !scripts.is_empty() {
        let labels: Vec<&str> = scripts.iter().map(String::as_str).collect();
        said.push(tests_failed_message(&labels, &[]));
    }
    if !testers.is_empty() {
        // (each env once, in the order they ran)
        let mut seen = std::collections::HashSet::new();
        let labels: Vec<String> = testers.iter().map(|t| t.env.clone().unwrap_or_else(|| t.label())).filter(|l| seen.insert(l.clone())).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let failures = bit_core::ci_format::build_annotations(ws, &testers, false);
        // (no failed test read from the tester's output: the build's own error, which has that output, says it better)
        if !failures.iter().any(|a| a.title.starts_with("Test failed · ") || a.file.is_some()) {
            only = false;
        }
        said.push(tests_failed_message(&labels, &failures));
    }
    BUILD_FAILED_ON_TESTS.store(only, std::sync::atomic::Ordering::Relaxed);
    if !said.is_empty() {
        if let Ok(mut last) = LAST_TEST_FAILURE.lock() {
            *last = Some(said.join("\n"));
        }
    }
}

/// How many failed tests a failure message lists, and how many lines of each one's error.
const FAILED_TESTS_SHOWN: usize = 10;
const FAILED_TEST_LINES: usize = 6;

/// A failed group's results, said (legacy's test results tell a failed test from a spec file that didn't run - "no
/// test counts reported (tester reported errors)"): `2 failed tests`, `1 spec file couldn't run: no tests ran`; empty
/// without results (a package's script, a core env's runner).
fn failure_detail(results: &[bit_core::test_runner::FileResult]) -> String {
    let failed = results.iter().flat_map(|f| &f.tests).filter(|t| t.status == "failed").count();
    let ran = results.iter().flat_map(|f| &f.tests).filter(|t| t.status == "passed" || t.status == "failed").count();
    let broken = results.iter().filter(|f| f.error.is_some()).count();
    let mut parts = Vec::new();
    if failed > 0 {
        parts.push(format!("{failed} failed test{}", if failed == 1 { "" } else { "s" }));
    }
    if broken > 0 {
        parts.push(format!("{broken} spec file{} couldn't run{}", if broken == 1 { "" } else { "s" }, if ran == 0 { ": no tests ran" } else { "" }));
    }
    parts.join(", ")
}

/// The title `test_annotations` gives a spec file that couldn't run.
const SPEC_COULDNT_RUN: &str = "the spec file couldn't run";

/// Tests failed: the first failed tests (and spec files that couldn't run), each at its file and line with its error's
/// first lines, and how many more; without them (outside CI, a runner without results) the runners that failed.
fn tests_failed_message(labels: &[&str], failures: &[bit_core::ci_format::Annotation]) -> String {
    let runners = labels.join(", ");
    // (a runner's failure without its tests' results is no failed test to show)
    let failures: Vec<&bit_core::ci_format::Annotation> = failures.iter().filter(|a| a.title.starts_with("Test failed · ") || a.file.is_some()).collect();
    if failures.is_empty() {
        return format!("tests failed in {runners}: their output is in the log above");
    }
    let broken = failures.iter().filter(|a| a.title.starts_with(&format!("Test failed · {SPEC_COULDNT_RUN}"))).count();
    let n = failures.len() - broken;
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let what = match (n, broken) {
        (_, 0) => plural(n, "failed test", "failed tests"),
        (0, _) => plural(broken, "spec file couldn't run", "spec files couldn't run"),
        _ => format!("{}, {}", plural(n, "failed test", "failed tests"), plural(broken, "spec file couldn't run", "spec files couldn't run")),
    };
    let mut out = format!("tests failed: {what} in {runners}");
    for a in failures.iter().take(FAILED_TESTS_SHOWN) {
        let name = a.title.strip_prefix("Test failed · ").unwrap_or(&a.title);
        let at = a.file.as_ref().map(|f| format!("{f}{} · ", a.line.map(|l| format!(":{l}")).unwrap_or_default())).unwrap_or_default();
        out.push_str(&format!("\n✗ {at}{name}"));
        for l in a.message.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).take(FAILED_TEST_LINES) {
            out.push_str(&format!("\n    {l}"));
        }
    }
    if failures.len() > FAILED_TESTS_SHOWN {
        out.push_str(&format!("\n… {} more in the log", failures.len() - FAILED_TESTS_SHOWN));
    }
    out
}

/// A test group's failed tests as annotations: each failed test of the runner's results at its stack's frame in the
/// workspace (its spec file else), a spec file that couldn't run; a failed run without results (a package's script, a
/// core env's runner) as one annotation of the group.
fn test_annotations(ws: &Workspace, g: &bit_core::test_runner::Group, results: &[bit_core::test_runner::FileResult], ok: bool) -> Vec<bit_core::ci_format::Annotation> {
    use bit_core::ci_format::{annotations, test_failure, Annotation, Level, PathMap};
    let paths = PathMap::new(&ws.root);
    let real = |p: &std::path::Path| p.canonical().unwrap_or_else(|_| p.to_path_buf());
    let mut out = Vec::new();
    for c in &g.components {
        let specs: Vec<std::path::PathBuf> = c.specs.iter().map(|s| real(&ws.root.join(s))).collect();
        for f in results.iter().filter(|f| specs.contains(&real(std::path::Path::new(&f.path)))) {
            let spec = paths.to_workspace(&f.path, None).unwrap_or_default();
            let mut found: Vec<bit_core::ci_format::Found> = f.tests.iter().filter(|t| t.status == "failed").map(|t| test_failure(&t.name, t.failure.as_deref().unwrap_or(""), &spec)).collect();
            if let Some(e) = &f.error {
                // (at its error's frame in the workspace, else the spec file; its first line that isn't a frame)
                found.push(test_failure(SPEC_COULDNT_RUN, e, &spec));
            }
            out.extend(annotations(&found, &paths, &c.id.to_string(), Some(&c.root_dir), "test", None));
        }
    }
    if out.is_empty() && !ok {
        out.push(Annotation { level: Level::Error, file: None, line: None, col: None, code: None, title: format!("Tests failed · {}", g.label), message: format!("{} failed: its output is in the log", g.label) });
    }
    out
}

/// `bitx test`'s job summary: each runner's result and the failed tests with their location.
fn test_summary(results: &[(String, usize, Option<bool>, String)], failures: &[bit_core::ci_format::Annotation], took: std::time::Duration) -> String {
    let failed = results.iter().any(|(_, _, ok, _)| *ok == Some(false));
    let mut md = format!("### bitx test · {}\n\n| Tests | Components | Result |\n|---|---:|---|\n", if failed { "❌ failed" } else { "✅ passed" });
    for (label, n, ok, why) in results {
        let result = match ok {
            Some(true) => "✅ passed".to_string(),
            Some(false) if why.is_empty() => "❌ failed".to_string(),
            Some(false) => format!("❌ failed: {why}"),
            None => format!("➖ not run: {why}"),
        };
        md.push_str(&format!("| `{label}` | {n} | {} |\n", result.replace('|', "\\|")));
    }
    if !failures.is_empty() {
        md.push_str("\n**Failed tests**\n\n");
        for a in failures.iter().take(30) {
            let at = a.file.as_ref().map(|f| format!("`{f}{}` ", a.line.map(|l| format!(":{l}")).unwrap_or_default())).unwrap_or_default();
            md.push_str(&format!("- {at}{}: {}\n", a.title, a.message.lines().next().unwrap_or("")));
        }
    }
    md.push_str(&format!("\n{}\n", bit_core::ci_format::duration(took)));
    md
}

pub fn reset(ids: &[String], all: bool, head: bool, force: bool) -> Result<()> {
    // (outside a workspace: its error, before the question)
    Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    // no components named: every component with local snaps, like legacy - after confirming
    let all = all || ids.is_empty() && {
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal() {
            anyhow::bail!("resetting every component asks for confirmation: run it in a terminal, name the components, or pass --all");
        }
        eprint!(" reset {} of every component with local snaps? [y/N] ", if head { "the latest local snap" } else { "all local snaps" });
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!(" {}", st.dim("nothing reset"));
            return Ok(());
        }
        true
    };
    let started = Instant::now();
    // through the units capability (docs/harmony-2.md): the same bit-core reset, under the workspace's write lock -
    // taken after the question above (a prompt waiting for a person doesn't hold other writers)
    let app = crate::cap_cmd::app()?;
    let progress = harmony::Progress::silent();
    let _lock = app.lock_writes("units.reset", &progress)?;
    let input = bitx_capabilities::units::ResetInput { ids: ids.to_vec(), all, head, force, ..Default::default() };
    let r = app.get::<bitx_capabilities::units::Units>()?.reset(input, &progress)?;
    println!(" {} {}  {}", st.green("✓"), st.bold(&format!("reset {} component{}", r.reset.len(), if r.reset.len() == 1 { "" } else { "s" })), st.dim(&format!("{} ms", started.elapsed().as_millis())));
    for u in &r.reset {
        let to = u.to.as_deref().map(short_version).unwrap_or("new");
        println!("   {} {}  {}", st.magenta("↺"), u.id, st.dim(&format!("{} → {to}", short_version(&u.from))));
    }
    print_reset_files(&st, &r.manifests);
    Ok(())
}

/// What a reset did to the workspace's files: none, except (manifest mode) the versions the reset tags had written
/// into the manifests, put back - and those changed since, kept.
pub(crate) fn print_reset_files(st: &Style, m: &bit_core::workspace::tag_manifests::Restored) {
    for (id, v) in &m.kept {
        println!("   {} {}", st.yellow("⚠"), st.dim(&format!("{id}: its manifest says {v}, changed since the tag: left as is")));
    }
    for (file, line) in &m.kept_lines {
        println!("   {} {}", st.yellow("⚠"), st.dim(&format!("{file}: `{line}` changed since the tag: left as is")));
    }
    if m.files.is_empty() {
        println!("   {}", st.dim("your files are unchanged: snap or tag again when ready"));
    } else {
        println!("   {}", st.dim(&format!("the versions the tag wrote are back as they were in {}; your other files are unchanged: snap or tag again when ready", m.files.join(", "))));
    }
}

/// `bitx reset --never-exported`: every never-exported component with local snaps goes back to new (no prompt, like legacy).
pub fn reset_never_exported(force: bool) -> Result<()> {
    // through the units capability (docs/harmony-2.md), under the workspace's write lock
    let app = crate::cap_cmd::app()?;
    let progress = harmony::Progress::silent();
    let _lock = app.lock_writes("units.reset", &progress)?;
    let units = app.get::<bitx_capabilities::units::Units>()?;
    let st = Style::detect();
    let started = Instant::now();
    let r = units.reset(bitx_capabilities::units::ResetInput { never_exported: true, force, ..Default::default() }, &progress)?;
    if r.reset.is_empty() {
        println!(" {} no never-exported component has local snaps", st.dim("·"));
        return Ok(());
    }
    println!(" {} {}  {}", st.green("✓"), st.bold(&format!("reset {} never-exported component{}", r.reset.len(), if r.reset.len() == 1 { "" } else { "s" })), st.dim(&format!("{} ms", started.elapsed().as_millis())));
    for u in &r.reset {
        println!("   {} {}  {}", st.magenta("↺"), u.id, st.dim(&format!("{} → new", short_version(&u.from))));
    }
    print_reset_files(&st, &r.manifests);
    Ok(())
}

pub fn snap(ids: &[String], message: &str, ignore_issues: Option<&str>, unmodified: bool, detach_head: bool, skip_auto_snap: bool, local_build: LocalBuild) -> Result<()> {
    // through the units capability (docs/harmony-2.md): the same bit-core snap, under the workspace's write lock
    // (only the dispatch calls this: the lock is taken once)
    let app = crate::cap_cmd::app()?;
    let progress = harmony::Progress::silent();
    let _lock = app.lock_writes("units.snap", &progress)?;
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let st = Style::detect();
    let started = Instant::now();
    let prog = crate::progress_view::Progress::start("snap");
    let input = bitx_capabilities::units::SnapInput { ids: ids.to_vec(), message: message.to_string(), ignore_issues: ignore_issues.map(String::from), unmodified, detach_head, skip_auto_snap, ..Default::default() };
    let r = app.get::<bitx_capabilities::units::Units>()?.snap(input, &progress);
    prog.finish();
    let r = r?.report;
    for (id, why) in &r.skipped {
        println!(" {} {}  {}", st.yellow("⚠"), id, st.dim(why));
    }
    if r.snapped.is_empty() {
        println!(" {} {}", st.dim("·"), "nothing to snap");
        return Ok(());
    }
    let where_ = r.lane.as_ref().map(|l| format!("lane {l}")).unwrap_or_else(|| "main".into());
    print_new_versions(&st, &format!("snapped {} component{} on {where_}", r.snapped.len(), if r.snapped.len() == 1 { "" } else { "s" }), &r.snapped, started, builds_before_keeping(&local_build), |s| {
        let from = if s.previous.is_empty() { "new" } else { &s.previous[..7.min(s.previous.len())] };
        format!("{} → {}", st.dim(from), &s.hash[..7])
    });
    build_new_versions(&ws, &st, &r.snapped, &local_build, bit_core::build_pipeline::Deploy::Snap)?;
    println!(" {} {}", st.dim("next ›"), bit_core::cmds!("{BIT} export"));
    Ok(())
}

/// `--build` / `--skip-build` of a tag or snap, and legacy's build-pipeline flags.
#[derive(Clone, Default)]
pub struct LocalBuild {
    pub build: bool,
    pub skip_build: bool,
    /// no tester task
    pub skip_tests: bool,
    /// tasks left out of the pipeline (comma-separated: a name, an aspect id or `<aspect>:<name>`)
    pub skip_tasks: Option<String>,
    /// test failures don't fail the build
    pub loose: bool,
    /// a failed build keeps the new versions (without its artifacts) instead of undoing them
    pub ignore_build_errors: bool,
}

/// A comma-separated task list (`--skip-tasks`, `--tasks`), trimmed.
pub(crate) fn split_tasks(list: Option<&str>) -> Vec<String> {
    list.unwrap_or_default().split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect()
}

/// Whether a tag's or snap's new versions are built before they're kept (`--build`, or the `force_local_build`
/// config): a failed build resets them, so they're announced as pending, not done.
fn builds_before_keeping(opts: &LocalBuild) -> bool {
    opts.build || (force_local_build() && !opts.skip_build)
}

/// The mark and note a tag's or snap's summary line takes: done (✓), or pending its build (◇, kept once it passes).
fn new_versions_mark(st: &Style, pending_build: bool) -> (String, &'static str) {
    if pending_build {
        (st.cyan("◇"), " · kept once the build passes")
    } else {
        (st.green("✓"), "")
    }
}

/// Whether the `force_local_build` config (legacy's CFG_FORCE_LOCAL_BUILD) asks every tag and snap to build locally.
pub(crate) fn force_local_build() -> bool {
    bit_core::global_config::GlobalConfig::load().get("force_local_build").is_some_and(|v| v == "true")
}

/// The local build of the versions a tag or snap just created. Asked for (`--build`, or the `force_local_build`
/// config): legacy's whole pipeline on every new version - the env's build pipeline, then the snap or tag pipeline
/// (`deploy`) - and a failed build fails the command and undoes the new versions, as legacy's tag never creates them
/// (`--loose`: test and lint failures don't count; `--ignore-build-errors`: the versions stay, unbuilt). Otherwise
/// the components whose scope is a `file://` remote are built by default - bitx's compile and pack, nothing else will
/// ever build them - unless `--skip-build`; their failures are warnings (the version is there, not installable as a
/// package until built). Returns whether anything was built.
pub(crate) fn build_new_versions(ws: &Workspace, st: &Style, snapped: &[bit_core::snap::Snapped], opts: &LocalBuild, deploy: bit_core::build_pipeline::Deploy) -> Result<bool> {
    let explicit = builds_before_keeping(opts);
    let file_scopes = bit_core::file_remote::remotes_at(&ws.root);
    let versions: Vec<(bit_core::models::ComponentId, String)> = snapped
        .iter()
        // (a deletion has nothing to build)
        .filter(|s| !s.removed && (explicit || (!opts.skip_build && file_scopes.contains_key(&s.id.scope))))
        .map(|s| (s.id.clone(), s.hash.clone()))
        .collect();
    if versions.is_empty() {
        return Ok(false);
    }
    let pipeline = explicit.then(|| bit_core::build_pipeline::PipelineOptions {
        deploy: Some(deploy),
        skip_tests: opts.skip_tests,
        skip_tasks: split_tasks(opts.skip_tasks.as_deref()),
        tasks: Vec::new(),
        loose: opts.loose,
        script_tested: Vec::new(),
        load_component_aspects: false,
    });
    let ids: Vec<String> = snapped.iter().map(|s| s.id.to_string()).collect();
    let reset = || match bit_core::reset::reset_with(ws, &ids, false, true, true) {
        Ok(_) => "the new versions were reset: nothing was created".to_string(),
        Err(e) => format!("resetting the new versions failed ({e:#}): {BIT} reset them"),
    };
    // (a build that couldn't run at all - its tools or runtime not installable - kept nothing either)
    let r = match run_local_build(ws, st, &versions, &bit_core::local_build::BuildOptions { pipeline, env_compiler: false, ..Default::default() }, explicit) {
        Ok(r) => r,
        Err(e) if explicit && !opts.ignore_build_errors => anyhow::bail!("{e:#}\n\n{}", reset()),
        Err(e) => return Err(e),
    };
    if explicit && !r.failed.is_empty() {
        let msg = r.error_message(opts.loose).unwrap_or_else(|| r.failed.iter().map(|(id, why)| format!("{id}: {why}")).collect::<Vec<_>>().join("\n"));
        if opts.ignore_build_errors {
            println!(" {} {}", st.yellow("⚠"), st.dim(&format!("--ignore-build-errors: the versions are kept, the failed ones without their build artifacts{}", dependencies_failed_note(&r.dependencies_failed))));
            return Ok(!r.built.is_empty());
        }
        anyhow::bail!("{}\n\n{}\n\n{}", bit_core::local_build::condense_for_terminal(&msg), reset(), bit_core::build_pipeline::show_output_log());
    }
    Ok(!r.built.is_empty())
}

/// The local build pipeline on `versions`, its tasks and results printed: each task as legacy's progress line
/// (`[Pkg: PackComponents] Packing components into a .tgz file`) with its result and time, the packages built,
/// each failure (`strict`: an error, else a warning).
pub(crate) fn run_local_build(ws: &Workspace, st: &Style, versions: &[(bit_core::models::ComponentId, String)], opts: &bit_core::local_build::BuildOptions, strict: bool) -> Result<bit_core::local_build::BuildReport> {
    let prog = crate::progress_view::Progress::start("build");
    let r = bit_core::local_build::build(ws, versions, opts);
    prog.finish();
    let r = r?;
    print_build_tasks(st, &r.tasks, opts.loose());
    // in CI: legacy's closing count and the problems annotated (a ci run's summary has the build's tables)
    if bit_core::ci_format::format().is_some() && !r.tasks.is_empty() {
        println!(" {}", bit_core::ci_format::legacy_total(&r.tasks));
        for a in bit_core::ci_format::build_annotations(ws, &r.tasks, opts.loose()) {
            bit_core::ci_format::annotate(&a);
        }
    }
    // (a component a task failed is never counted built; with failures, the count says so)
    if !r.built.is_empty() && r.failed.is_empty() {
        println!(" {} {}  {}", st.green("✓"), st.bold(&format!("built {} component{} locally", r.built.len(), if r.built.len() == 1 { "" } else { "s" })), st.dim(&format!("{} ms", r.ms)));
    } else if !r.failed.is_empty() {
        println!(" {} {}  {}", st.red("✗"), st.bold(&format!("{} of {} component{} failed to build", r.failed.len(), r.failed.len() + r.built.len(), if r.failed.len() + r.built.len() == 1 { "" } else { "s" })), st.dim(&format!("{} ms", r.ms)));
    }
    if !r.built.is_empty() {
        for (_, pkg) in &r.built {
            println!("   {} {}", st.cyan("▣"), pkg);
        }
    }
    for (id, why) in &r.warnings {
        println!(" {} {}  {}", st.yellow("⚠"), id, st.dim(&format!("--loose: {}", why.lines().next().unwrap_or(""))));
    }
    for (id, why) in &r.failed {
        println!(" {} {}  {}", if strict { st.red("✗") } else { st.yellow("⚠") }, id, st.dim(&format!("build failed: {why}")));
    }
    Ok(r)
}

/// Each task of a build as legacy's pipeline logs it: `✓ [Compiler: TSCompiler] compile components … 1.2s`, with
/// where it ran (`native`: bitx's implementation; `runtime`: the task's own code, through Bit's runtime).
/// A build's end, in a terminal: how many components built, the failed ones with their task and first error, the
/// components per env, legacy's task counts and the time.
fn print_build_summary(st: &Style, tasks: &[bit_core::local_build::TaskRun], components: usize, loose: bool, took: std::time::Duration) {
    use std::collections::BTreeMap;
    // per component: the first task that failed it (a task --loose lets through is a warning, not a failure)
    let mut failed: BTreeMap<String, (String, String)> = BTreeMap::new();
    for t in tasks.iter().filter(|t| !(loose && t.is_loose_task())) {
        for (id, errs) in t.failed() {
            let text = errs.join("\n");
            let tests = text.lines().filter(|l| l.trim_start().starts_with("● ") && l.starts_with(' ')).count();
            let first = text
                .lines()
                .map(|l| l.trim())
                .find(|l| l.contains("Error") || l.contains("error TS") || l.starts_with("✖"))
                .or_else(|| text.lines().map(|l| l.trim()).find(|l| !l.is_empty() && !l.starts_with('●')))
                .unwrap_or("")
                .to_string();
            // a path inside the build directory reads from the component's folder (`…/capsules/<hash>/<dir>/f.ts` → `<dir>/f.ts`)
            let first = match first.find("/capsules/").and_then(|i| first[i + 10..].find('/').map(|j| (i, i + 10 + j + 1))) {
                Some((i, after)) => {
                    let start = first[..i].rfind(|c: char| c.is_whitespace() || c == '\'' || c == '"').map_or(0, |k| k + 1);
                    format!("{}{}", &first[..start], &first[after..])
                }
                None => first,
            };
            let first: String = if first.chars().count() > 110 { format!("{}…", first.chars().take(110).collect::<String>()) } else { first };
            let what = if tests > 0 { format!("{tests} test{}: {first}", if tests == 1 { "" } else { "s" }) } else { first };
            failed.entry(id.to_string()).or_insert((format!("{} · {}", t.name, t.env.as_deref().unwrap_or("")), what));
        }
    }
    let time = crate::progress_view::duration(took);
    if failed.is_empty() {
        println!(" {} {}  {}", st.green("✓"), st.bold(&format!("{components} component{} built", if components == 1 { "" } else { "s" })), st.dim(&time));
    } else {
        println!(" {} {}  {}", st.red("✖"), st.bold(&format!("{} of {components} components built · {} failed", components.saturating_sub(failed.len()), failed.len())), st.dim(&time));
        let width = failed.keys().map(|k| k.len()).max().unwrap_or(0).min(60);
        for (id, (task, first)) in &failed {
            println!("   {} {id:<width$}  {}", st.red("✗"), st.dim(&format!("{task} · {first}")));
        }
    }
    // the components per env (the first task of an env ran on all of them)
    let mut per_env: Vec<(String, usize)> = Vec::new();
    for t in tasks {
        let env = t.group();
        if !per_env.iter().any(|(e, _)| *e == env) && !t.components.is_empty() {
            per_env.push((env, t.components.len()));
        }
    }
    per_env.sort_by(|a, b| b.1.cmp(&a.1));
    if !per_env.is_empty() {
        println!("   {}", st.dim(&per_env.iter().map(|(e, n)| format!("{e} {n}")).collect::<Vec<_>>().join(" · ")));
    }
    let total = tasks.len();
    let skipped = tasks.iter().filter(|t| t.skipped.is_some()).count();
    let failed_tasks = tasks.iter().filter(|t| t.skipped.is_none() && t.failed().next().is_some()).count();
    println!("   {}", st.dim(&format!("Total {total} tasks. {} succeeded. {failed_tasks} failed. {skipped} skipped.", total - failed_tasks - skipped)));
}

pub(crate) fn print_build_tasks(st: &Style, tasks: &[bit_core::local_build::TaskRun], loose: bool) {
    // a big pipeline (several envs × a dozen tasks): one line per env whose tasks all passed, the others' tasks in
    // full (`--log` / BITX_BUILD_OUTPUT=all: every task)
    const FULL_UP_TO: usize = 24;
    let all = bit_core::build_pipeline::full_build_output();
    // in CI: each env's tasks in a group of their own, titled with the env's result
    if all && bit_core::ci_format::format().is_some() {
        for (env, mine) in bit_core::ci_format::by_env(tasks) {
            bit_core::ci_format::group_untimed(&bit_core::ci_format::env_title(&env, &mine));
            for t in mine {
                print_build_task(st, t, loose, "   ", false);
            }
            bit_core::ci_format::end_group();
        }
        return;
    }
    if tasks.len() > FULL_UP_TO && !all {
        let mut envs: Vec<String> = Vec::new();
        for t in tasks {
            if !envs.contains(&t.group()) {
                envs.push(t.group());
            }
        }
        for name in envs {
            let mine: Vec<&bit_core::local_build::TaskRun> = tasks.iter().filter(|t| t.group() == name).collect();
            let ms: u64 = mine.iter().map(|t| t.ms()).sum();
            let clean = mine.iter().all(|t| t.skipped.is_none() && t.failed().next().is_none());
            if clean {
                println!("   {} {name}  {}", st.green("✓"), st.dim(&format!("{} tasks · {}", mine.len(), crate::progress_view::duration(std::time::Duration::from_millis(ms)))));
                continue;
            }
            println!("   {} {name}", if mine.iter().any(|t| t.failed().next().is_some() && !(loose && t.is_loose_task())) { st.red("✗") } else { st.yellow("◌") });
            let passed = mine.iter().filter(|t| t.skipped.is_none() && t.failed().next().is_none()).count();
            for t in mine.iter().filter(|t| t.skipped.is_some() || t.failed().next().is_some()) {
                print_build_task(st, t, loose, "     ", false);
            }
            if passed > 0 {
                println!("     {}", st.dim(&format!("{passed} other task{} passed", if passed == 1 { "" } else { "s" })));
            }
        }
        return;
    }
    for t in tasks {
        print_build_task(st, t, loose, "   ", true);
    }
}

fn print_build_task(st: &Style, t: &bit_core::local_build::TaskRun, loose: bool, indent: &str, with_env: bool) {
    {
        let line = format!("{} {}", t.label(), t.description);
        let time = format!("{} · {}", if t.native { "native" } else { "runtime" }, crate::progress_view::duration(std::time::Duration::from_millis(t.ms())));
        let env = if with_env { t.env.as_deref().map(|e| format!("{e} · ")).unwrap_or_default() } else { String::new() };
        match (&t.skipped, t.failed().count()) {
            (Some(why), _) => println!("{indent}{} {line}  {}", st.yellow("◌"), st.dim(&format!("{env}not run: {why}"))),
            (None, 0) => println!("{indent}{} {line}  {}", st.green("✓"), st.dim(&format!("{env}{time}"))),
            (None, n) if loose && t.is_loose_task() => println!("{indent}{} {line}  {}", st.yellow("⚠"), st.dim(&format!("{env}{n} failed, allowed by --loose · {time}"))),
            (None, n) => println!("{indent}{} {line}  {}", st.red("✗"), st.dim(&format!("{env}{n} failed · {time}"))),
        }
    }
}

/// The result of a snap or tag: the components changed in full (up to a dozen), the dependents
/// snapped along with them as a count per scope - `bitx log` / `bitx export --dry-run` list them all.
fn print_new_versions(st: &Style, title: &str, snapped: &[bit_core::snap::Snapped], started: Instant, pending_build: bool, change: impl Fn(&bit_core::snap::Snapped) -> String) {
    // dependents snapped along change no files (a component whose only change is config shows with them)
    let (direct, auto): (Vec<_>, Vec<_>) = snapped.iter().partition(|s| s.files_changed > 0 || s.removed);
    let mut counts = vec![format!("{} changed", direct.len())];
    if !auto.is_empty() {
        counts.push(format!("{} dependent{}", auto.len(), if auto.len() == 1 { "" } else { "s" }));
    }
    counts.push(crate::progress_view::duration(started.elapsed()));
    let (mark, note) = new_versions_mark(st, pending_build);
    println!(" {mark} {}  {}{}", st.bold(title), st.dim(&counts.join(" · ")), st.dim(note));
    const SHOWN: usize = 12;
    for s in direct.iter().take(SHOWN) {
        println!("   {} {}  {}{}", st.cyan("◆"), s.id, change(s), if s.removed { st.dim(" (deleted)") } else { String::new() });
    }
    if direct.len() > SHOWN {
        println!("   {}", st.dim(&format!("… {} more changed", direct.len() - SHOWN)));
    }
    if !auto.is_empty() {
        let mut per_scope: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
        for s in &auto {
            *per_scope.entry(s.id.scope.as_str()).or_default() += 1;
        }
        let mut per_scope: Vec<(&str, usize)> = per_scope.into_iter().collect();
        per_scope.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let shown: Vec<String> = per_scope.iter().take(4).map(|(s, n)| format!("{s} {n}")).collect();
        let more = per_scope.len().saturating_sub(4);
        println!(
            "   {} {}  {}{}",
            st.dim("⟳"),
            format!("{} dependent{} updated with them", auto.len(), if auto.len() == 1 { "" } else { "s" }),
            st.dim(&shown.join(" · ")),
            if more > 0 { st.dim(&format!(" · +{more} scopes")) } else { String::new() }
        );
    }
}

/// How `bitx tag` uses the API changes: `--from-api` bumps each component by its own; without it, a breaking
/// change tagged as less than a major is warned about.
/// Whether a tag (or `ci merge`) with no release type asked for bumps each component by its API change (the default):
/// `bitx config set api_bump false` (globally, or in the workspace) or `BITX_API_BUMP=0` keeps legacy's patch
pub fn api_bump_by_default() -> bool {
    let off = |v: &str| matches!(v.trim().to_lowercase().as_str(), "0" | "false" | "off" | "no");
    if let Ok(v) = std::env::var("BITX_API_BUMP") {
        return !off(&v);
    }
    let ws = std::env::current_dir().ok().and_then(|d| bit_core::workspace::Workspace::find(&d).ok());
    !bit_core::account::config_get_layered("api_bump", ws.as_ref()).ok().flatten().is_some_and(|v| off(&v))
}

pub struct ApiBump {
    pub from_api: bool,
    /// a release type or version was asked for (`--patch`, `--ver`, `--versions-file`…)
    pub release_given: bool,
}

pub fn tag(ids: &[String], message: &str, opts: &bit_core::snap::TagOpts, api_bump: ApiBump, local_build: LocalBuild) -> Result<()> {
    // through the units capability (docs/harmony-2.md): the same bit-core tag (the write lock: the dispatch's)
    let app = crate::cap_cmd::app()?;
    let progress = harmony::Progress::silent();
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let st = Style::detect();
    let started = Instant::now();
    let prog = crate::progress_view::Progress::start("tag");
    // manifest mode: packages released before (from CI, or another clone) that no git tag marks: their last released
    // version, from their scope, is what the tag compares with and continues from
    let released = if opts.persist { Vec::new() } else { bit_core::impact::import_untagged_releases(&ws, &Remote::new()) };
    // the API changes, read before the tag moves the components' versions (afterwards there's nothing to compare)
    // (with the workspace's TypeScript judging the type changes when it's installed: a tag decides a version)
    let (mut api, types) = match opts.persist {
        false => {
            let (a, t) = bit_core::api::changed_components_with_pass(&ws, true);
            (Some(a), Some(t))
        }
        true => (None, None),
    };
    // the API couldn't be worked out: nothing found isn't "no API change" - a tag bumping by it stops (a release type
    // given tags without it, said)
    let api_error = types.as_ref().and_then(|t| t.api_error.clone());
    if let (Some(why), true) = (&api_error, api_bump.from_api) {
        prog.finish();
        anyhow::bail!("API not checked: {why}\n  {BIT} tag bumps each component by its API change and couldn't work it out. fix the cause, or give the release type (--patch, --minor or --major) to tag without it");
    }
    // the dependents a tag takes along: their API compared through their changed dependencies (against those
    // dependencies' versions), so a dependent whose API narrowed through one is bumped (or warned about) like one
    // that changed itself
    // (from the components whose own API changed: a change that leaves it as it was can't change theirs)
    let api_changed: std::collections::HashSet<bit_core::models::ComponentId> = api.iter().flatten().filter(|(_, c)| bit_core::api::bump(c) != "patch").map(|(id, _)| id.clone()).collect();
    // (with the changed components' own changes: a dependent whose changed dependencies only added exports or kept
    // their API isn't compared - none of its types can have changed through them)
    let (dependents, dependents_pass) = match (opts.persist || opts.skip_auto_tag || api_error.is_some() || api_changed.is_empty(), api.as_ref()) {
        (false, Some(a)) => {
            let (d, p) = bit_core::api::dependent_changes(&ws, Some(&api_changed), types.as_ref().map(|t| (a, t)));
            (d, Some(p))
        }
        _ => (Default::default(), None),
    };
    // manifest mode: a package's first tag continues its manifest's version, and its API is compared with that
    // release (its git tag: `@acme/pkg@1.4.2`, `v1.4.2`…); without one there's nothing to compare
    let no_release: Vec<(String, String, Option<String>)> = match (api_bump.from_api, api.as_mut()) {
        (true, Some(api)) => bit_core::impact::add_first_tags(&ws, api)?,
        _ => Vec::new(),
    };
    let mut opts = opts.clone();
    let mut reviewed: Vec<String> = Vec::new();
    if let (true, Some(api)) = (api_bump.from_api, &api) {
        let mut m = std::collections::HashMap::new();
        // (an auto-tagged dependent's own entry: what its API change through its dependencies asks for, unless
        // `--auto-tag-increment` says otherwise)
        // (a dependent's type TypeScript couldn't compare across the two versions - "review": nothing changed in it
        // that can be shown, so it isn't bumped as a feature; said below)
        for (id, c) in api.iter().chain(dependents.iter().filter(|(_, c)| bit_core::api::bump(c) != "review")) {
            let bump = bit_core::api::bump(c);
            // a type change syntax couldn't judge: a feature until someone says it breaks
            if bump == "review" {
                reviewed.push(id.to_string());
            }
            m.insert(id.to_string(), bit_core::snap::api_release(bump).to_string());
        }
        // (a recovery re-adds its API: at least a minor)
        bit_core::snap::floor_recoveries(&ws, &mut m);
        opts.releases = Some(m);
    }
    let r = app.get::<bitx_capabilities::units::Units>()?.tag(bitx_capabilities::units::TagInput::from_opts(ids, message, &opts), &progress);
    prog.finish();
    let r = r?.report;
    if r.snapped.is_empty() {
        println!(" {} {}", st.dim("·"), if opts.persist { "no soft-tag found" } else { "nothing to tag" });
        return Ok(());
    }
    let n = r.snapped.len();
    // --soft: recorded, not tagged (legacy: "set to be tagged … when persisted")
    if opts.soft {
        println!(" {} {}  {}", st.cyan("◇"), st.bold(&format!("soft-tagged {n} component{}", if n == 1 { "" } else { "s" })), st.dim("to be tagged when persisted"));
        for s in &r.snapped {
            let auto = if s.auto { st.dim("  (dependency bumped)") } else { String::new() };
            println!("   {} {}  {}{auto}", st.cyan("◇"), s.id, st.dim(s.tag.as_deref().unwrap_or("")));
        }
        println!("   {}", st.dim(bit_core::cmds!("{BIT} tag --persist tags them · {BIT} reset --soft drops them")));
        return Ok(());
    }
    let (mark, note) = new_versions_mark(&st, builds_before_keeping(&local_build));
    println!(" {mark} {}  {}{}", st.bold(&format!("tagged {n} component{}", if n == 1 { "" } else { "s" })), st.dim(&format!("{} ms", started.elapsed().as_millis())), st.dim(note));
    if !released.is_empty() {
        let list: Vec<String> = released.iter().take(3).map(|i| i.to_string()).collect();
        let more = if released.len() > 3 { format!(" +{} more", released.len() - 3) } else { String::new() };
        println!("   {}", st.dim(&format!("{}{more}: compared with the last version released to the scope (no git tag marks it)", list.join(", "))));
    }
    let mut under_bumped: Vec<String> = Vec::new();
    for s in &r.snapped {
        let version = s.tag.clone().unwrap_or_default();
        let from = if s.previous_version.is_empty() { "new".to_string() } else { short_version(&s.previous_version).to_string() };
        let auto = if s.auto { st.dim("  (dependency bumped)") } else { String::new() };
        // what the API change says about the bump
        // (an auto-tagged dependent: its API change through its changed dependencies)
        // (internal API only - `@internal`, a `_` member's type: nothing for consumers, not noted)
        let changes = if s.auto { dependents.get(&s.id) } else { api.as_ref().and_then(|a| a.get(&s.id)) }.filter(|c| !c.is_empty() && !bit_core::api::only_internal(c));
        let note = changes.and_then(|c| bit_core::api::summary_line(c)).map(|n| {
            let breaking = changes.is_some_and(|c| bit_core::api::bump(c) == "major");
            let major = bit_core::semver::Semver::parse(&version).zip(bit_core::semver::Semver::parse(&from)).is_some_and(|(v, f)| v.major > f.major || (f.major == 0 && v.minor > f.minor));
            if breaking && !major && (!api_bump.from_api || (s.auto && opts.auto_release.is_some())) {
                under_bumped.push(s.id.to_string());
                format!("  {}", st.red(&format!("⚠ {n}")))
            } else {
                format!("  {}", st.dim(&n))
            }
        });
        let deleted = if s.removed { st.dim(" (deleted)") } else { String::new() };
        println!("   {} {}  {} → {}{auto}{deleted}{}", st.cyan("◆"), s.id, st.dim(&from), version, note.unwrap_or_default());
    }
    // manifest mode: the versions went into the manifests too
    if !r.manifests.is_empty() {
        let shown: Vec<&str> = r.manifests.iter().take(4).map(String::as_str).collect();
        let more = r.manifests.len().saturating_sub(shown.len());
        println!("   {} {}{}", st.dim("versions written to"), shown.join(", "), if more > 0 { st.dim(&format!(" +{more}")) } else { String::new() });
    }
    for n in &r.notes {
        println!("   {} {n}", st.yellow("⚠"));
    }
    if let Some(n) = left_out_env_note(&ws, &st) {
        println!("   {n}");
    }
    // exports left to inference that couldn't be compared: the bump rests on what could be
    if let Some(n) = types.as_ref().filter(|_| api_bump.from_api).and_then(|t| crate::component_cmds::uncompared_note(&st, t)) {
        println!("   {n}");
    }
    // the API wasn't checked (a release type was given): said, not read as "no API change"
    if let Some(why) = &api_error {
        println!("   {} API not checked: {why}", st.yellow("⚠"));
    }
    // components whose API was read only in part
    for (id, why) in types.iter().chain(dependents_pass.iter()).flat_map(|t| t.partial.iter()) {
        if r.snapped.iter().any(|s| s.id.to_string() == *id) {
            println!("   {} {id}: API {} ({why})", st.yellow("⚠"), bit_core::api::partial_label(why));
        }
    }
    // the dependents whose API changed through their dependencies, and why: said once, with what it did to them
    let through: Vec<&bit_core::snap::Snapped> = r.snapped.iter().filter(|s| s.auto && dependents.get(&s.id).is_some_and(|c| !c.is_empty() && !bit_core::api::only_internal(c) && bit_core::api::bump(c) != "review")).collect();
    let uncompared: Vec<String> = r.snapped.iter().filter(|s| s.auto && dependents.get(&s.id).is_some_and(|c| bit_core::api::bump(c) == "review")).map(|s| s.id.to_string()).collect();
    if !uncompared.is_empty() {
        let more = if uncompared.len() > 5 { format!(" +{} more", uncompared.len() - 5) } else { String::new() };
        println!("   {}", st.dim(&format!("{}{more}: types naming their dependencies' couldn't be compared across the versions - bumped as patches ({BIT} api --diff <id> shows them)", uncompared.iter().take(5).cloned().collect::<Vec<_>>().join(", "))));
    }
    if !through.is_empty() {
        let list: Vec<String> = through.iter().take(5).map(|s| format!("{} ({})", s.id, dependents.get(&s.id).map(|c| bit_core::api::bump(c)).unwrap_or_default())).collect();
        let more = if through.len() > 5 { format!(" +{} more", through.len() - 5) } else { String::new() };
        println!("   {} {}{more}: API changed through the dependencies tagged with them{}", st.cyan("◆"), list.join(", "), if api_bump.from_api && opts.auto_release.is_none() { " - bumped by it" } else { "" });
    }
    // dependents taken along whose API couldn't be compared through their dependencies: bumped as patches
    if let Some(p) = dependents_pass.as_ref().filter(|p| !p.ran && r.snapped.iter().any(|s| s.auto)) {
        if let Some(why) = p.api_error.as_deref().or(p.skipped.as_deref()) {
            println!("   {} dependents' API not compared through their dependencies ({}): bumped as patches", st.yellow("⚠"), crate::component_cmds::typescript_why(why));
        }
    }
    // first tags with no release to compare the API with: bumped as a patch, which may be too little
    // (only those it did bump as a patch: not the exact version given, nor a pre-release released as its version -
    // `9.0.0-dev` → `9.0.0`; nor one tagged at the version given with its id - `tag acme.envs/python@1.0.0`)
    let pinned = |id: &str| ids.iter().any(|i| i.rsplit_once('@').is_some_and(|(n, v)| !n.is_empty() && bit_core::semver::Semver::parse(v).is_some() && (n == id || id.ends_with(&format!("/{n}")))));
    let unjudged: Vec<&(String, String, Option<String>)> = no_release
        .iter()
        .filter(|(id, v, _)| !api_bump.release_given && !pinned(id) && r.snapped.iter().any(|s| s.id.to_string() == *id && !s.auto && bumped_as_patch(v, s.tag.as_deref().unwrap_or_default())))
        .collect();
    if !unjudged.is_empty() {
        let list: Vec<String> = unjudged.iter().take(3).map(|(id, v, why)| format!("{id} ({v}{})", why.as_deref().map(|w| format!(": comparing with its release failed - {w}")).unwrap_or_default())).collect();
        let more = if unjudged.len() > 3 { format!(" +{} more", unjudged.len() - 3) } else { String::new() };
        println!("   {} first tag, no release to compare the API with: {}{more} - bumped as a patch", st.yellow("⚠"), list.join(", "));
        println!("     {}", st.dim(bit_core::cmds!("a git tag <package>@<version> or v<version>, or the version in the package's scope, marks the release; or {BIT} reset, then {BIT} tag --minor / --major")));
    }
    if !under_bumped.is_empty() {
        let hint = if api_bump.release_given { "the release type asked for is less than a major" } else { "tagged as a patch by default" };
        println!("   {} {}", st.red("⚠"), format!("{} with breaking API changes {hint}: {BIT} tag --from-api bumps by the API (or --major)", under_bumped.join(", ")));
    }
    if !reviewed.is_empty() {
        println!("   {}", st.dim(&format!("{}: type changes bumped as features - {BIT} api --diff to check they don't break callers", reviewed.join(", "))));
    }
    // (built here: nothing is left for a remote build)
    for line in tsconfig_base_outside_warnings(&ws, r.snapped.iter().filter(|s| !s.removed).map(|s| &s.id)) {
        println!("   {} {}", st.yellow("⚠"), line);
    }
    if !build_new_versions(&ws, &st, &r.snapped, &local_build, bit_core::build_pipeline::Deploy::Tag)? {
        // (Ripple runs Bit's own builds: a Python project, a Java module or a crate isn't one it can build)
        let languages = language_components(&ws, r.snapped.iter().filter(|s| !s.removed).map(|s| &s.id));
        // (and a package building with its own script: Ripple builds it with its env's pipeline instead)
        let scripted = own_build_components(&ws, r.snapped.iter().filter(|s| !s.removed).map(|s| &s.id));
        if languages.len() + scripted.len() < r.snapped.iter().filter(|s| !s.removed).count() {
            println!("   {}", st.dim(bit_core::cmds!("{BIT} export to push them (Ripple builds them)")));
        }
        if !languages.is_empty() {
            println!("   {}", st.dim(&language_build_hint(&languages)));
        }
        if !scripted.is_empty() {
            println!("   {}", st.dim(&own_build_hint(&scripted)));
        }
    }
    Ok(())
}

/// The components among `ids` a core env builds (Python projects, Java modules, crates): never Ripple's - it builds
/// with Bit's own JavaScript builds
pub(crate) fn language_components<'a>(ws: &Workspace, ids: impl Iterator<Item = &'a bit_core::models::ComponentId>) -> Vec<String> {
    let Ok(bitmap) = ws.bitmap() else { return Vec::new() };
    ids.filter(|id| bitmap.entries.iter().find(|e| e.id() == **id).is_some_and(|e| bit_core::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir())).is_some())).map(|id| id.to_string()).collect()
}

/// The `.env` files git tracks in the workspace's components that are never recorded (they may hold secrets): named, so
/// nobody expects them in the exported component. None when there are none.
pub(crate) fn left_out_env_note(ws: &Workspace, st: &Style) -> Option<String> {
    let bitmap = ws.bitmap().ok()?;
    let dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let files = bit_core::workspace::files::left_out_env_files(&ws.root, &dirs);
    if files.is_empty() {
        return None;
    }
    let shown = if files.len() > 5 { format!("{} +{} more", files[..5].join(", "), files.len() - 5) } else { files.join(", ") };
    Some(format!(
        "{} {}\n     {}",
        st.yellow("⚠"),
        format!("not recorded: {shown} (tracked by git, but .env files are never part of a component - they may hold secrets)"),
        st.dim("there's no setting to include them: a file the component needs goes in under another name (.env.example, with no secrets)")
    ))
}

/// The components among `ids` that build with their own build script (`package_script::builds_itself`): Ripple
/// builds them with their env's pipeline, not their script
pub(crate) fn own_build_components<'a>(ws: &Workspace, ids: impl Iterator<Item = &'a bit_core::models::ComponentId>) -> Vec<String> {
    let Ok(bitmap) = ws.bitmap() else { return Vec::new() };
    ids.filter(|id| bitmap.entries.iter().find(|e| e.id() == **id).is_some_and(|e| bit_core::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir())).is_none() && bit_core::package_script::builds_itself(&ws.root, e.root_dir())))
        .map(|id| id.to_string())
        .collect()
}

/// The tagged components whose recorded tsconfig.json extends a file outside the component: one line each
pub(crate) fn tsconfig_base_outside_warnings<'a>(ws: &Workspace, ids: impl Iterator<Item = &'a bit_core::models::ComponentId>) -> Vec<String> {
    let Ok(bitmap) = ws.bitmap() else { return Vec::new() };
    ids.filter_map(|id| {
        let e = bitmap.entries.iter().find(|e| e.id() == *id)?;
        let base = bit_core::fs_version::tsconfig_base_outside(&ws.root, &ws.root.join(e.root_dir()))?;
        Some(format!("{id}: its tsconfig.json extends {base}, outside the component - not recorded, so a build from the scope (Ripple, {BIT} sign) can't read it; set those options in the component's own tsconfig.json"))
    })
    .collect()
}

/// What builds a package that builds itself (Ripple builds it with its env's pipeline, not its own script)
pub(crate) fn own_build_hint(ids: &[String]) -> String {
    let shown = if ids.len() > 3 { format!("{} +{} more", ids[..3].join(", "), ids.len() - 3) } else { ids.join(", ") };
    format!("{shown}: built by their own build script, which Ripple doesn't run (it builds with the env's pipeline) - {BIT} tag --build builds them before the export, {BIT} sign --push after it")
}

/// What builds language components (Ripple doesn't): `--build` before the export, `bitx sign` after it
pub(crate) fn language_build_hint(ids: &[String]) -> String {
    let shown = if ids.len() > 3 { format!("{} +{} more", ids[..3].join(", "), ids.len() - 3) } else { ids.join(", ") };
    format!("{shown}: Ripple doesn't build Python, Java or Rust components - {BIT} tag --build builds them before the export, {BIT} sign --push after it")
}

/// `tagged` is `base`'s patch bump: `1.0.0` → `1.0.1` (a pre-release's release, `9.0.0-dev` → `9.0.0`, isn't)
fn bumped_as_patch(base: &str, tagged: &str) -> bool {
    match (bit_core::semver::Semver::parse(base), bit_core::semver::Semver::parse(tagged)) {
        (Some(b), Some(t)) => b.pre.is_empty() && t.pre.is_empty() && t.major == b.major && t.minor == b.minor && t.patch == b.patch + 1,
        _ => false,
    }
}

/// A tag as is; a snap hash shortened.
fn short_version(v: &str) -> &str {
    if bit_core::hash::is_hash(v) {
        &v[..7]
    } else {
        v
    }
}

pub fn compile(ids: &[String], force: bool, verbose: bool) -> Result<()> {
    // through the compile capability (docs/harmony-2.md): a read, no write lock
    let app = crate::cap_cmd::app()?;
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let st = Style::detect();
    let line = crate::cap_cmd::line("compile");
    let input = bitx_capabilities::build::CompileInput { ids: ids.to_vec(), force };
    let r = app.get::<bitx_capabilities::build::Compile>()?.compile(input, &line.progress);
    line.finish();
    let r = r?.core;
    let ok = r.errors.is_empty();
    // nothing to do: one line (the breakdown is for when something compiled, or --verbose)
    if r.compiled == 0 && ok && r.unsupported.is_empty() && r.skipped.is_empty() && !verbose {
        // up to date because something else compiled (the watcher, an install): say what, and when
        let last = bit_core::compile::last_compile(&ws).map(|(by, at)| {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(at);
            format!(" · last compiled by {by} {}", crate::list_view::ago(now.saturating_sub(at) as i64 * 1000))
        });
        println!(" {} {}{}  {}", st.green("✓"), st.bold(&format!("{} components up to date", r.up_to_date)), st.dim(&last.unwrap_or_default()), st.dim(&format!("{} ms", r.ms)));
        return Ok(());
    }
    // legacy keeps components whose env provides no compiler out of the count: doing nothing isn't compiling
    let nothing = r.compiled == 0 && r.up_to_date == 0 && ok && r.unsupported.is_empty() && !r.skipped.is_empty();
    let summary = if nothing {
        format!("nothing was compiled. {} component(s) have an env that provides no compiler.", r.skipped.len())
    } else {
        format!("compiled {} components · {} up to date", r.compiled, r.up_to_date)
    };
    println!(" {} {}  {}", if ok && !nothing { st.green("✓") } else { st.yellow("⚠") }, st.bold(&summary), st.dim(&format!("{} ms", r.ms)));
    for (id, why) in &r.skipped {
        println!("   {} {id} ... not compiled, {why}", st.yellow("⚠"));
    }
    if r.compiled > 0 || verbose {
        println!("   {} {} files transpiled · {} assets copied", st.dim("·"), r.files, r.copied);
        if r.host_files > 0 {
            println!("   {} {} files compiled by their env's own compiler (env host)", st.dim("·"), r.host_files);
        }
        for (env, (label, n)) in &r.envs {
            println!("   {} {:<44} {:>4}  {}", st.dim("·"), env, n, st.dim(label));
        }
    }
    let limit = if verbose { usize::MAX } else { 5 };
    if !r.env_not_installed.is_empty() {
        println!("\n {} {}", st.yellow("◌"), envs_not_installed_line(&ws, &r.env_not_installed, &[]));
    }
    let other: Vec<&(bit_core::models::ComponentId, String)> = r.unsupported.iter().filter(|(id, _)| !r.env_not_installed.iter().any(|(m, _)| m == id)).collect();
    if !other.is_empty() {
        println!("\n {} {} components need a compiler bitx doesn't have natively yet", st.yellow("◌"), other.len());
        for (id, why) in other.into_iter().take(limit) {
            println!("   {} {}", id, st.dim(why));
        }
    }
    if !r.errors.is_empty() {
        println!("\n {} {} components failed", st.red("✖"), r.errors.len());
        for (id, e) in r.errors.iter().take(limit) {
            println!("   {}\n     {}", st.bold(&id.to_string()), e.lines().take(if verbose { 40 } else { 6 }).collect::<Vec<_>>().join("\n     "));
        }
    }
    if !ok {
        bit_core::diag::exit(1);
    }
    Ok(())
}

/// `bitx build`: legacy's build pipeline on the components, each built on its own in its capsule under
/// `build/<component>` (only its files, its dependencies resolved from the workspace's install and the other
/// capsules), the way CI and Ripple build it. Rust crates: `cargo build` in their isolated copies.
/// `bitx sign`: legacy's report (`the following N component(s) were signed with build-status "<status>"`, the
/// build's error before it), exit code 1 when the build failed unless `--always-succeed`, and the code written to
/// `--save-exit-code-file` as Ripple reads it.
pub fn sign(ids: &[String], opts: &bit_core::sign::SignOptions, always_succeed: bool, exit_code_file: Option<&std::path::Path>, legacy_output: bool, report_file: Option<&std::path::Path>, report_dir: Option<&std::path::Path>) -> Result<()> {
    let st = Style::detect();
    let started = std::time::Instant::now();
    let without_version: Vec<&str> = ids.iter().filter(|i| !i.contains('@')).map(String::as_str).collect();
    if !without_version.is_empty() {
        eprintln!("{}", st.yellow(&format!("the following component-id(s) don't have a version: {}, as a result, it might sign the wrong version especially when running with lanes", without_version.join(", "))));
    }
    // through the sign capability (docs/harmony-2.md). No workspace write lock: sign runs in a bare scope, and
    // finding a workspace from there could find (and repair) an enclosing one
    let app = crate::cap_cmd::app()?;
    let input = bitx_capabilities::build::SignInput {
        ids: ids.to_vec(),
        lane: opts.lane.clone(),
        push: opts.push,
        rebuild: opts.rebuild,
        save_locally: opts.save_locally,
        original_scope: opts.original_scope,
        tasks: opts.tasks.clone(),
        keep_workspace: opts.keep_workspace,
        reuse_capsules: opts.reuse_capsules,
        partial: opts.partial,
    };
    let result = app.get::<bitx_capabilities::build::Sign>()?.sign(input, &harmony::Progress::silent()).map(|s| s.core);
    let total_ms = started.elapsed().as_millis();
    let code = match &result {
        Ok(Some(r)) if !r.signed.is_empty() => {
            let failed = r.build_status == bit_core::sign::FAILED;
            if legacy_output {
                crate::sign_view::print_legacy(r);
                if !r.skipped.is_empty() {
                    println!("the following component(s) were already signed successfully or marked as skipped:\n{}\n", r.skipped.iter().map(|i| i.to_string()).collect::<Vec<_>>().join("\n"));
                }
                let list = r.signed.iter().map(|(id, h)| format!("{id}@{h}")).collect::<Vec<_>>().join("\n");
                let line = format!("the following {} component(s) were signed with build-status \"{}\"\n{list}", r.signed.len(), r.build_status);
                println!("{}", if failed { st.red(&st.bold(&line)) } else { st.green(&st.bold(&line)) });
            } else {
                crate::sign_view::print_nextgen(r, &st, total_ms, opts.push);
            }
            i32::from(failed && !always_succeed)
        }
        Ok(r) => {
            if let Some(r) = r {
                println!("the following component(s) were already signed successfully or marked as skipped:\n{}\n", r.skipped.iter().map(|i| i.to_string()).collect::<Vec<_>>().join("\n"));
            }
            println!("{}", st.bold("no more components left to sign"));
            0
        }
        Err(_) => 1,
    };
    if let Some(p) = exit_code_file {
        std::fs::write(p, serde_json::to_string(&serde_json::json!({ "exitCode": code }))?)?;
    }
    if let Some(p) = report_file {
        let report = match &result {
            Ok(Some(r)) => crate::sign_view::report_json(r, total_ms, code),
            Ok(None) => serde_json::json!({ "buildStatus": null, "exitCode": code, "signed": [] }),
            Err(e) => serde_json::json!({ "buildStatus": null, "exitCode": code, "error": format!("{e:#}") }),
        };
        std::fs::write(p, serde_json::to_string_pretty(&report)?)?;
    }
    if let Some(dir) = report_dir {
        let outcome = match &result {
            Ok(r) => Ok(r.as_ref()),
            Err(e) => Err(format!("{e:#}")),
        };
        crate::sign_view::write_report_dir(dir, ids, outcome, total_ms, code, opts.lane.as_deref())?;
    }
    result?;
    if code != 0 {
        bit_core::diag::exit(code);
    }
    Ok(())
}

/// `bitx update-dependencies <data>` (legacy's private command, Ripple's "update dependents" step): legacy's report -
/// `the following N component(s) were updated:` and each component with its updated dependencies.
pub fn update_dependencies(data: &str, opts: &bit_core::from_scope::UpdateDepsOptions, exit_code_file: Option<&std::path::Path>) -> Result<()> {
    let run = || -> Result<bit_core::from_scope::FromScopeReport> {
        let items = bit_core::from_scope::parse_update_items(data)?;
        let scope = std::env::current_dir()?;
        bit_core::from_scope::update_dependencies(&scope, &Remote::new(), &items, opts)
    };
    let result = run();
    write_exit_code(exit_code_file, i32::from(result.is_err()))?;
    let r = result?;
    let st = Style::detect();
    let blocks: Vec<String> = r.versioned.iter().map(|v| format!("{}\n{}", st.bold(&format!("{}@{}", v.id, v.version)), v.dependencies.iter().map(|d| format!("\t{d}")).collect::<Vec<_>>().join("\n"))).collect();
    println!("the following {} component(s) were updated:\n{}", r.versioned.len(), blocks.join("\n\n"));
    if r.build_status != bit_core::sign::SUCCEED {
        println!("{}", st.yellow(&format!("the build was recorded as {} (--partial)", r.build_status)));
    }
    if r.exported {
        println!("exported the updated components");
    }
    Ok(())
}

/// `bitx _tag <data>` (legacy's private TagFromScopeCmd, Ripple's release): `tagging using bitx <version> version`,
/// then legacy's tag report (`N component(s) tagged`, each with its new version).
pub fn tag_from_scope(data: &str, opts: &bit_core::from_scope::TagFromScopeOptions, exit_code_file: Option<&std::path::Path>) -> Result<()> {
    println!("tagging using bitx {} version", env!("CARGO_PKG_VERSION"));
    let run = || -> Result<bit_core::from_scope::FromScopeReport> {
        let items = bit_core::from_scope::parse_tag_items(data)?;
        let scope = std::env::current_dir()?;
        bit_core::from_scope::tag_from_scope(&scope, &Remote::new(), &items, opts)
    };
    let result = run();
    write_exit_code(exit_code_file, i32::from(result.is_err()))?;
    let r = result?;
    let st = Style::detect();
    if r.versioned.is_empty() {
        println!("{}", st.yellow("nothing to tag"));
        return Ok(());
    }
    println!("{}", st.green(&format!("{} component(s) tagged", r.versioned.len())));
    println!("(use \"bit export\" to push these components to a remote\")");
    println!("(use \"bit reset\" to unstage versions)\n");
    println!("{}", st.bold("changed components:"));
    for v in &r.versioned {
        println!("     > {}@{}", v.id, v.version);
    }
    if r.exported {
        println!("\nexported the tagged components");
    }
    Ok(())
}

/// `bitx _merge-lane <from> [to]` (legacy's private MergeLaneFromScopeCmd, what Bit Cloud's change requests run):
/// `--json` prints legacy's `data` (`mergedNow`, `mergedPreviously`, ...) or, when the merge fails, `{ code: 1,
/// error }` with exit code 1 - only that JSON on stdout. Without it, legacy's report.
#[allow(clippy::too_many_arguments)]
pub fn merge_lane_from_scope(from: &str, to: Option<&str>, pattern: Option<String>, title: Option<String>, title_base64: Option<String>, push: bool, build: bool, partial: bool, keep_readme: bool, no_squash: bool, include_deps: bool, allow_deps_only_behind: bool, json: bool) -> Result<()> {
    use base64::Engine;
    if include_deps && pattern.is_none() {
        anyhow::bail!("\"--include-deps\" flag is relevant only for --pattern flag");
    }
    // (legacy's report checks it; its --json handler goes on and fails merging main into main)
    if !json && from == "main" && to.is_none() {
        anyhow::bail!("to merge from the main lane, specify the target lane");
    }
    let decoded = match title_base64 {
        Some(t) => Some(String::from_utf8_lossy(&base64::engine::general_purpose::STANDARD.decode(t.trim()).map_err(|e| anyhow::anyhow!("--title-base64: {e}"))?).into_owned()),
        None => None,
    };
    // legacy's --json handler doesn't pass the title on (the report does)
    let snap_message = if json { None } else { decoded.or(title) };
    let allow_deps_only_behind = allow_deps_only_behind || std::env::var(bit_core::merge_lane_scope::ALLOW_DEPS_ONLY_BEHIND_ENV).is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    // (nor --build; bitx's --allow-deps-only-behind, which has no legacy output to match, does: its merge snaps put
    // dependency versions on main the lane's files weren't built with) - into main only, where it applies
    let to_main = to.is_none_or(|t| t == "main");
    let build = build && (!json || (allow_deps_only_behind && to_main));
    let opts = bit_core::merge_lane_scope::MergeFromScopeOptions { from: from.to_string(), to: to.map(String::from), pattern, push, keep_readme, no_squash, include_deps, snap_message, build, partial, allow_deps_only_behind };
    let run = || -> Result<bit_core::merge_lane_scope::MergeFromScopeResult> {
        let scope = std::env::current_dir()?;
        bit_core::merge_lane_scope::merge_from_scope(&scope, &Remote::new(), &opts)
    };
    if json {
        use std::io::Write;
        // Bit Cloud reads the job's log - stdout and stderr joined - as the JSON document: whatever the run prints (a
        // build's tasks, progress, warnings, the processes it runs) goes to a file, as legacy's went to its debug log.
        // (CI output to stderr too: the last guard, should no file take the streams)
        bit_core::ci_format::to_stderr();
        let quiet = JsonOnlyStdio::start();
        if let Some(p) = quiet.as_ref().and_then(|q| q.path.as_ref()) {
            bit_core::progress::log_file(&format!("_merge-lane --json: the command's output goes to {}", p.display()));
        }
        // a panic fails the merge as an error does - the JSON, the exit code, the message on stderr - once: the panic
        // hook's report goes to the output file (and shows in its tail), stderr is put back only on the way out, so a
        // panic some thread turns into an error, the merge going on, leaves the log JSON-only
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|p| Err(anyhow::anyhow!("bitx panicked: {}", bit_core::diag::panic_message(p.as_ref()))));
        let (value, error) = match outcome {
            Ok(r) => (r.to_json(), None),
            Err(e) => {
                let msg = format!("{e:#}");
                (bit_core::merge_lane_scope::error_json(&msg), Some(msg))
            }
        };
        // (stderr stays in the file until the process ends: nothing follows the document)
        if let Some(q) = quiet.as_ref() {
            q.stdout_back();
        }
        // legacy: JSON.stringify(data, null, 2), nothing after it
        let mut out = std::io::stdout().lock();
        out.write_all(bit_core::json::stringify_indent(&value, 2)?.as_bytes())?;
        out.flush()?;
        drop(out);
        if let Some(msg) = error {
            // a failure's exit code: Bit Cloud doesn't parse the log then, the job's log shows why - the error and
            // the output's end on stderr
            if let Some(q) = quiet.as_ref() {
                q.failed(&msg);
            }
            bit_core::diag::exit(1);
        }
        // (a success's output isn't kept)
        if let Some(q) = quiet.as_ref() {
            q.succeeded();
        }
        return Ok(());
    }
    let r = run()?;
    let st = Style::detect();
    let to_name = to.unwrap_or("main");
    let mut blocks: Vec<String> = Vec::new();
    if !r.merged_now.is_empty() {
        blocks.push(format!("{}\n{}", st.green(&format!("successfully merged {} components from {from} to {to_name}", r.merged_now.len())), r.merged_now.join("\n")));
    }
    if !r.snapped_ids.is_empty() {
        blocks.push(format!("{}{}", st.bold(&format!("the following {} components were snapped\n", r.snapped_ids.len())), r.snapped_ids.join("\n")));
    }
    if !r.auto_snapped_ids.is_empty() {
        blocks.push(format!("{}{}", st.bold(&format!("the following {} components were auto snapped\n", r.auto_snapped_ids.len())), r.auto_snapped_ids.join("\n")));
    }
    if !r.unmerged.is_empty() {
        blocks.push(format!("{}\n{}", st.bold(&format!("the following {} components were not merged", r.unmerged.len())), r.unmerged.iter().map(|(id, reason)| format!("{id} ({reason})")).collect::<Vec<_>>().join("\n")));
    }
    if !r.conflicts.is_empty() {
        let list: Vec<String> = r.conflicts.iter().map(|c| format!("{} (files: {}) (config: {})", c.id, if c.files.is_empty() { "N/A".to_string() } else { c.files.join(", ") }, c.config)).collect();
        blocks.push(format!("{}\n{}", st.bold(&format!("the following {} components have conflicts, the merge was not completed", r.conflicts.len())), list.join("\n")));
    }
    if let Some(e) = &r.merge_snap_error {
        blocks.push(format!("{}\n{}", st.bold("the following error was thrown while snapping the components:"), st.red(e)));
    }
    if let Some(e) = r.export.as_ref().filter(|e| !e.exported.is_empty()) {
        blocks.push(format!("{}\n{}", st.bold(&format!("successfully exported {} components", e.exported.len())), e.exported.join("\n")));
    }
    println!("{}", blocks.join("\n\n"));
    Ok(())
}

/// `_merge-lane --json`: stdout and stderr pointed at a file while the merge runs - this process's and the processes
/// it starts, which inherit them - so the job's log is only the JSON document. [`JsonOnlyStdio::stdout_back`] puts
/// stdout back for the document; stderr stays in the file unless the command fails ([`JsonOnlyStdio::failed`], a
/// panic the caller catches included): only then, on the way out, it's put back for the error and the output's last
/// lines. The file is this process's (`~/.bitx/logs/merge-lane-output-<pid>.log`, else the temp dir's), else the null
/// device; a success removes it. On Unix the descriptors
/// (`dup2`), on Windows the process's standard handles, which Rust's stdout and stderr and spawned children look up
/// on each use.
struct JsonOnlyStdio {
    saved_out: isize,
    /// the output's file (None: the null device)
    path: Option<PathBuf>,
}

/// the original stderr while it's in the file (for a failure's message); -1: not moved
static JSON_SAVED_ERR: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(-1);
static JSON_OUTPUT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
/// how many of the output's last lines a failure shows
const JSON_FAILURE_TAIL: usize = 50;
/// how many runs' output files the logs dir keeps (failures': a success's is removed)
const JSON_OUTPUTS_KEPT: usize = 20;

#[cfg(windows)]
mod json_std_handles {
    pub const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    pub const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
        pub fn SetStdHandle(which: u32, handle: *mut std::ffi::c_void) -> i32;
        pub fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }
}

impl JsonOnlyStdio {
    /// None when not even the null device takes the streams: they stay where they were.
    fn start() -> Option<Self> {
        use std::io::Write;
        let name = format!("merge-lane-output-{}.log", std::process::id());
        let logs = bit_core::platform::bitx_dir().join("logs");
        Self::prune(&logs);
        let candidates = [logs.join(&name), std::env::temp_dir().join(format!("bitx-{name}"))];
        let opened = candidates.into_iter().find_map(|p| {
            let _ = std::fs::create_dir_all(p.parent()?);
            std::fs::File::create(&p).ok().map(|f| (f, Some(p)))
        });
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let (file, path) = match opened {
            Some(o) => o,
            None => (std::fs::OpenOptions::new().write(true).open(null).ok()?, None),
        };
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        #[cfg(unix)]
        let saved = unsafe {
            use std::os::unix::io::AsRawFd;
            let fd = file.as_raw_fd();
            // (the copies of the original streams aren't inherited by the processes the merge starts)
            let saved_out = libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 0);
            let saved_err = libc::fcntl(2, libc::F_DUPFD_CLOEXEC, 0);
            if saved_out < 0 || saved_err < 0 {
                for s in [saved_out, saved_err].into_iter().filter(|s| *s >= 0) {
                    libc::close(s);
                }
                return None;
            }
            if libc::dup2(fd, 1) < 0 || libc::dup2(fd, 2) < 0 {
                libc::dup2(saved_out, 1);
                libc::dup2(saved_err, 2);
                libc::close(saved_out);
                libc::close(saved_err);
                return None;
            }
            // (the file's own descriptor closes with it: 1 and 2 are copies)
            (saved_out as isize, saved_err as isize)
        };
        #[cfg(windows)]
        let saved = unsafe {
            use json_std_handles::*;
            use std::os::windows::io::IntoRawHandle;
            let (saved_out, saved_err) = (GetStdHandle(STD_OUTPUT_HANDLE), GetStdHandle(STD_ERROR_HANDLE));
            // (the handle stays open for the process: the standard handles point at it)
            let h = file.into_raw_handle();
            if SetStdHandle(STD_OUTPUT_HANDLE, h) == 0 || SetStdHandle(STD_ERROR_HANDLE, h) == 0 {
                SetStdHandle(STD_OUTPUT_HANDLE, saved_out);
                SetStdHandle(STD_ERROR_HANDLE, saved_err);
                CloseHandle(h);
                return None;
            }
            (saved_out as isize, saved_err as isize)
        };
        #[cfg(not(any(unix, windows)))]
        let saved: (isize, isize) = {
            let _ = file;
            return None;
        };
        JSON_SAVED_ERR.store(saved.1, std::sync::atomic::Ordering::SeqCst);
        *JSON_OUTPUT.lock().unwrap_or_else(|p| p.into_inner()) = path.clone();
        Some(JsonOnlyStdio { saved_out: saved.0, path })
    }

    /// The logs dir keeps the newest [`JSON_OUTPUTS_KEPT`] runs' output files (a success's is removed at once; a
    /// failure's stays for its full output).
    fn prune(logs: &std::path::Path) {
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(logs)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("merge-lane-output-"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, p) in files.into_iter().skip(JSON_OUTPUTS_KEPT) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// The merge succeeded: its output isn't kept (stderr goes on into the file, removed or not, until the end).
    fn succeeded(&self) {
        if let Some(p) = &self.path {
            let _ = std::fs::remove_file(p);
        }
    }

    /// stdout back where it was, for the JSON document.
    fn stdout_back(&self) {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        #[cfg(unix)]
        unsafe {
            libc::dup2(self.saved_out as libc::c_int, 1);
        }
        #[cfg(windows)]
        unsafe {
            json_std_handles::SetStdHandle(json_std_handles::STD_OUTPUT_HANDLE, self.saved_out as *mut std::ffi::c_void);
        }
    }

    /// The command failed: stderr back, with the error and the output's last lines (a non-zero exit's log isn't
    /// parsed as JSON).
    fn failed(&self, error: &str) {
        json_failure_to_stderr(error);
    }
}

/// stderr back where it was (once), then `error` and the last lines of the run's output on it.
fn json_failure_to_stderr(error: &str) {
    let saved = JSON_SAVED_ERR.swap(-1, std::sync::atomic::Ordering::SeqCst);
    if saved == -1 {
        return;
    }
    #[cfg(unix)]
    unsafe {
        libc::dup2(saved as libc::c_int, 2);
    }
    #[cfg(windows)]
    unsafe {
        json_std_handles::SetStdHandle(json_std_handles::STD_ERROR_HANDLE, saved as *mut std::ffi::c_void);
    }
    eprintln!("bitx _merge-lane failed: {error}");
    let path = JSON_OUTPUT.lock().map(|p| p.clone()).unwrap_or_default();
    let Some(path) = path else { return };
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return;
    }
    let tail = &lines[lines.len().saturating_sub(JSON_FAILURE_TAIL)..];
    eprintln!("the last {} lines of its output ({}):", tail.len(), path.display());
    for l in tail {
        eprintln!("{l}");
    }
}

/// The dependencies outside the build whose compile failed the build pipeline, named apart from the versions it
/// failed: `` (the build failed on remote-scope/comp2, a dependency outside it, whose compile failed)``; nothing for none.
pub(crate) fn dependencies_failed_note(deps: &[(bit_core::models::ComponentId, String)]) -> String {
    if deps.is_empty() {
        return String::new();
    }
    let ids: Vec<String> = deps.iter().map(|(id, _)| id.to_string()).collect();
    let one = ids.len() == 1;
    format!(" (the build failed on {}, {} outside it, whose compile failed)", ids.join(", "), if one { "a dependency" } else { "dependencies" })
}

fn write_exit_code(path: Option<&std::path::Path>, code: i32) -> Result<()> {
    if let Some(p) = path {
        std::fs::write(p, serde_json::to_string(&serde_json::json!({ "exitCode": code }))?)?;
    }
    Ok(())
}

pub fn build(ids: &[String], dir: Option<PathBuf>, unmodified: bool, tasks: Option<&str>, skip_tasks: Option<&str>, skip_tests: bool, loose: bool) -> Result<()> {
    build_with(ids, dir, unmodified, tasks, skip_tasks, skip_tests, loose, &[])
}

/// `build`, its tester task leaving out `script_tested` (bare ids): components whose package's own test script runs
/// instead (`ci verify`, as `bitx test` tests them).
#[allow(clippy::too_many_arguments)]
pub fn build_with(ids: &[String], dir: Option<PathBuf>, unmodified: bool, tasks: Option<&str>, skip_tasks: Option<&str>, skip_tests: bool, loose: bool, script_tested: &[String]) -> Result<()> {
    BUILD_FAILED_ON_TESTS.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut last) = LAST_TEST_FAILURE.lock() {
        *last = None;
    }
    // the packages whose own test script failed (`<dir> · its test script`), apart from the build's other failures
    let mut script_tests_failed: Vec<String> = Vec::new();
    // through the pipeline capability (docs/harmony-2.md): selecting, the core envs' builds, the packages' own scripts
    // and the env pipeline - a read (capsules live outside the workspace), no write lock
    let app = crate::cap_cmd::app()?;
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let pipeline = app.get::<bitx_capabilities::build::Pipeline>()?;
    let st = Style::detect();
    // a pattern wins over --unmodified; neither: the new and modified components, with their dependents
    // (`--reuse-capsules` without ids: what the last build built, in its capsules)
    // ids and patterns (`scope/**`, `ui/*`): what each names in the workspace - a name matching none is an error, a
    // pattern matching none says so, instead of a build of nothing reported as a success
    let ids = match pipeline.select(ids, unmodified)? {
        bitx_capabilities::build::BuildSelection::NothingChanged => {
            println!(" {} {}", st.dim("·"), "no components found to build. use \"--unmodified\" flag to build all components or specify the ids to build, otherwise, only new and modified components will be built");
            return Ok(());
        }
        bitx_capabilities::build::BuildSelection::NoMatch(i) => {
            println!(" {} no components match \"{i}\"", st.dim("·"));
            return Ok(());
        }
        bitx_capabilities::build::BuildSelection::Ids(ids) => ids,
    };
    let bitx_capabilities::build::BuildPlan { selected, core, scripted, js, java_roots: roots, unbuilt } = pipeline.plan(&ids)?;
    // outside the workspace's own files, as legacy builds in its capsules (a build/ there showed in git, in searches and
    // to tools scanning the workspace); `--dir build` puts it where it was
    let out = dir.unwrap_or_else(|| pipeline.default_out());
    let started = Instant::now();
    let mut failed = 0;
    // what the closing line counts, across the core envs' builds, the packages' own scripts and the env pipeline
    let mut tally = BuildTotal::default();
    let mut header_printed = false;
    let mut header = || {
        if !std::mem::replace(&mut header_printed, true) {
            println!(" {} {}  {}", st.bold(bit_core::cmds!("{BIT} build")), st.dim("·"), st.dim(&format!("{} component{}, each built on its own, as CI and Ripple build them · output in {}/", selected.len(), if selected.len() == 1 { "" } else { "s" }, out.strip_prefix(&ws.root).unwrap_or(&out).display())));
        }
    };
    // crates, Python projects, Java modules: each built on its own by its core env (wheel, jar, cargo build)
    for b in &core {
        header();
        tally.components += b.dirs.len();
        tally.envs.push(b.env_id.clone());
        let mut report = |b: bit_core::core_envs::Built| {
            tally.tasks += 1;
            if !b.ok {
                failed += 1;
            }
            println!("   {} {:<16} {}", if b.ok { st.green("✓") } else { st.red("✖") }, b.name, st.dim(&format!("{} · {:.1}s", b.how, b.secs)));
        };
        // (one isolated build: what CI and Ripple build, reusing what the repository compiled)
        pipeline.build_core(b, &out, &mut report)?;
    }
    // manifest mode: a package with its own build script builds with it, as its repo does (then its own test script,
    // unless --skip-tests); a package that isn't published and has no build script has nothing to build; a Java
    // build's workspace-root component builds with its modules; the rest through their envs
    for e in &roots {
        println!(" {} {}", st.dim("·"), st.dim(&format!("nothing to build in {}: the Java build's root, built with its modules", e.name())));
    }
    if !unbuilt.is_empty() {
        let names: Vec<&str> = unbuilt.iter().map(|e| e.root_dir()).collect();
        let shown = if names.len() > 4 { format!("{} and {} more", names[..4].join(", "), names.len() - 4) } else { names.join(", ") };
        println!(" {} {}", st.dim("·"), st.dim(&format!("nothing to build in {shown}: not published, no build script")));
    }
    if !scripted.is_empty() {
        let n = scripted.len();
        tally.components += n;
        tally.scripted = n;
        println!(" {} {}  {}", st.bold("bitx build"), st.dim("·"), st.dim(&format!("{n} package{} with its own build script, run as npm runs it", if n == 1 { "" } else { "s" })));
        let dirs: Vec<PathBuf> = scripted.iter().map(|e| ws.root.join(e.root_dir())).collect();
        let jobs = pipeline.script_jobs();
        let prog = crate::progress_view::Progress::start(&format!("build · {jobs} at once"));
        // what passed shows as it finishes (above the live line); what failed, with its output, after
        let mut lines: Vec<String> = Vec::new();
        // each package: its build, then its test unless --skip-tests (a failed build skips its test); several at once
        pipeline.run_scripts(&dirs, jobs, skip_tests, |dir, results| {
            let rel = dir.strip_prefix(&ws.root).unwrap_or(dir).display().to_string();
            let rel = if rel.is_empty() { ".".to_string() } else { rel };
            tally.tasks += results.len();
            for (step, line, r) in results {
                match r {
                    Ok(r) if r.ok => bit_core::progress::step(format!("{rel:<32} {step}: {line}"), Some(r.took)),
                    Ok(r) => {
                        lines.push(format!("   {} {:<32} {}", st.red("✖"), rel, st.dim(&format!("{step}: {line} · {:.1}s", r.took.as_secs_f64()))));
                        {
                            let out: Vec<&str> = r.output.lines().collect();
                            for l in &out[out.len().saturating_sub(30)..] {
                                lines.push(format!("     {}", st.dim(l)));
                            }
                            if !(loose && step == "test") {
                                failed += 1;
                                if step == "test" {
                                    script_tests_failed.push(format!("{rel} · its test script"));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        lines.push(format!("   {} {:<32} {}", st.red("✖"), rel, st.dim(&format!("{step}: {e:#}"))));
                        failed += 1;
                    }
                }
            }
        });
        prog.finish();
        for l in lines {
            println!("{l}");
        }
    }
    if !js.is_empty() {
        header();
        let ids: Vec<bit_core::models::ComponentId> = js.iter().map(|e| e.id()).collect();
        let opts = bit_core::build_pipeline::PipelineOptions { deploy: None, skip_tests, skip_tasks: split_tasks(skip_tasks), tasks: split_tasks(tasks), loose, script_tested: script_tested.to_vec(), load_component_aspects: false };
        // the live line (Bit's progress: loading the envs, building, testing …) until the tasks' results
        let prog = crate::progress_view::Progress::start("build");
        let report = pipeline.run_in(&out, &ids, &opts, &harmony::Progress::silent());
        prog.finish();
        // a task that threw stops the pipeline (as legacy's): the tasks that completed before it, then the throw
        if let Some(threw) = report.as_ref().err().and_then(|e| e.downcast_ref::<bit_core::build_pipeline::PipelineThrew>()) {
            print_build_tasks(&st, &threw.tasks, loose);
            if let Some((task, env)) = &threw.task {
                println!("   {} {task}  {}", st.red("✗"), st.dim(&format!("{}threw: the pipeline stopped", env.as_deref().map(|e| format!("{e} · ")).unwrap_or_default())));
            }
            println!(" {}", st.dim(&bit_core::build_pipeline::show_output_log()));
        }
        let report = report?;
        record_pipeline_tests(&ws, &report.tasks, loose, &script_tests_failed, failed - script_tests_failed.len());
        let compact = !bit_core::build_pipeline::full_build_output();
        if !compact {
            print_build_tasks(&st, &report.tasks, loose);
        }
        ci_build_report(&ws, &report.tasks, ids.len(), loose, started.elapsed());
        for (id, why) in &report.warnings {
            println!(" {} {}  {}", st.yellow("⚠"), id, st.dim(&format!("--loose: {}", why.lines().next().unwrap_or(""))));
        }
        // the summary, legacy's counts: "Total 44 tasks. 43 succeeded. 1 failed. 0 skipped." and the wall-clock time
        let total = report.tasks.len();
        let skipped = report.tasks.iter().filter(|t| t.skipped.is_some()).count();
        let failed_tasks = report.tasks.iter().filter(|t| t.skipped.is_none() && t.failed().next().is_some()).count();
        let mut envs: Vec<Option<&str>> = report.tasks.iter().map(|t| t.env.as_deref()).collect();
        envs.sort();
        envs.dedup();
        let summary = format!(
            "{} component{} · {} env{} · Total {total} tasks. {} succeeded. {failed_tasks} failed. {skipped} skipped. · {}",
            ids.len(),
            if ids.len() == 1 { "" } else { "s" },
            envs.len(),
            if envs.len() == 1 { "" } else { "s" },
            total - failed_tasks - skipped,
            crate::progress_view::duration(started.elapsed())
        );
        // (with core envs' or packages' own builds beside it and no failure, the closing line below counts the whole
        // build: one line of counts, not the pipeline's and then the build's)
        let error = report.error_message(loose);
        let mixed = !core.is_empty() || !scripted.is_empty();
        if compact && (!mixed || error.is_some()) {
            print_build_summary(&st, &report.tasks, ids.len(), loose, started.elapsed());
        }
        if let Some(msg) = error {
            // (the files named by their workspace paths, not the build's capsules')
            let msg = bit_core::ci_format::workspace_paths(&ws, &report.tasks, &msg);
            if compact {
                println!("\n {}", st.dim("details:"));
                println!(" {}", st.dim(&bit_core::build_pipeline::show_output_log()));
                anyhow::bail!("{}", bit_core::local_build::condense_for_terminal(&msg));
            }
            println!(" {} {}", st.red("✖"), summary);
            println!(" {}", st.dim(&bit_core::build_pipeline::show_output_log()));
            anyhow::bail!("{}", bit_core::local_build::condense_for_terminal(&msg));
        }
        // (no core env components, no package built by its own script: the pipeline's summary is the build's)
        if core.is_empty() && scripted.is_empty() {
            if !compact {
                println!(" {} {}", st.green("✓"), summary);
            }
            return Ok(());
        }
        tally.components += ids.len();
        tally.tasks += report.tasks.len();
        for e in envs.into_iter().flatten() {
            tally.envs.push(e.to_string());
        }
    }
    // (no env pipeline: the packages' test scripts that failed, said - and whether they're all that failed)
    if js.is_empty() {
        record_pipeline_tests(&ws, &[], loose, &script_tests_failed, failed - script_tests_failed.len());
    }
    // (the core envs' and the packages' own builds beside it: the whole build's counts, not only its time)
    tally.failed = failed;
    println!(" {} {}", if failed == 0 { st.green("✓") } else { st.red("✖") }, st.dim(&tally.line(started.elapsed())));
    if failed > 0 {
        anyhow::bail!("{failed} component(s) failed to build");
    }
    Ok(())
}

/// A build's results the CI's way: legacy's closing count, each problem annotated on its source line, the job
/// summary (per env, the failures). Nothing outside CI.
fn ci_build_report(ws: &Workspace, tasks: &[bit_core::local_build::TaskRun], components: usize, loose: bool, took: std::time::Duration) {
    if bit_core::ci_format::format().is_none() {
        return;
    }
    // (the compact summary has the count already)
    if bit_core::build_pipeline::full_build_output() {
        println!(" {}", bit_core::ci_format::legacy_total(tasks));
    }
    let notes = bit_core::ci_format::build_annotations(ws, tasks, loose);
    for a in &notes {
        bit_core::ci_format::annotate(a);
    }
    bit_core::ci_format::summary(&bit_core::ci_format::build_summary(tasks, &notes, components, loose, took));
    bit_core::ci_format::finish("build");
}

/// What `bitx build`'s closing line counts: the components built (each core env's, each package with its own build
/// script, the env pipeline's), the envs they built with, how many of them used their own build script, the tasks
/// run (a core env's build of a component, a package script's step, a pipeline task) and the components that failed.
#[derive(Default)]
struct BuildTotal {
    components: usize,
    envs: Vec<String>,
    scripted: usize,
    tasks: usize,
    failed: usize,
}

impl BuildTotal {
    /// `5 components built · 2 envs · 1 with its own build script · 9 tasks · 42s`
    fn line(&self, took: std::time::Duration) -> String {
        let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        if self.components == 0 && self.failed == 0 {
            return format!("nothing to build · {}", crate::progress_view::duration(took));
        }
        let mut parts = vec![if self.failed == 0 {
            format!("{} built", plural(self.components, "component", "components"))
        } else {
            format!("{} failed of {}", self.failed, plural(self.components, "component", "components"))
        }];
        let mut envs = self.envs.clone();
        envs.sort();
        envs.dedup();
        if !envs.is_empty() {
            parts.push(plural(envs.len(), "env", "envs"));
        }
        if self.scripted > 0 {
            parts.push(format!("{} with {} own build script", self.scripted, if self.scripted == 1 { "its" } else { "their" }));
        }
        parts.push(plural(self.tasks, "task", "tasks"));
        parts.push(crate::progress_view::duration(took));
        parts.join(" · ")
    }
}

/// One watch event, printed (stderr, so an app's own output stays on stdout).
fn print_watch_event(st: &Style, e: bit_core::watch::Event) {
    match e {
        bit_core::watch::Event::Compiled { ids, files, ms, errors } => {
            let names: Vec<String> = ids.iter().map(|i| i.name.clone()).collect();
            if errors.is_empty() {
                eprintln!(" {} {} {}", st.magenta("↻"), names.join(", "), st.dim(&format!("recompiled · {files} file{} · {ms} ms", if files == 1 { "" } else { "s" })));
            } else {
                for (id, err) in errors {
                    eprintln!(" {} {} {}", st.red("✖"), id.name, st.dim(err.lines().next().unwrap_or("")));
                }
            }
        }
        bit_core::watch::Event::Ready(_) | bit_core::watch::Event::Ignored(_) | bit_core::watch::Event::Touched(_) | bit_core::watch::Event::Bitmap => {}
        bit_core::watch::Event::Ipc { name, compiled } => {
            let what = if compiled > 0 { format!("{compiled} component{} recompiled", if compiled == 1 { "" } else { "s" }) } else { "event from another process".into() };
            eprintln!(" {} {name} {}", st.magenta("⇣"), st.dim(&what));
        }
        bit_core::watch::Event::Components { added, removed } => {
            for id in added {
                println!(" {} {id} added", st.green("+"));
            }
            for id in removed {
                println!(" {} {id} removed", st.red("-"));
            }
        }
    }
}

/// `bitx watch`
pub fn watch() -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let r = bit_core::compile::compile(&ws, &[], false)?;
    println!(" {} {} {}", st.green("▸"), st.bold(bit_core::cmds!("{BIT} watch")), st.dim(&format!("· {} compiled, {} up to date · watching for changes (ctrl-c to stop)", r.compiled, r.up_to_date)));
    bit_core::watch::watch(&ws, |e| print_watch_event(&st, e))
}

/// `bitx run <app> -w`: the app, natively, with component changes recompiled while it runs
pub fn run_app_watching(app: Option<&str>, port: Option<u16>, skip_compile: bool) -> Result<()> {
    let (cap_app, apps, ws_cap) = run_capabilities()?;
    let ws = ws_cap.core();
    let st = Style::detect();
    let (p, started) = prepare_app(&cap_app, &apps, app, skip_compile)?;
    let compiled = match &p.compile {
        Some(r) if !r.errors.is_empty() => format!(" · compile: {} failed", r.errors.len()),
        Some(r) => format!(" · compiled {} ({} up to date)", r.compiled, r.up_to_date),
        None => String::new(),
    };
    println!(
        " {} {} {}  {}",
        st.green("▸"),
        st.bold(&format!("{BIT} run {} -w", p.app.name)),
        st.dim(&format!("· {} · {}", p.app.app_type, p.app.id)),
        st.dim(&format!("ready in {} ms{compiled} · watching component changes", started.elapsed().as_millis()))
    );
    let root = ws.root.clone();
    std::thread::spawn(move || {
        let st = Style::detect();
        if let Ok(ws) = Workspace::find(&root) {
            if let Err(e) = bit_core::watch::watch(&ws, |e| print_watch_event(&st, e)) {
                eprintln!(" {} {}", st.red("✖"), st.dim(&format!("watch stopped: {e:#}")));
            }
        }
    });
    let code = apps.start(&p.app, port)?;
    if code != 0 {
        bit_core::diag::exit(code);
    }
    Ok(())
}

/// `bitx run`'s capabilities (docs/harmony-2.md): app-runtime, and the workspace it runs in.
fn run_capabilities() -> Result<(harmony::App, std::sync::Arc<bitx_capabilities::apps::Apps>, std::sync::Arc<bitx_capabilities::units::Workspace>)> {
    let app = crate::cap_cmd::app()?;
    let ws = app.get::<bitx_capabilities::units::Workspace>()?;
    let apps = app.get::<bitx_capabilities::apps::Apps>()?;
    Ok((app, apps, ws))
}

/// The app resolved and the workspace compiled, under the workspace's write lock (compiling writes `dist`); the lock
/// is released before the app starts: an app runs for as long as the user keeps it, and may run bitx itself (a
/// re-entrant write would wait on it). The watcher of `run -w` recompiles without it, as `bitx watch` does. Also when
/// the preparing started, for "ready in".
fn prepare_app(app: &harmony::App, apps: &bitx_capabilities::apps::Apps, name: Option<&str>, skip_compile: bool) -> Result<(bit_core::run::Prepared, Instant)> {
    let progress = harmony::Progress::silent();
    let _lock = app.lock_writes("apps.run", &progress)?;
    let started = Instant::now();
    Ok((apps.prepare(name, !skip_compile, &progress)?, started))
}

pub fn run_app(app: Option<&str>, port: Option<u16>, skip_compile: bool) -> Result<()> {
    let (cap_app, apps, _ws) = run_capabilities()?;
    let st = Style::detect();
    let (p, started) = prepare_app(&cap_app, &apps, app, skip_compile)?;
    let compiled = match &p.compile {
        Some(r) if !r.errors.is_empty() => format!(" · compile: {} failed", r.errors.len()),
        Some(r) => format!(" · compiled {} ({} up to date)", r.compiled, r.up_to_date),
        None => String::new(),
    };
    println!(
        " {} {} {}  {}",
        st.green("▸"),
        st.bold(&format!("{BIT} run {}", p.app.name)),
        st.dim(&format!("· {} · {}", p.app.app_type, p.app.id)),
        st.dim(&format!("ready in {} ms{compiled}", started.elapsed().as_millis()))
    );
    let code = apps.start(&p.app, port)?;
    if code != 0 {
        bit_core::diag::exit(code);
    }
    Ok(())
}

pub fn why(package: &str, all: bool, json_out: bool) -> Result<()> {
    // through the deps capability (docs/harmony-2.md): the same bit-core call
    let app = crate::cap_cmd::app()?;
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let st = Style::detect();
    let started = Instant::now();
    let w = app.get::<bitx_capabilities::deps::Deps>()?.why(bitx_capabilities::deps::WhyInput { package: package.to_string() }, &harmony::Progress::silent())?;
    let conflicts: Vec<(String, String)> = w.conflicts.iter().map(|c| (c.who.clone(), c.range.clone())).collect();
    if json_out {
        let versions: Vec<_> = w
            .versions
            .iter()
            .map(|v| serde_json::json!({ "version": v.version, "ids": v.ids, "atRoot": v.at_root, "dependents": v.dependents,
                "components": v.components.iter().map(|c| serde_json::json!({ "component": c.component, "via": c.via })).collect::<Vec<_>>() }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "name": w.name, "peer": w.peer, "conflicts": conflicts, "versions": versions }))?);
        return Ok(());
    }
    let name = ws.root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    println!(
        " {} {} {}  {}",
        st.bold(&format!("{BIT} why {package}")),
        st.dim("·"),
        st.cyan(&name),
        st.dim(&format!("{} version{} · {} ms", w.versions.len(), if w.versions.len() == 1 { "" } else { "s" }, started.elapsed().as_millis()))
    );
    if w.versions.is_empty() {
        println!("\n {}", st.dim(&format!("{package} isn't installed in this workspace")));
        return Ok(());
    }
    let short = |id: &str| id.split('(').next().unwrap_or(id).to_string();
    for v in &w.versions {
        let mut tags = Vec::new();
        if w.peer.as_deref() == Some(v.version.as_str()) {
            tags.push(st.green("the workspace's one version (peer)"));
        }
        if v.at_root {
            tags.push(st.dim("at the root"));
        }
        if v.ids.len() > 1 {
            tags.push(st.yellow(&format!("{} copies (different peers)", v.ids.len())));
        }
        println!("\n {} {}  {}", st.bold(&w.name), st.cyan(&v.version), tags.join(st.dim(" · ").as_str()));
        let direct = v.components.iter().filter(|c| c.via.is_empty()).count();
        println!("   {}", st.dim(&format!("{} components use it ({} directly) · {} packages depend on it", v.components.len(), direct, v.dependents)));
        let limit = if all { usize::MAX } else { 6 };
        for bitx_capabilities::deps::WhyComponent { component: comp, via: chain } in v.components.iter().take(limit) {
            let via = if chain.is_empty() { st.dim("directly") } else { format!("{} {}", st.dim("via"), chain.iter().map(|c| short(c)).collect::<Vec<_>>().join(&st.dim(" → "))) };
            println!("   {} {}  {}", st.dim("·"), comp, via);
        }
        if v.components.len() > limit {
            println!("   {}", st.dim(&format!("… {} more (--all)", v.components.len() - limit)));
        }
    }
    if !conflicts.is_empty() {
        println!("\n {} {}@{} (the workspace's version) is outside what these ask for:", st.yellow("⚠"), w.name, w.peer.clone().unwrap_or_default());
        for (who, range) in conflicts.iter().take(if all { usize::MAX } else { 6 }) {
            println!("   {} {} wants {}", st.dim("·"), who, range);
        }
        if !all && conflicts.len() > 6 {
            println!("   {}", st.dim(&format!("… {} more (--all)", conflicts.len() - 6)));
        }
    }
    Ok(())
}

pub fn audit(all: bool, json_out: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let started = Instant::now();
    let prog = crate::progress_view::Progress::start("audit");
    let r = bit_core::audit::audit(&ws);
    prog.finish();
    let r = r?;
    if json_out {
        let out: Vec<_> = r
            .findings
            .iter()
            .map(|f| serde_json::json!({ "package": f.package, "version": f.version, "malicious": f.malicious, "components": f.components,
                "advisories": f.advisories.iter().map(|a| serde_json::json!({ "id": a.id, "severity": a.severity, "summary": a.summary, "fixed": a.fixed })).collect::<Vec<_>>() }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "checked": r.checked, "findings": out }))?);
        return Ok(());
    }
    if let Some(why) = &r.unavailable {
        anyhow::bail!("couldn't reach osv.dev: {why}");
    }
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for f in &r.findings {
        let worst = if f.malicious { "MALICIOUS".to_string() } else {
            ["CRITICAL", "HIGH", "MODERATE", "MEDIUM", "LOW"].iter().find(|s| f.advisories.iter().any(|a| a.severity == **s)).map(|s| s.to_string()).unwrap_or_else(|| "UNKNOWN".into())
        };
        *counts.entry(worst).or_default() += 1;
    }
    let summary: Vec<String> = ["MALICIOUS", "CRITICAL", "HIGH", "MODERATE", "MEDIUM", "LOW", "UNKNOWN"].iter().filter_map(|k| counts.get(*k).map(|n| format!("{n} {}", k.to_lowercase()))).collect();
    let name = ws.root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    println!(" {} {} {}  {}", st.bold(bit_core::cmds!("{BIT} audit")), st.dim("·"), st.cyan(&name), st.dim(&format!("{} package versions checked · {} ms", r.checked, started.elapsed().as_millis())));
    if r.findings.is_empty() {
        println!("\n {} no known-malicious or vulnerable versions", st.green("✓"));
        return Ok(());
    }
    println!("\n {} {} versions with advisories: {}", if counts.contains_key("MALICIOUS") { st.red("⛔") } else { st.yellow("⚠") }, r.findings.len(), summary.join(" · "));
    let limit = if all { usize::MAX } else { 12 };
    for f in r.findings.iter().take(limit) {
        let worst = f.advisories.iter().map(|a| a.severity.as_str()).min_by_key(|s| match *s { "CRITICAL" => 0, "HIGH" => 1, "MODERATE" | "MEDIUM" => 2, "LOW" => 3, _ => 4 }).unwrap_or("UNKNOWN");
        let tag = if f.malicious { st.red("MALICIOUS") } else {
            match worst { "CRITICAL" | "HIGH" => st.red(&worst.to_lowercase()), "MODERATE" | "MEDIUM" => st.yellow(&worst.to_lowercase()), _ => st.dim(&worst.to_lowercase()) }
        };
        let fix = f.advisories.iter().filter_map(|a| a.fixed.clone()).max_by(|a, b| bit_core::semver::Semver::parse(a).cmp(&bit_core::semver::Semver::parse(b)));
        println!("\n   {} {}  {}  {}", st.bold(&format!("{}@{}", f.package, f.version)), tag, st.dim(&format!("{} advisor{} · used by {} components", f.advisories.len(), if f.advisories.len() == 1 { "y" } else { "ies" }, f.components)), fix.map(|v| st.green(&format!("fixed in {v}"))).unwrap_or_default());
        for a in f.advisories.iter().take(if all { usize::MAX } else { 2 }) {
            println!("     {} {}", st.dim(&a.id), a.summary.chars().take(90).collect::<String>());
        }
    }
    if r.findings.len() > limit {
        println!("\n   {}", st.dim(&format!("… {} more (--all, --json)", r.findings.len() - limit)));
    }
    println!("\n   {}", st.dim(bit_core::cmds!("see who brings one in:  {BIT} why <package>")));
    Ok(())
}

#[allow(dead_code)] // replaced by export_view
pub fn export(dry_run: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let started = Instant::now();
    let remote = Remote::new();
    let prog = crate::progress_view::Progress::start("export");
    let r = bit_core::export::export(&ws, &remote, dry_run);
    prog.finish();
    let r = r?;
    if r.nothing_to_export {
        println!(" {} nothing to export", st.dim("·"));
        return Ok(());
    }
    let total: usize = r.by_scope.values().map(|v| v.len()).sum();
    let new = r.by_scope.values().flatten().filter(|c| c.new_component).count();
    let on = r.lane.as_ref().map(|l| format!(" on lane {l}")).unwrap_or_default();
    let mut per_scope: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for c in r.by_scope.values().flatten() {
        *per_scope.entry(c.id.scope.as_str()).or_default() += 1;
    }
    let mut per_scope: Vec<(&str, usize)> = per_scope.into_iter().collect();
    per_scope.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    // one scope fits the headline's details; several get their own line
    let one_scope = match per_scope.as_slice() {
        [(s, _)] if !dry_run => format!("{s} · "),
        _ => String::new(),
    };
    println!(
        " {} {}{}  {}",
        if dry_run { st.cyan("◌") } else { st.green("✓") },
        st.bold(&format!("{} {} component{}", if dry_run { "would export" } else { "exported" }, total, if total == 1 { "" } else { "s" })),
        on,
        st.dim(&format!("{one_scope}{}{} objects · {}", if new > 0 { format!("{new} new · ") } else { String::new() }, r.objects, crate::progress_view::duration(started.elapsed())))
    );
    // exported: where it is now and which scopes it touched (--dry-run lists every component)
    if !dry_run {
        let hub = r.by_scope.keys().any(|s| matches!(bit_core::export::resolve_target(&ws, s), Ok(bit_core::export::Target::Hub)));
        if let (Some(l), true) = (&r.lane, hub) {
            let (org, name) = l.scope.split_once('.').unwrap_or((&l.scope, &l.scope));
            println!("   {} {}", st.dim("lane  "), st.cyan(&format!("https://bit.cloud/{org}/{name}/~lane/{}", l.name)));
        }
        if per_scope.len() > 1 {
            let shown: Vec<String> = per_scope.iter().take(5).map(|(s, n)| format!("{s} {n}")).collect();
            let more = per_scope.len().saturating_sub(5);
            println!("   {} {}{}", st.dim("scopes"), shown.join(&st.dim(" · ")), if more > 0 { st.dim(&format!(" · +{more} more")) } else { String::new() });
        }
        // what bit.cloud started for it (legacy prints the same links)
        for (i, job) in r.ripple_jobs.iter().enumerate() {
            let label = if i == 0 { "ripple" } else { "      " };
            println!("   {} {}  {}", st.dim(label), st.cyan(&bit_core::export::ripple_job_url(r.lane.as_ref(), job)), st.dim("building"));
        }
        return Ok(());
    }
    for (scope, comps) in &r.by_scope {
        let target = bit_core::export::resolve_target(&ws, scope).map(|t| match t {
            bit_core::export::Target::File(p) => format!("file://{}", p.display()),
            bit_core::export::Target::Direct(u) => u,
            bit_core::export::Target::Hub => "bit.cloud".into(),
        }).unwrap_or_default();
        println!("   {} {}", st.bold(scope), st.dim(&format!("→ {target}")));
        for c in comps {
            println!("     {} {}  {}{}", st.cyan("↑"), c.id, st.dim(&format!("{} · {} version{}", &c.head[..7.min(c.head.len())], c.versions, if c.versions == 1 { "" } else { "s" })), if c.new_component { st.green("  new") } else { String::new() });
        }
    }
    Ok(())
}

/// The workspace components matching `patterns` (all when empty), at their .bitmap versions (Version hashes).
fn workspace_versions(ws: &Workspace, patterns: &[String]) -> Result<Vec<(bit_core::models::ComponentId, String)>> {
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let mut out = Vec::new();
    for e in ws.bitmap()?.entries.iter().filter(|e| !e.is_new() && !e.version().is_empty()) {
        let id = e.id();
        let wanted = patterns.is_empty() || patterns.iter().any(|p| bit_core::models::matches_pattern(&id, p));
        if !wanted {
            continue;
        }
        if let Some(h) = bit_core::models::ModelComponent::load(&repo, &id)?.and_then(|m| m.resolve(e.version())) {
            out.push((id, h));
        }
    }
    Ok(out)
}

/// `import --dependencies`: the component dependencies (flattened) of what was just imported, at the versions they
/// use, that aren't workspace components yet.
pub fn component_dependencies_of(ids: &[String]) -> Result<Vec<String>> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let mut out: Vec<String> = Vec::new();
    for raw in ids {
        let bare = raw.split('@').next().unwrap_or(raw);
        let id = match bit_core::models::ComponentId::parse(bare).0 {
            c if c.scope.is_empty() => bare.split_once('/').map(|(s, n)| bit_core::models::ComponentId::new(s, n)).unwrap_or(c),
            c => c,
        };
        let Some(entry) = bitmap.entries.iter().find(|e| e.id() == id) else { continue };
        let Some(h) = bit_core::models::ModelComponent::load(&repo, &id)?.and_then(|m| m.resolve(entry.version())) else { continue };
        let Some(v) = bit_core::models::Version::load(&repo, &h)? else { continue };
        for d in v.value["flattenedDependencies"].as_array().into_iter().flatten() {
            let (Some(scope), Some(name), Some(ver)) = (d["scope"].as_str(), d["name"].as_str(), d["version"].as_str()) else { continue };
            let dep = bit_core::models::ComponentId::new(scope, name);
            if bitmap.entries.iter().any(|e| e.id() == dep) {
                continue;
            }
            let s = format!("{dep}@{ver}");
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    Ok(out)
}

/// The ids the remote doesn't have (legacy import's "missing components" section).
fn print_missing(missing: &[String], st: &Style) {
    if missing.is_empty() {
        return;
    }
    println!(" {} {}", st.yellow("⚠"), st.bold("missing components"));
    println!("   {}", st.dim(bit_core::cmds!("the following components are missing from the remote in the requested version, try running \"{BIT} status\" to re-sync your .bitmap file\n   also, check that the requested version exists on main or the checked out lane")));
    for id in missing {
        println!("   {} {}", st.red("✗"), id);
    }
}

/// `import --lane-only`: a pattern matches the current lane's components only, never main's (legacy
/// getBitIdsForLanes); plain ids stay as they are.
pub fn lane_only_ids(ids: &[String], include_deprecated: bool) -> Result<Vec<String>> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let lane = ws.bitmap()?.lane_id().and_then(|l| bit_core::heads::LaneId::parse(&l)).and_then(|l| bit_core::heads::Lane::load(&repo, &l).ok().flatten());
    let Some(lane) = lane else { return Ok(ids.to_vec()) };
    let (patterns, plain): (Vec<String>, Vec<String>) = ids.iter().cloned().partition(|i| i.contains(['*', '?', '{', '[']));
    let expanded = bit_core::import::expand_patterns(&Remote::new(), &patterns, include_deprecated)?;
    Ok(plain.into_iter().chain(expanded.into_iter().filter(|raw| lane.contains(&bit_core::models::ComponentId::parse(raw).0))).collect())
}

/// The remote heads of the current lane's components (its `refs/remotes`), by component id; none on main.
pub fn current_lane_remote_heads(ws: &Workspace) -> Result<std::collections::HashMap<String, String>> {
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let Some(id) = ws.bitmap()?.lane_id().and_then(|l| bit_core::heads::LaneId::parse(&l)) else { return Ok(Default::default()) };
    Ok(repo.remote_lane_heads(&id.scope, &id.name)?.into_iter().map(|h| (format!("{}/{}", h.scope, h.name), h.head)).collect())
}

/// `import --all-history`: every version of the components' history into the local scope (main's and, on a lane,
/// the lane's).
pub fn fetch_all_history(ids: &[String]) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let remote = Remote::new();
    let bitmap = ws.bitmap()?;
    let lane_id = bitmap.lane_id().and_then(|l| bit_core::heads::LaneId::parse(&l));
    let lane = lane_id.as_ref().and_then(|l| bit_core::heads::Lane::load(&repo, l).ok().flatten());
    for raw in ids {
        let bare = raw.split('@').next().unwrap_or(raw);
        let id = match bit_core::models::ComponentId::parse(bare).0 {
            c if c.scope.is_empty() => bare.split_once('/').map(|(s, n)| bit_core::models::ComponentId::new(s, n)).unwrap_or(c),
            c => c,
        };
        let Some(model) = bit_core::models::ModelComponent::load(&repo, &id)? else { continue };
        let mut heads: Vec<String> = model.head().into_iter().collect();
        heads.extend(lane.as_ref().and_then(|l| l.head_of(&id).cloned()));
        let vh = bit_core::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes());
        if let Some(v) = repo.load(&vh)?.and_then(|o| o.json_value().ok()) {
            heads.extend(v["versions"].as_array().into_iter().flatten().filter_map(|x| x["hash"].as_str().map(String::from)));
        }
        for h in heads {
            bit_core::import::fetch_missing_history(&repo, &remote, &id, &h, lane_id.as_ref())?;
        }
        bit_core::import::repair_corrupted_files(&repo, &remote, &id)?;
    }
    Ok(())
}

/// `import --dependents [--dependents-via]`: `ids` plus the components on the dependency paths from the workspace's
/// components to them (the workspace components' dependencies fetched first, to know the graph).
pub fn with_dependents(ids: &[String], via: Option<&str>) -> Result<Vec<String>> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let comps = workspace_versions(&ws, &[])?;
    bit_core::import::fetch_dependencies(&repo, &Remote::new(), &comps)?;
    let parse = |s: &str| {
        let (id, _) = bit_core::models::ComponentId::parse(s);
        match id.name.split_once('/') {
            Some((scope, name)) if id.scope.is_empty() => bit_core::models::ComponentId::new(scope, name),
            _ => id,
        }
    };
    let targets: Vec<_> = ids.iter().map(|s| parse(s)).collect();
    let via = via.map(parse);
    let mut out: Vec<String> = ids.to_vec();
    for id in bit_core::import::dependents_chain(&ws, &targets, via.as_ref())? {
        let bare = id.split('@').next().unwrap_or(&id).to_string();
        if !out.iter().any(|o| o.split('@').next() == Some(bare.as_str())) {
            out.push(id);
        }
    }
    Ok(out)
}

/// `import --fetch-deps`: the components' dependencies' objects into the local scope (from a dependent's scope when
/// their own lacks them); one found nowhere is reported, not an error (legacy).
pub fn fetch_deps(patterns: &[String]) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let comps = workspace_versions(&ws, patterns)?;
    let missing = bit_core::import::fetch_dependencies(&repo, &Remote::new(), &comps)?;
    for m in &missing {
        println!(" {} {m}: not on its scope or any dependent's", st.yellow("⚠"));
    }
    Ok(())
}

/// `tag --rebuild-deps-graph`: the dependencies fetched first; one found nowhere stops the tag.
pub fn rebuild_deps(patterns: &[String]) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let comps = workspace_versions(&ws, patterns)?;
    let missing = bit_core::import::fetch_dependencies(&repo, &Remote::new(), &comps)?;
    if !missing.is_empty() {
        anyhow::bail!("unable to rebuild the dependencies graph: {} not found on their scopes or the dependents' scopes", missing.join(", "));
    }
    Ok(())
}

/// `bitx run-action <name> <remote> [options]` (legacy's): a scope action on the remote. FetchMissingDeps on a scope
/// directory runs here, into it: its components' dependencies fetched from their scopes (or a dependent's).
pub fn run_action(name: &str, remote_name: &str, options: Option<&str>) -> Result<()> {
    let options: serde_json::Value = match options {
        Some(o) => anyhow::Context::with_context(serde_json::from_str(o), || format!("the options aren't JSON: {o}"))?,
        None => serde_json::json!({}),
    };
    let remote = Remote::new();
    let st = Style::detect();
    if let (Some(dir), "FetchMissingDeps") = (remote.file_remote_dir(remote_name), name) {
        let repo = bit_core::repo::Repository::open(&dir)?;
        let mut comps = Vec::new();
        for id in options["ids"].as_array().into_iter().flatten().filter_map(|i| i.as_str()) {
            let (cid, ver) = id.rsplit_once('@').map(|(i, v)| (i, Some(v))).unwrap_or((id, None));
            let cid = cid.split_once('/').map(|(s, n)| bit_core::models::ComponentId::new(s, n)).unwrap_or_else(|| bit_core::models::ComponentId::parse(cid).0);
            let Some(model) = bit_core::models::ModelComponent::load(&repo, &cid)? else { continue };
            if let Some(h) = ver.and_then(|v| model.resolve(v)).or_else(|| model.head()) {
                comps.push((cid, h));
            }
        }
        let missing = bit_core::import::fetch_dependencies(&repo, &remote, &comps)?;
        for m in &missing {
            println!(" {} {m}: not on its scope or any dependent's", st.yellow("⚠"));
        }
        println!(" {} {}", st.green("✓"), st.bold(&format!("{name} ran on {remote_name}")));
        return Ok(());
    }
    // the history actions on a scope directory, run here into it (legacy importMissingHistory / the VersionHistory
    // objects): a lane scope holding other scopes' components fills in their history from those scopes
    if let (Some(dir), "FetchMissingHistory" | "FetchVersionHistory") = (remote.file_remote_dir(remote_name), name) {
        let repo = bit_core::repo::Repository::open(&dir)?;
        for id in options["ids"].as_array().into_iter().flatten().filter_map(|i| i.as_str()) {
            let bare = id.rsplit_once('@').map(|(i, _)| i).unwrap_or(id);
            let cid = bare.split_once('/').map(|(s, n)| bit_core::models::ComponentId::new(s, n)).unwrap_or_else(|| bit_core::models::ComponentId::parse(bare).0);
            let vh = bit_core::hash::sha1_hex(format!("{cid}:VersionHistory").as_bytes());
            bit_core::import::fetch_objects_into(&repo, &remote, &cid.scope, None, std::slice::from_ref(&vh))?;
            if name == "FetchMissingHistory" {
                let mut starts: Vec<String> = bit_core::models::ModelComponent::load(&repo, &cid)?.and_then(|m| m.head()).into_iter().collect();
                if let Some(v) = repo.load(&vh)?.and_then(|o| o.json_value().ok()) {
                    starts.extend(v["versions"].as_array().into_iter().flatten().filter_map(|x| x["hash"].as_str().map(String::from)));
                }
                for h in starts {
                    bit_core::import::fetch_missing_history(&repo, &remote, &cid, &h, None)?;
                }
            }
        }
        println!(" {} {}", st.green("✓"), st.bold(&format!("{name} ran on {remote_name}")));
        return Ok(());
    }
    let r = remote.run_action(remote_name, name, &options)?;
    println!(" {} {}  {}", st.green("✓"), st.bold(&format!("{name} ran on {remote_name}")), st.dim(&r.to_string()));
    Ok(())
}

/// An install whose workspace needs Bit's core aspects linked while Bit's runtime isn't on the machine (an install never
/// downloads it)
fn core_aspects_pending_note() -> &'static str {
    bit_core::cmds!("Bit's core aspects are linked once Bit's runtime is installed: the first build, test or lint does it, or `{BIT} link` now (once per machine)")
}

/// The workspace's own lifecycle scripts that ran (`postinstall`, `prepare` …): one line each; a failed one with the
/// end of its output - the install stands
fn lifecycle_lines(st: &Style, runs: &[bit_core::install::lifecycle::LifecycleRun]) {
    for r in runs {
        let what = format!("{} {}", r.dir, r.scripts.join(", "));
        if r.ok {
            println!(" {} ran {}  {}", st.green("✓"), what, st.dim(&duration(r.took.as_millis())));
            continue;
        }
        println!(" {} {} failed", st.yellow("⚠"), what);
        let lines: Vec<&str> = r.output.lines().collect();
        for l in &lines[lines.len().saturating_sub(15)..] {
            println!("     {}", st.dim(l));
        }
    }
    if runs.iter().any(|r| !r.ok) {
        println!("   {}", st.dim(bit_core::cmds!("the install itself is done; the scripts run again on the next {BIT} install (--ignore-scripts skips them)")));
    }
}

#[cfg(test)]
mod test_failure_tests {
    use super::*;

    /// "bumped as a patch" only for a patch bump of the manifest's version
    #[test]
    fn only_a_patch_bump_is_said_to_be_one() {
        assert!(bumped_as_patch("1.0.0", "1.0.1"));
        assert!(!bumped_as_patch("9.0.0-dev", "9.0.0"));
        assert!(!bumped_as_patch("1.0.0", "1.0.0"));
        assert!(!bumped_as_patch("1.0.0", "2.0.0"));
    }

    /// A peer conflict's row: each env once with every range its versions want, and the `@types/X` rule's scoped
    /// package by its name - never an empty one (its own `@` taken for a version's).
    #[test]
    fn peer_conflict_rows_name_each_env_once() {
        let u = |w: &str, r: &str| (w.to_string(), r.to_string());
        let rows = [u("env teambit.cloud/envs/cloud-react@0.1.12", "^20.12.10"), u("env teambit.cloud/envs/cloud-react@0.1.14", "^22.13.14"), u("env teambit.cloud/envs/cloud-react@0.1.15", "^22.13.14"), u("env teambit.node/node@1.0.1", "^20.12.10")];
        assert_eq!(wanted_by(&rows, false), "teambit.cloud/envs/cloud-react wants ^20.12.10, ^22.13.14 · teambit.node/node wants ^20.12.10");
        let rows = [u("env teambit.design/ui/icon-button@1.1.30", "^6.0.0"), u("@testing-library/jest-dom@6.5.0", "^6.0.0")];
        assert_eq!(wanted_by(&rows, false), "teambit.design/ui/icon-button wants ^6.0.0 · @testing-library/jest-dom wants ^6.0.0");
        assert_eq!(wanted_by(&[u("workspace.jsonc", "^18.0.0")], false), "workspace.jsonc wants ^18.0.0");
        // (verbose: each env version on its own)
        assert_eq!(wanted_by(&rows[1..], true), "@testing-library/jest-dom@6.5.0 wants ^6.0.0");
        let rows = [u("env a/x@1", "^1"), u("env b/y@1", "^1"), u("env c/z@1", "^1")];
        assert_eq!(wanted_by(&rows, false), "a/x wants ^1 · b/y wants ^1 · +1");
    }

    fn conflict(name: &str, chosen: &str, wanted: &[(&str, &str)]) -> Conflict {
        Conflict { name: name.into(), chosen: chosen.into(), unsatisfied: wanted.iter().map(|(w, r)| (w.to_string(), r.to_string())).collect() }
    }

    fn heads(lines: &[PeerLine]) -> Vec<String> {
        lines.iter().filter_map(|l| match l { PeerLine::Warn(h, _) => Some(format!("⚠ {h}")), PeerLine::Quiet(h, _) => Some(format!("◌ {h}")), _ => None }).collect()
    }

    fn rows(lines: &[PeerLine]) -> usize {
        lines.iter().filter(|l| matches!(l, PeerLine::Row(..))).count()
    }

    /// The ⚠ counts the runtime conflicts - every mode the same number, and the list under it (--verbose, or 6 or
    /// fewer) that many rows; the `@types/*` ones are counted apart, never in it (and shown with --verbose only).
    #[test]
    fn the_peer_conflict_count_is_the_list_it_heads() {
        let mut cs: Vec<Conflict> = (0..8).map(|i| conflict(&format!("pkg-{i}"), "2.0.0", &[("env acme.envs/react@1.0.0", "^1.0.0")])).collect();
        cs.extend((0..11).map(|i| conflict(&format!("@types/pkg-{i}"), "2.0.0", &[("env acme.envs/react@1.0.0", "^1.0.0")])));
        let pins = std::collections::HashMap::new();
        for mode in [PeerMode::New, PeerMode::Unchanged, PeerMode::Ci] {
            let h = heads(&peer_conflict_lines(&cs, &pins, mode));
            assert_eq!(h.len(), 1, "{mode:?}: {h:?}");
            assert!(h[0].ends_with("8 peer conflicts"), "{mode:?}: {h:?}");
        }
        let h = heads(&peer_conflict_lines(&cs, &pins, PeerMode::Verbose));
        assert!(h.len() == 2 && h[0].ends_with("8 peer conflicts") && h[1] == "◌ 11 type-only peer mismatches", "{h:?}");
        let verbose = peer_conflict_lines(&cs, &pins, PeerMode::Verbose);
        assert_eq!(rows(&verbose), 8 + 11);
        let new = peer_conflict_lines(&cs, &pins, PeerMode::New);
        assert_eq!(rows(&new), 5);
        assert!(new.contains(&PeerLine::More(format!("+ 3 more  ({BIT} install --verbose)"))), "{new:?}");
        // (6 or fewer: all of them, the count and the rows the same)
        assert_eq!(rows(&peer_conflict_lines(&cs[..6], &pins, PeerMode::New)), 6);
        assert_eq!(rows(&peer_conflict_lines(&cs, &pins, PeerMode::Unchanged)), 0);
    }

    /// Conflicts only over `@types/*` packages: nothing to act on - no ⚠ at all, and nothing printed but with
    /// --verbose, where a quiet note lists them.
    #[test]
    fn type_only_peer_conflicts_are_a_quiet_note() {
        assert!(type_only(&conflict("@types/react", "19.0.0", &[])) && !type_only(&conflict("react", "19.0.0", &[])) && !type_only(&conflict("@testing-library/react", "16.0.0", &[])));
        let cs = [conflict("@types/node", "12.20.4", &[("env acme.envs/react@1.0.0", "^20.12.10")]), conflict("@types/react", "19.0.0", &[("@testing-library/react@16.0.0", "^18.0.0")])];
        let pins = std::collections::HashMap::new();
        for mode in [PeerMode::New, PeerMode::Unchanged, PeerMode::Ci] {
            let lines = peer_conflict_lines(&cs, &pins, mode);
            assert!(lines.is_empty(), "{mode:?}: {lines:?}");
        }
        let lines = peer_conflict_lines(&cs, &pins, PeerMode::Verbose);
        assert!(!lines.iter().any(|l| matches!(l, PeerLine::Warn(..))), "{lines:?}");
        assert_eq!(heads(&lines), vec!["◌ 2 type-only peer mismatches".to_string()]);
        assert_eq!(rows(&lines), 2);
        assert!(peer_conflict_lines(&[], &pins, PeerMode::Verbose).is_empty());
    }

    /// Each runtime conflict's fix: workspace.jsonc's policy line, or the component whose published range is the outlier.
    #[test]
    fn runtime_peer_conflicts_name_their_fix() {
        let env = |r: &str| conflict("react", "19.0.0", &[("env acme.envs/react@1.0.0", r), ("env acme.envs/react@1.1.0", r)]);
        assert_eq!(peer_conflict_fix(&env("^18.0.0"), Some("^19.0.0")), "workspace.jsonc: \"react\": \"^19.0.0\" → \"^18.0.0\"");
        assert_eq!(peer_conflict_fix(&env("^18.0.0"), None), "workspace.jsonc policy: add \"react\": \"^18.0.0\"");
        let two = conflict("react", "19.0.0", &[("env acme.envs/react@1.0.0", "^17.0.0"), ("env acme.envs/node@1.0.0", "^18.0.0")]);
        assert_eq!(peer_conflict_fix(&two, Some("^19.0.0")), "workspace.jsonc: \"react\": \"^19.0.0\" → a range that fits ^17.0.0, ^18.0.0");
        let comp = conflict("@testing-library/jest-dom", "6.5.0", &[("acme.design/navigation/navbar", "5.16.2")]);
        assert_eq!(peer_conflict_fix(&comp, None), "the outlier is acme.design/navigation/navbar's published range 5.16.2 - update that component's dependency");
        let pinned = conflict("react", "18.2.0", &[("workspace.jsonc", "^19.0.0")]);
        assert_eq!(peer_conflict_fix(&pinned, Some("^19.0.0")), "workspace.jsonc's \"react\": \"^19.0.0\" isn't met by 18.2.0 - change the pin to a range 18.2.0 satisfies, or drop it");
        // (in the section: under its row)
        let lines = peer_conflict_lines(&[env("^18.0.0")], &std::collections::HashMap::from([("react".to_string(), "^19.0.0".to_string())]), PeerMode::New);
        assert_eq!(lines[1], PeerLine::Row("react 19.0.0".into(), "acme.envs/react wants ^18.0.0".into()));
        assert_eq!(lines[2], PeerLine::Fix("workspace.jsonc: \"react\": \"^19.0.0\" → \"^18.0.0\"".into()));
    }

    /// The install notes keep each conflict in full: `install --verbose` on an up-to-date workspace (the fast path,
    /// which plans nothing) lists what the last install found, as that install's --verbose would have. An older
    /// bitx's notes (the key only) still match, with nothing to list.
    #[test]
    fn up_to_date_verbose_lists_the_recorded_peer_conflicts() {
        let cs = vec![conflict("react", "19.0.0", &[("env acme.envs/react@1.0.0", "^18.0.0")]), conflict("@types/react", "19.0.0", &[("env acme.envs/react@1.0.0", "^18.0.0")])];
        let notes = PeerNotes::from_json(&serde_json::from_slice(&serde_json::to_vec(&PeerNotes::to_json(&cs)).unwrap()).unwrap());
        assert_eq!(notes.conflicts, cs);
        assert_eq!(notes.key, peer_conflicts_key(&cs));
        let pins = std::collections::HashMap::new();
        assert_eq!(peer_conflict_lines(&notes.conflicts, &pins, PeerMode::Verbose), peer_conflict_lines(&cs, &pins, PeerMode::Verbose));
        assert_eq!(rows(&peer_conflict_lines(&notes.conflicts, &pins, PeerMode::Verbose)), 2);
        let old = PeerNotes::from_json(&serde_json::json!({ "peerConflicts": peer_conflicts_key(&cs) }));
        assert_eq!(old.key, peer_conflicts_key(&cs));
        assert!(old.conflicts.is_empty());
    }

    /// The compile row for components on envs with no env file: the envs each once, no command (none fixes it).
    #[test]
    fn the_no_env_file_row_names_the_envs_without_a_command() {
        let c = |n: &str, env: &str| (bit_core::models::ComponentId::new("acme.design", n), env.to_string());
        let (line, envs) = no_env_file_line(&[c("a", "acme.envs/react"), c("b", "acme.envs/mdx"), c("c", "acme.envs/react")]);
        assert_eq!(line, "3 not compiled: their envs (acme.envs/mdx, acme.envs/react) are aspect-based envs with no env file, which bitx can't load natively yet");
        assert_eq!(envs, vec!["acme.envs/mdx".to_string(), "acme.envs/react".to_string()]);
        let (line, _) = no_env_file_line(&[c("a", "acme.envs/react")]);
        assert_eq!(line, "1 not compiled: its env acme.envs/react is an aspect-based env with no env file, which bitx can't load natively yet");
    }

    /// The closing line of a build with core env or package-script components counts them, never only the time.
    #[test]
    fn a_mixed_build_closes_with_its_counts() {
        let took = std::time::Duration::from_secs(42);
        let t = BuildTotal { components: 5, envs: vec!["cocycles.envs/rust".into(), "acme.envs/node".into(), "acme.envs/node".into()], scripted: 2, tasks: 9, failed: 0 };
        assert_eq!(t.line(took), "5 components built · 2 envs · 2 with their own build script · 9 tasks · 42s");
        let t = BuildTotal { components: 1, envs: Vec::new(), scripted: 1, tasks: 2, failed: 1 };
        assert_eq!(t.line(took), "1 failed of 1 component · 1 with its own build script · 2 tasks · 42s");
        assert_eq!(BuildTotal::default().line(took), "nothing to build · 42s");
    }

    #[test]
    fn an_install_notice_is_information_in_ci() {
        let st = Style { color: false, width: 80 };
        assert_eq!(notice_icon(&st, true), "◌");
        assert_eq!(notice_icon(&st, false), "⚠");
    }
    use bit_core::ci_format::{Annotation, Level};
    use bit_core::test_runner::{CaseResult, FileResult};

    fn note(title: &str, file: Option<&str>, line: Option<u64>, message: &str) -> Annotation {
        Annotation { level: Level::Error, file: file.map(str::to_string), line, col: None, code: None, title: title.into(), message: message.into() }
    }

    #[test]
    fn a_failed_vitest_test_is_named_at_its_file_with_its_assertion() {
        let failures = [note("Test failed · counts a re-added item twice · acme/hooks/use-cart", Some("shop/hooks/use-cart/use-cart.spec.tsx"), Some(31), "AssertionError: expected 2 to be 3 // Object.is equality")];
        let msg = tests_failed_message(&["bitdev.react/react-env@6.0.36"], &failures);
        assert_eq!(
            msg,
            "tests failed: 1 failed test in bitdev.react/react-env@6.0.36\n✗ shop/hooks/use-cart/use-cart.spec.tsx:31 · counts a re-added item twice · acme/hooks/use-cart\n    AssertionError: expected 2 to be 3 // Object.is equality"
        );
    }

    #[test]
    fn a_spec_file_that_could_not_run_is_said_apart_from_failed_tests() {
        let broken = note(&format!("Test failed · {SPEC_COULDNT_RUN} · acme/ribbon"), Some("shop/ui/ribbon/ribbon.spec.tsx"), Some(2), "Cannot find module './ribbon.js'");
        let msg = tests_failed_message(&["teambit.harmony/node"], std::slice::from_ref(&broken));
        assert!(msg.starts_with("tests failed: 1 spec file couldn't run in teambit.harmony/node\n✗ shop/ui/ribbon/ribbon.spec.tsx:2 · "), "{msg}");
        let failed = note("Test failed · adds · acme/x", Some("x/x.spec.ts"), None, "boom");
        let msg = tests_failed_message(&["a", "b"], &[failed, broken]);
        assert!(msg.starts_with("tests failed: 1 failed test, 1 spec file couldn't run in a, b\n"), "{msg}");
    }

    #[test]
    fn the_list_is_capped() {
        let failures: Vec<Annotation> = (0..13).map(|i| note(&format!("Test failed · t{i} · acme/x"), Some("x/x.spec.ts"), Some(i), "Error: no\nsecond\nthird\nfourth\nfifth\nsixth\nseventh")).collect();
        let msg = tests_failed_message(&["env"], &failures);
        assert_eq!(msg.matches("\n✗ ").count(), FAILED_TESTS_SHOWN, "{msg}");
        assert!(msg.ends_with("\n… 3 more in the log"), "{msg}");
        assert!(!msg.contains("seventh"), "each error's first {FAILED_TEST_LINES} lines: {msg}");
    }

    #[test]
    fn without_results_the_runners_are_named() {
        let group = note("Tests failed · env", None, None, "env failed: its output is in the log");
        assert_eq!(tests_failed_message(&["env"], &[group]), "tests failed in env: their output is in the log above");
    }

    #[test]
    fn a_failed_group_says_what_failed() {
        let case = |status: &str| CaseResult { name: "t".into(), status: status.into(), duration: 0.0, failure: None };
        let file = |error: Option<&str>, tests: Vec<CaseResult>| FileResult { path: "/ws/a.spec.ts".into(), start: None, error: error.map(str::to_string), tests, unreported: false };
        assert_eq!(failure_detail(&[file(None, vec![case("passed"), case("failed"), case("failed")])]), "2 failed tests");
        assert_eq!(failure_detail(&[file(Some("Cannot find module"), vec![])]), "1 spec file couldn't run: no tests ran");
        assert_eq!(failure_detail(&[file(None, vec![case("failed")]), file(Some("x"), vec![])]), "1 failed test, 1 spec file couldn't run");
        assert_eq!(failure_detail(&[]), "");
    }
}

#[cfg(test)]
mod install_summary_tests {
    use super::*;

    /// A failed Python install says it failed, and why - not that the projects were installed
    #[test]
    fn a_failed_toolchain_install_says_why() {
        let t = |error: Option<&str>, components| bit_core::install::ToolchainInstall { toolchain: bit_core::toolchain::Toolchain::Python, components, ok: false, up_to_date: false, error: error.map(String::from) };
        assert_eq!(toolchain_failed_line(&t(Some("pip install failed (see its output above)"), 1)), "Python install failed for 1 project: pip install failed (see its output above)");
        assert_eq!(toolchain_failed_line(&t(None, 2)), "Python install failed for 2 projects");
    }

    fn specs(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    /// Peer conflicts in a normal install (new or unchanged, not --verbose, not CI): exactly one ⚠ line, the runtime
    /// conflicts' count; the `@types/*` ones a quiet note.
    #[test]
    fn peer_conflicts_are_one_warning_line() {
        let c = |name: &str| Conflict { name: name.into(), chosen: "2.0.0".into(), unsatisfied: vec![("env acme.envs/react@1.0.0".into(), "^1.0.0".into())] };
        let cs = vec![c("react"), c("react-dom"), c("@types/react"), c("@types/node")];
        let pins = std::collections::HashMap::new();
        for mode in [PeerMode::New, PeerMode::Unchanged] {
            let lines = peer_conflict_lines(&cs, &pins, mode);
            let warns: Vec<&String> = lines.iter().filter_map(|l| if let PeerLine::Warn(h, _) = l { Some(h) } else { None }).collect();
            assert_eq!(warns, vec!["2 peer conflicts"], "{mode:?}: {lines:?}");
        }
    }

    /// The install notes an earlier bitx wrote with a key per conflict (`peerConflictKeys`) read without an error: no
    /// key that matches, nothing to list.
    #[test]
    fn older_per_conflict_install_notes_are_read() {
        let old = PeerNotes::from_json(&serde_json::json!({ "peerConflictKeys": ["0123abcd", "4567ef01"] }));
        assert!(old.key.is_empty());
        assert!(old.conflicts.is_empty());
        assert_ne!(old.key, peer_conflicts_key(&[Conflict { name: "react".into(), chosen: "19.0.0".into(), unsatisfied: Vec::new() }]));
    }

    /// Vulnerabilities: an advisory count per package (never the ids) up to 3 packages; more, one line.
    #[test]
    fn vulnerabilities_are_counted_never_listed() {
        let pkg = |n: &str, v: &str, ids: usize| (n.to_string(), vec![v.to_string()], (0..ids).map(|i| format!("GHSA-{i}")).collect::<Vec<_>>());
        let (head, tail, rows) = vulnerable_lines(&[pkg("axios", "1.7.2", 31), pkg("eventsource", "1.0.7", 1)]);
        assert_eq!(head, "2 new package versions with known vulnerabilities");
        assert_eq!(tail, format!("{BIT} audit for details"));
        assert_eq!(rows, vec![("axios 1.7.2".to_string(), "31 advisories".to_string()), ("eventsource 1.0.7".to_string(), "1 advisory".to_string())]);
        let (head, tail, rows) = vulnerable_lines(&[pkg("a", "1", 1), pkg("b", "1", 2), pkg("c", "1", 3), pkg("d", "1", 4), pkg("e", "1", 5)]);
        assert_eq!(head, "5 packages with known vulnerabilities (a, b, c, +2)");
        assert_eq!(tail, format!("{BIT} audit"));
        assert!(rows.is_empty());
    }

    /// Accepted integrity and install scripts not run: one line each. Integrity names up to 3, scripts name every
    /// package.
    #[test]
    fn integrity_and_scripts_are_one_line() {
        assert_eq!(
            integrity_replaced_line(&specs(&["es5-ext@0.10.64", "es6-symbol@3.1.4"])).0,
            "2 packages' locked integrity replaced by the registry's (es5-ext@0.10.64, es6-symbol@3.1.4)"
        );
        assert_eq!(integrity_replaced_line(&specs(&["x@1.0.0"])).0, "1 package's locked integrity replaced by the registry's (x@1.0.0)");
        let ignored = specs(&["@parcel/watcher@2.6.0", "core-js-pure@3.49.0", "core-js-pure@3.51.0", "core-js@2.6.12", "core-js@3.51.0", "es5-ext@0.10.64", "esbuild@0.14.29"]);
        assert_eq!(scripts_ignored_line(&ignored), ("7 install scripts not run (@parcel/watcher, core-js-pure, core-js, es5-ext, esbuild)".into(), format!("{BIT} install --allow-scripts=<pkg>")));
    }
}
