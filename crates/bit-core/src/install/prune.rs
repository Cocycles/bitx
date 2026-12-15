//! Keeping `~/.bitx` from growing without bound: what bitx keeps there that nothing uses any more goes.
//!
//! - **the package store** (`~/.bitx/store/v1`): an entry no install has used for [`DEFAULT_MAX_AGE_DAYS`] days
//!   (an install records each package it uses: `Store::has_and_mark`), unless one of the current runtime projects
//!   (`~/.bitx/runtime`) installed it - their packages are the ones every workspace links;
//! - **earlier runtime generations** (`~/.bitx/runtime`): a project this bitx doesn't use (an older default preview
//!   revision or core templates revision, another Bit runtime version), once nothing has used it for
//!   [`RUNTIME_GRACE_DAYS`] days (an IDE's older bitx may still use one) - at once with `bitx store prune`;
//! - **leftovers** of interrupted work: a download's or a runtime install's temporary directory, an entry moved aside
//!   for removal.
//!
//! An entry is renamed out of the way before it's removed: a process stopped part-way (the background pruning dies
//! with its bitx) never leaves a store entry that looks complete but is half gone. The workspaces' own node_modules
//! hold their packages' files themselves (APFS clones on macOS, hard links elsewhere), so pruning the store never
//! breaks an installed workspace: a later install downloads what it needs again.
//!
//! [`prune_if_due`] runs it inline at the end of an install, at most once a day and on one slice of the store at a
//! time (as Node's compile cache is pruned: `env_host`), `bitx store prune` all of it on demand. `BITX_STORE_PRUNE=0` turns the automatic pruning off; `BITX_STORE_MAX_AGE_DAYS` sets the age.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use serde::Serialize;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Store entries no install used for this many days go
pub const DEFAULT_MAX_AGE_DAYS: u64 = 30;
/// An earlier runtime generation nothing used for this many days goes (automatic pruning)
pub const RUNTIME_GRACE_DAYS: u64 = 7;
/// A leftover temporary directory this old is an interrupted process's, not one at work
const LEFTOVER_AGE: Duration = Duration::from_secs(60 * 60);

pub struct PruneOptions {
    /// store entries unused for longer go
    pub max_age: Duration,
    /// earlier runtime generations unused for longer go (zero: all of them)
    pub runtime_grace: Duration,
    /// report what would go, remove nothing
    pub dry_run: bool,
}

impl PruneOptions {
    /// The automatic pruning's: `BITX_STORE_MAX_AGE_DAYS` (default 30) and a week for runtime generations.
    pub fn automatic() -> Self {
        PruneOptions {
            max_age: max_age_from_env(),
            runtime_grace: Duration::from_secs(RUNTIME_GRACE_DAYS * DAY.as_secs()),
            dry_run: false,
        }
    }
}

/// `BITX_STORE_MAX_AGE_DAYS`, else [`DEFAULT_MAX_AGE_DAYS`]
pub fn max_age_from_env() -> Duration {
    let days = std::env::var("BITX_STORE_MAX_AGE_DAYS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MAX_AGE_DAYS);
    Duration::from_secs(days.saturating_mul(DAY.as_secs()))
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneReport {
    /// store entries removed (or, dry, that would be)
    pub store_entries: usize,
    pub store_bytes: u64,
    /// store entries kept: used recently, or a current runtime project's
    pub store_kept: usize,
    /// runtime projects removed (their directory names)
    pub runtime_projects: Vec<String>,
    pub runtime_bytes: u64,
    /// leftover temporary directories removed
    pub leftovers: usize,
    pub leftover_bytes: u64,
    pub dry_run: bool,
}

impl PruneReport {
    pub fn bytes(&self) -> u64 {
        self.store_bytes + self.runtime_bytes + self.leftover_bytes
    }
}

/// The package store's base directory (`BITX_STORE`, else the config's `package-manager.cache`, else `~/.bitx/store`)
fn store_base() -> PathBuf {
    crate::platform::store_dir()
}

/// How many slices the daily pruning splits the store into (by its entries' two-hex-digit directory): each day's pruning
/// looks at one, so it stays well under a second on a store of tens of thousands of packages (all of it, cold, took
/// ~8 s) - every entry is looked at every [`STORE_SLICES`] days, well within [`DEFAULT_MAX_AGE_DAYS`].
pub const STORE_SLICES: u8 = 16;

/// The daily pruning, inline, at the end of an install: at most once a day (a stamp in the store), the earlier runtime
/// generations nothing used for a week, and one slice of the store ([`STORE_SLICES`], the next one each day). Off with
/// `BITX_STORE_PRUNE=0`. None when it didn't run; what it removed otherwise (also logged).
pub fn prune_if_due() -> Option<PruneReport> {
    if std::env::var("BITX_STORE_PRUNE").is_ok_and(|v| v == "0") {
        return None;
    }
    let base = store_base();
    let stamp = base.join(".pruned");
    if age(&stamp).is_some_and(|a| a < DAY) || !base.is_dir() {
        return None;
    }
    // (the slice: the stamp's content, the next one written)
    let slice = fs::read_to_string(&stamp)
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .unwrap_or(0)
        % STORE_SLICES;
    let _ = fs::write(&stamp, ((slice + 1) % STORE_SLICES).to_string());
    let opts = PruneOptions::automatic();
    let mut r = PruneReport::default();
    prune_runtime(
        &crate::ui::runtime::runtime_dir(),
        &crate::ui::runtime::current_projects(),
        &opts,
        &mut r,
    );
    let live = runtime_packages(
        &crate::ui::runtime::runtime_dir(),
        &crate::ui::runtime::current_projects(),
    );
    prune_store_slice(
        &base.join("v1"),
        &live,
        &opts,
        &mut r,
        Some((slice, STORE_SLICES)),
    );
    log_pruned(&r);
    Some(r)
}

/// What a pruning removed, in bitx's log (nothing when it removed nothing)
fn log_pruned(r: &PruneReport) {
    if r.bytes() > 0 || r.store_entries + r.runtime_projects.len() + r.leftovers > 0 {
        crate::progress::log(&format!(
            "pruned ~/.bitx: {} store entries, {} earlier runtimes ({}), {} leftovers - {} bytes",
            r.store_entries,
            r.runtime_projects.len(),
            r.runtime_projects.join(", "),
            r.leftovers,
            r.bytes()
        ));
    }
}

/// The automatic pruning ([`PruneOptions::automatic`]) of everything at once, what it removed written to bitx's log.
pub fn prune_and_log() {
    match prune(&PruneOptions::automatic()) {
        Ok(r) => log_pruned(&r),
        Err(e) => crate::progress::log(&format!("pruning ~/.bitx: {e:#}")),
    }
}

/// Prunes the package store and the runtime projects (see the module's doc).
pub fn prune(opts: &PruneOptions) -> Result<PruneReport> {
    let mut r = PruneReport {
        dry_run: opts.dry_run,
        ..Default::default()
    };
    // the runtime first: a generation it removes no longer keeps its packages in the store
    prune_runtime(
        &crate::ui::runtime::runtime_dir(),
        &crate::ui::runtime::current_projects(),
        opts,
        &mut r,
    );
    let live = runtime_packages(
        &crate::ui::runtime::runtime_dir(),
        &crate::ui::runtime::current_projects(),
    );
    prune_store(&store_base().join("v1"), &live, opts, &mut r);
    Ok(r)
}

/// Seconds since `p` was modified
fn age(p: &Path) -> Option<Duration> {
    fs::symlink_metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
}

/// The bytes of the files under `p` (each file counted once per path: hard links and clones share their disk blocks,
/// so this is what's reclaimed at most)
fn size_of(p: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(p) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| size_of(&e.path()))
        .sum()
}

/// Removes `p` (a directory, or a link): renamed out of the way first (`<name>.trash-<id>`), so it's gone from its
/// place at once, whatever happens to the removal after. Returns its size.
fn remove(p: &Path) -> Option<u64> {
    let name = p.file_name()?.to_string_lossy().into_owned();
    let meta = fs::symlink_metadata(p).ok()?;
    let size = if meta.file_type().is_symlink() {
        0
    } else {
        size_of(p)
    };
    if meta.file_type().is_symlink() || meta.is_file() {
        return fs::remove_file(p)
            .ok()
            .map(|()| size)
            .or_else(|| fs::remove_dir(p).ok().map(|()| size));
    }
    let aside = p.with_file_name(format!("{name}.trash-{}", uuid::Uuid::new_v4().simple()));
    fs::rename(p, &aside).ok()?;
    let _ = fs::remove_dir_all(&aside);
    Some(size)
}

/// A temporary or moved-aside name: an interrupted download's (`<entry>.tmp<id>`), a runtime install's
/// (`<project>.tmp-<id>`, `<project>.old-<id>`), or anything pruning moved aside (`.trash-<id>`).
fn is_leftover(name: &str) -> bool {
    name.contains(".tmp") || name.contains(".trash-") || name.contains(".old-")
}

/// The integrities (as store paths: `<algo>/<xx>/<rest>`) of the packages the current runtime uses: every integrity
/// its projects' bit.lock records, and the packages this bitx pins in the store itself
/// ([`crate::ui::runtime::STORE_PINS`]: the prebuilt UI and preview runtime, the schema extractor's TypeScript - by
/// their recorded integrity, so `bitx store install-runtime`'s are kept however long nothing used them).
fn runtime_packages(runtime: &Path, current: &[String]) -> HashSet<PathBuf> {
    fn collect(v: &serde_json::Value, out: &mut HashSet<PathBuf>) {
        match v {
            serde_json::Value::String(i) if i.starts_with("sha512-") || i.starts_with("sha1-") => {
                if let Ok((algo, hex)) = super::registry::integrity_digest(i) {
                    if hex.len() > 2 {
                        out.insert(Path::new(algo).join(&hex[..2]).join(&hex[2..]));
                    }
                }
            }
            serde_json::Value::Object(m) => m.values().for_each(|v| collect(v, out)),
            serde_json::Value::Array(a) => a.iter().for_each(|v| collect(v, out)),
            _ => {}
        }
    }
    let mut out = HashSet::new();
    for name in current {
        if let Ok(v) = crate::workspace::manifest::read_lock_value(&runtime.join(name)) {
            collect(&v, &mut out);
        }
    }
    for (_, (name, version)) in crate::ui::runtime::STORE_PINS {
        if let Some(i) = super::registry::cached_integrity(name, version) {
            collect(&serde_json::Value::String(i), &mut out);
        }
    }
    out
}

/// The runtime projects that aren't `current` (an earlier generation, by its name's kind) and nothing used for
/// `runtime_grace`, and the leftovers of interrupted runtime installs - each with its project's install lock held,
/// so an install at work (its `.tmp-` directory) is never touched.
fn prune_runtime(runtime: &Path, current: &[String], opts: &PruneOptions, r: &mut PruneReport) {
    let Ok(entries) = fs::read_dir(runtime) else {
        return;
    };
    let mut entries: Vec<(String, PathBuf)> = entries
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    entries.sort();
    for (name, path) in entries {
        if name.ends_with(".lock") || name.starts_with('.') {
            continue;
        }
        let leftover = is_leftover(&name);
        let project = if leftover {
            name.split(".tmp-")
                .next()
                .and_then(|n| n.split(".old-").next())
                .and_then(|n| n.split(".trash-").next())
                .unwrap_or(&name)
        } else {
            name.as_str()
        };
        if !leftover
            && (current.iter().any(|c| c == &name)
                || !crate::ui::runtime::PROJECT_PREFIXES
                    .iter()
                    .any(|p| name.starts_with(p)))
        {
            continue;
        }
        if leftover {
            if age(&path).is_none_or(|a| a < LEFTOVER_AGE) {
                continue;
            }
        } else {
            // the last time anything used it: this bitx's marker, else when it was installed or last changed
            let used = [
                path.join(crate::ui::runtime::LAST_USED_MARKER),
                path.join("bit.lock"),
                path.join("node_modules"),
                path.clone(),
            ]
            .iter()
            .filter_map(|p| age(p))
            .min();
            if used.is_some_and(|a| a < opts.runtime_grace) {
                continue;
            }
        }
        // (an install of the same project at work holds its lock: left alone)
        let lock_path = runtime.join(format!("{project}.lock"));
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .ok();
        if lock.as_ref().is_some_and(|f| f.try_lock().is_err()) {
            continue;
        }
        let size = if opts.dry_run {
            Some(size_of(&path))
        } else {
            remove(&path)
        };
        let Some(size) = size else { continue };
        if leftover {
            r.leftovers += 1;
            r.leftover_bytes += size;
        } else {
            r.runtime_projects.push(name.clone());
            r.runtime_bytes += size;
            if !opts.dry_run {
                drop(lock);
                let _ = fs::remove_file(&lock_path);
            }
        }
    }
}

/// Once a runtime project (`project`, in [`crate::ui::runtime::runtime_dir`]) installed - complete, its install lock
/// held - its earlier generations go at once: the projects of its kind ([`crate::ui::runtime::PROJECT_PREFIXES`])
/// at an older version or revision (`default-preview-1.0.10` once `default-preview-1.0.10-2` is installed,
/// `bit-2.2.164` once `bit-2.2.164-2` is) that this bitx doesn't use, unless something uses one: its install lock is
/// held, or a running process has files open in it, runs from it or works in it ([`in_use`]). One in use is left to
/// the daily pruning (a week after its last use). Each is renamed aside, then removed (a link: only the link). What
/// went is logged; returns their names.
pub fn remove_earlier_generations(project: &Path) -> Vec<String> {
    let (Some(runtime), Some(name)) = (
        project.parent(),
        project
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
    ) else {
        return Vec::new();
    };
    remove_earlier_generations_in(runtime, &name, &crate::ui::runtime::current_projects())
}

fn remove_earlier_generations_in(
    runtime: &Path,
    installed: &str,
    current: &[String],
) -> Vec<String> {
    let Some(kind) = crate::ui::runtime::PROJECT_PREFIXES
        .iter()
        .find(|p| installed.starts_with(*p))
    else {
        return Vec::new();
    };
    let newer = generation(&installed[kind.len()..]);
    let candidates: Vec<(String, PathBuf)> = fs::read_dir(runtime)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(n, p)| {
            n.starts_with(kind)
                && n != installed
                && !current.contains(n)
                && !is_leftover(n)
                && !n.ends_with(".lock")
                && p.is_dir()
                && generation(&n[kind.len()..]) < newer
        })
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let users = Users::now();
    let mut removed = Vec::new();
    for (name, path) in candidates {
        let lock_path = runtime.join(format!("{name}.lock"));
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .ok();
        if lock.as_ref().is_some_and(|f| f.try_lock().is_err()) {
            crate::progress::log(&format!(
                "runtime: kept the earlier {name}: its install lock is held"
            ));
            continue;
        }
        if let Some(why) = users.in_use(&path) {
            crate::progress::log(&format!("runtime: kept the earlier {name}: {why} (the daily pruning removes it once unused)"));
            continue;
        }
        let Some(size) = remove(&path) else { continue };
        drop(lock);
        let _ = fs::remove_file(&lock_path);
        crate::progress::log(&format!(
            "runtime: removed the earlier {name} ({size} bytes), {installed} installed"
        ));
        removed.push(name);
    }
    removed
}

/// Why `dir` is in use, when a running process uses it (None: nothing found using it): has files in it open (its
/// working directory, its executable too), or was started from it or names it. What install's update of Bit's runtime,
/// and the removal of earlier runtime generations, check first.
pub fn in_use(dir: &Path) -> Option<String> {
    Users::now().in_use(dir)
}

/// A running process as a person knows it: the bitx (or bit) command it runs under - itself or the parent that
/// started it, as `bitx run <app>` starts Node - and the folder it works in (`~` for home): "bitx run community-cloud
/// in ~/Bit/bit-cloud". None when the process can't be read (it exited, another user's).
fn describe_process(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let ps = |pid: u32, field: &str| -> Option<String> {
        let o = std::process::Command::new("ps")
            .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
    };
    let is_bitx = |args: &str| {
        let exe = args.split_whitespace().next().unwrap_or("");
        let name = Path::new(exe)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        matches!(name.trim_end_matches(".exe"), "bitx" | "bit")
    };
    let own = ps(pid, "args")?;
    let parent = ps(pid, "ppid")
        .and_then(|p| p.parse::<u32>().ok())
        .and_then(|pp| ps(pp, "args"));
    let args = if is_bitx(&own) {
        own
    } else {
        parent.filter(|a| is_bitx(a)).unwrap_or(own)
    };
    let mut words: Vec<&str> = args.split_whitespace().collect();
    if let Some(first) = words.first().copied() {
        words[0] = Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(first);
    }
    let command: String = words.join(" ").chars().take(80).collect();
    // the folder: lsof's cwd entry (`-Fn`: `n<path>`)
    let cwd = std::process::Command::new("lsof")
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .find_map(|l| l.strip_prefix('n').map(String::from))
        })
        .filter(|c| c != "/");
    let home = std::env::var("HOME").unwrap_or_default();
    let cwd = cwd.map(|c| {
        if !home.is_empty() && c.starts_with(&home) {
            format!("~{}", &c[home.len()..])
        } else {
            c
        }
    });
    Some(match cwd {
        Some(c) => format!("{command} in {c}"),
        None => command,
    })
}

/// A project name's version and revision past its kind's prefix (`1.0.10-2` → [1, 0, 10, 2]), compared part by part
fn generation(suffix: &str) -> Vec<u64> {
    suffix
        .split(['.', '-'])
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

/// `root` and every process descending from it, from (pid, parent pid) pairs.
fn own_tree(root: u32, procs: &[(u32, u32)]) -> HashSet<u32> {
    let mut tree: HashSet<u32> = HashSet::from([root]);
    loop {
        let before = tree.len();
        for (pid, ppid) in procs {
            if tree.contains(ppid) && *pid != 0 {
                tree.insert(*pid);
            }
        }
        if tree.len() == before {
            return tree;
        }
    }
}

/// The running processes, as far as this machine tells: their command lines (`ps`), and the files they have open,
/// their working directories and executables among them (`lsof`; on Linux without it, `/proc`).
struct Users {
    args: Vec<String>,
    /// (the process's pid - 0 when unknown -, a file it has open)
    open: Vec<(u32, PathBuf)>,
}

impl Users {
    fn now() -> Self {
        let run = |cmd: &str, args: &[&str]| {
            std::process::Command::new(cmd)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        // (pid, parent, command line) of each process
        let table: Vec<(u32, u32, String)> = run("ps", &["-axo", "pid=,ppid=,args="])
            .map(|t| {
                t.lines()
                    .filter_map(|l| {
                        let mut it = l.trim_start().splitn(2, char::is_whitespace);
                        let pid = it.next()?.parse().ok()?;
                        let rest = it.next()?.trim_start();
                        let mut it = rest.splitn(2, char::is_whitespace);
                        let ppid = it.next()?.parse().ok()?;
                        Some((pid, ppid, it.next().unwrap_or("").trim_start().to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        // this bitx and what it started (a child it's still waiting on, a tool its env host runs) don't hold anything
        // against it: only other processes count
        let own = own_tree(
            std::process::id(),
            &table.iter().map(|(p, pp, _)| (*p, *pp)).collect::<Vec<_>>(),
        );
        let args = table
            .iter()
            .filter(|(p, _, _)| !own.contains(p))
            .map(|(_, _, a)| a.clone())
            .collect();
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        // (lsof -F: a `p<pid>` line, then `n<name>` for each of that process's files)
        let mut open: Vec<(u32, PathBuf)> = run("lsof", &["-n", "-P", "-Fpn"])
            .map(|t| {
                let mut pid = 0;
                t.lines()
                    .filter_map(|l| {
                        if let Some(p) = l.strip_prefix('p') {
                            pid = p.parse().unwrap_or(0);
                            None
                        } else {
                            l.strip_prefix('n').map(|n| (pid, PathBuf::from(n)))
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        #[cfg(target_os = "linux")]
        if open.is_empty() {
            for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
                let p = e.path();
                let pid: u32 = e.file_name().to_string_lossy().parse().unwrap_or(0);
                open.extend(
                    ["cwd", "exe"]
                        .iter()
                        .filter_map(|l| fs::read_link(p.join(l)).ok())
                        .map(|f| (pid, f)),
                );
                open.extend(
                    fs::read_dir(p.join("fd"))
                        .into_iter()
                        .flatten()
                        .flatten()
                        .filter_map(|f| fs::read_link(f.path()).ok())
                        .map(|f| (pid, f)),
                );
            }
        }
        open.retain(|(pid, _)| !own.contains(pid));
        Users { args, open }
    }

    /// Why `dir` is in use (None: nothing found using it): a process started from it or naming it, or with a file in
    /// it open (its working directory too). Compared by real path and by the path as given.
    fn in_use(&self, dir: &Path) -> Option<String> {
        use crate::platform::Canonical;
        let real = dir.canonical().unwrap_or_else(|_| dir.to_path_buf());
        let roots = [real.clone(), dir.to_path_buf()];
        let under = |p: &Path| roots.iter().any(|r| p.starts_with(r));
        if let Some((pid, p)) = self.open.iter().find(|(_, p)| under(p)) {
            return Some(
                describe_process(*pid)
                    .unwrap_or_else(|| format!("a running process has {} open", p.display())),
            );
        }
        let names: Vec<String> = roots
            .iter()
            .map(|r| r.to_string_lossy().into_owned())
            .collect();
        self.args
            .iter()
            .find(|a| {
                a.split_whitespace().any(|tok| {
                    names.iter().any(|n| {
                        tok.starts_with(n.as_str())
                            && tok[n.len()..]
                                .chars()
                                .next()
                                .is_none_or(|c| c == '/' || c == std::path::MAIN_SEPARATOR)
                    })
                })
            })
            .map(|a| {
                format!(
                    "a running process uses it ({})",
                    a.chars().take(120).collect::<String>()
                )
            })
    }
}

/// The store entries (`<v1>/<algo>/<xx>/<rest>`) no install used for `max_age`, but `live` ones, and leftovers.
fn prune_store(v1: &Path, live: &HashSet<PathBuf>, opts: &PruneOptions, r: &mut PruneReport) {
    prune_store_slice(v1, live, opts, r, None);
}

/// [`prune_store`] of the entries under the two-hex-digit directories `n` with `n % count == index` (`slice`), or all
fn prune_store_slice(
    v1: &Path,
    live: &HashSet<PathBuf>,
    opts: &PruneOptions,
    r: &mut PruneReport,
    slice: Option<(u8, u8)>,
) {
    let in_slice = |prefix: &str| {
        slice.is_none_or(|(index, count)| {
            u8::from_str_radix(prefix, 16).map_or(index == 0, |n| n % count == index)
        })
    };
    for algo in fs::read_dir(v1).into_iter().flatten().flatten() {
        let algo_name = algo.file_name();
        for prefix in fs::read_dir(algo.path()).into_iter().flatten().flatten() {
            if !in_slice(&prefix.file_name().to_string_lossy()) {
                continue;
            }
            for entry in fs::read_dir(prefix.path()).into_iter().flatten().flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_leftover(&name) {
                    if age(&path).is_some_and(|a| a >= LEFTOVER_AGE) {
                        if let Some(size) = if opts.dry_run {
                            Some(size_of(&path))
                        } else {
                            remove(&path)
                        } {
                            r.leftovers += 1;
                            r.leftover_bytes += size;
                        }
                    }
                    continue;
                }
                let key = Path::new(&algo_name).join(prefix.file_name()).join(&name);
                // (when an install last used it: its completion marker's time, which installs rewrite)
                let stale = |p: &Path| age(&p.join(".complete")).is_some_and(|a| a > opts.max_age);
                if live.contains(&key) || !stale(&path) {
                    r.store_kept += 1;
                    continue;
                }
                // (looked at again right before: an install that just used it keeps it)
                let removed = if opts.dry_run {
                    Some(size_of(&path))
                } else if stale(&path) {
                    remove(&path)
                } else {
                    None
                };
                match removed {
                    Some(size) => {
                        r.store_entries += 1;
                        r.store_bytes += size;
                    }
                    None => r.store_kept += 1,
                }
            }
            // (only when emptied)
            if !opts.dry_run {
                let _ = fs::remove_dir(prefix.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_tree_is_its_root_and_every_descendant() {
        let procs = [(10, 1), (11, 10), (12, 11), (13, 1), (14, 13)];
        assert_eq!(own_tree(10, &procs), HashSet::from([10, 11, 12]));
    }

    /// bitx's own child (a `node --version`, a tool it runs) working in a runtime directory doesn't make the directory
    /// in use: bitx would otherwise put off its own update.
    #[cfg(unix)]
    #[test]
    fn this_processs_own_children_dont_hold_a_directory() {
        let dir = std::env::temp_dir().join(format!("bitx-in-use-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .current_dir(&dir)
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let found = in_use(&dir);
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(found, None);
    }

    /// `p` (a file or a directory) last modified `days` ago
    fn set_age(p: &Path, days: u64) {
        let t = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
        open_for_times(p)
            .set_modified(t)
            .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    }

    /// `p` opened to set its times. Windows opens a directory only with FILE_FLAG_BACKUP_SEMANTICS, and setting a time
    /// needs FILE_WRITE_ATTRIBUTES (a plain write or read open of a directory is "Access is denied"); elsewhere a
    /// directory opens read-only, a file for writing.
    fn open_for_times(p: &Path) -> fs::File {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            fs::OpenOptions::new()
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(p)
                .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
        }
        #[cfg(not(windows))]
        {
            if p.is_dir() {
                fs::File::open(p)
            } else {
                fs::OpenOptions::new().write(true).open(p)
            }
            .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
        }
    }

    /// The test helper sets a directory's age, as the tests need, on every platform (Windows refused to open one).
    #[test]
    fn a_directorys_age_can_be_set() {
        let d = tmp();
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("sub/f"), b"x").unwrap();
        set_age(&d.join("sub"), 10);
        set_age(&d.join("sub/f"), 10);
        for p in [d.join("sub"), d.join("sub/f")] {
            assert!(age(&p).is_some_and(|a| a > 9 * DAY), "{}", p.display());
        }
        fs::remove_dir_all(&d).unwrap();
    }

    /// `prune_runtime`, again while one of `held` (projects whose lock this test held and dropped) is left - for at
    /// most 10 s, into the same report. A flock belongs to the open file, not the descriptor, and a process another
    /// test thread spawns at that moment gets a copy of every descriptor until its exec closes them (close-on-exec):
    /// for a few ms after the drop the lock can still be held, by that half-started child. An install's lock in
    /// another process - what pruning looks for - has no such window: only a lock held in the pruning process itself.
    fn prune_runtime_once_released(
        rt: &Path,
        current: &[String],
        opts: &PruneOptions,
        r: &mut PruneReport,
        held: &[&Path],
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            prune_runtime(rt, current, opts, r);
            if held.iter().all(|p| !p.exists()) || std::time::Instant::now() > deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-prune-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A store entry: `<v1>/sha512/<xx>/<rest>` with a file and its completion marker, last used `days` ago.
    fn entry(v1: &Path, hex: &str, days: u64) -> PathBuf {
        let p = v1.join("sha512").join(&hex[..2]).join(&hex[2..]);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("index.js"), vec![b'x'; 1000]).unwrap();
        fs::write(p.join(".complete"), b"").unwrap();
        set_age(&p.join(".complete"), days);
        p
    }

    /// Entries no install used for longer than the age go, a recent one stays, a current runtime project's stays
    /// however old, and an interrupted download's temporary directory goes; a dry run removes nothing.
    #[test]
    fn the_store_keeps_what_is_used_and_the_runtimes_packages() {
        let v1 = tmp();
        let old = entry(&v1, "aa11", 40);
        let recent = entry(&v1, "aa22", 2);
        let runtime_pkg = entry(&v1, "bb33", 90);
        let partial = v1.join("sha512/aa/11.tmp0123");
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("x"), b"x").unwrap();
        set_age(&partial, 1);
        let live: HashSet<PathBuf> = [Path::new("sha512/bb/33").to_path_buf()].into();
        let opts = |dry_run| PruneOptions {
            max_age: 30 * DAY,
            runtime_grace: 7 * DAY,
            dry_run,
        };

        let mut dry = PruneReport::default();
        prune_store(&v1, &live, &opts(true), &mut dry);
        assert_eq!((dry.store_entries, dry.leftovers), (1, 1));
        assert!(
            old.exists() && partial.exists(),
            "a dry run removes nothing"
        );

        let mut r = PruneReport::default();
        prune_store(&v1, &live, &opts(false), &mut r);
        assert_eq!(r.store_entries, 1);
        assert!(r.store_bytes >= 1000, "{r:?}");
        assert_eq!(r.store_kept, 2);
        assert_eq!(r.leftovers, 1);
        assert!(!old.exists() && !partial.exists());
        assert!(recent.join("index.js").exists() && runtime_pkg.join("index.js").exists());
        // nothing moved aside is left behind
        let left: Vec<String> = fs::read_dir(v1.join("sha512/aa"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, vec!["22".to_string()]);
        fs::remove_dir_all(&v1).unwrap();
    }

    /// The daily pruning looks at one slice of the store at a time (by the entries' two-hex-digit directory): an old
    /// entry in another slice stays until that slice's day; all the slices together are the whole store.
    #[test]
    fn the_daily_pruning_takes_one_slice_of_the_store() {
        let v1 = tmp();
        let a = entry(&v1, &format!("00{}", "1".repeat(126)), 60);
        let b = entry(&v1, &format!("01{}", "2".repeat(126)), 60);
        let c = entry(&v1, &format!("10{}", "3".repeat(126)), 60);
        let opts = PruneOptions {
            max_age: 30 * DAY,
            runtime_grace: 7 * DAY,
            dry_run: false,
        };
        let mut r = PruneReport::default();
        // slice 0 of 16: directories 0x00 and 0x10
        prune_store_slice(&v1, &HashSet::new(), &opts, &mut r, Some((0, STORE_SLICES)));
        assert_eq!(r.store_entries, 2);
        assert!(!a.exists() && !c.exists() && b.exists());
        prune_store_slice(&v1, &HashSet::new(), &opts, &mut r, Some((1, STORE_SLICES)));
        assert!(!b.exists());
        fs::remove_dir_all(&v1).unwrap();
    }

    /// A store entry an install just used (its marker rewritten by `has_and_mark`) isn't pruned however old it was.
    #[test]
    fn an_entry_used_again_is_kept() {
        let base = tmp();
        let store = super::super::registry::Store {
            root: base.join("v1"),
        };
        // sha512 of nothing in particular: any well-formed integrity
        let integrity = &format!("sha512-{}g==", "q".repeat(85));
        let p = store.path_for(integrity).unwrap();
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join(".complete"), b"").unwrap();
        set_age(&p.join(".complete"), 60);
        assert!(store.has_and_mark(integrity));
        let mut r = PruneReport::default();
        prune_store(
            &store.root,
            &HashSet::new(),
            &PruneOptions {
                max_age: 30 * DAY,
                runtime_grace: 7 * DAY,
                dry_run: false,
            },
            &mut r,
        );
        assert_eq!((r.store_entries, r.store_kept), (0, 1));
        assert!(p.join(".complete").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    /// The runtime's earlier generations go once unused for the grace period - the current ones never, and not what
    /// isn't a runtime project; a leftover of an interrupted install goes unless an install holds its project's lock.
    #[test]
    fn earlier_runtime_generations_go() {
        let rt = tmp();
        let project = |name: &str, days: u64| {
            let p = rt.join(name);
            fs::create_dir_all(p.join("node_modules/pkg")).unwrap();
            fs::write(p.join("node_modules/pkg/index.js"), vec![b'x'; 500]).unwrap();
            fs::write(p.join("bit.lock"), "{}").unwrap();
            for q in [
                p.join("node_modules/pkg/index.js"),
                p.join("bit.lock"),
                p.join("node_modules/pkg"),
                p.join("node_modules"),
                p.clone(),
            ] {
                set_age(&q, days);
            }
            p
        };
        let current = vec![
            "bit-2.2.164".to_string(),
            "default-preview-1.0.10-2".to_string(),
            "generators-2.2.164-2".to_string(),
        ];
        for c in &current {
            project(c, 100);
        }
        let old_preview = project("default-preview-1.0.10", 30);
        let old_generators = project("generators-2.2.164", 30);
        let recent_other = project("bit-2.3.0", 2);
        let foreign = project("something-else", 100);
        let interrupted = project("bit-2.2.164.tmp-0011", 1);
        let busy = project("default-preview-1.0.10-2.tmp-0022", 1);
        let busy_lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(rt.join("default-preview-1.0.10-2.lock"))
            .unwrap();
        busy_lock.lock().unwrap();

        let mut r = PruneReport::default();
        prune_runtime(
            &rt,
            &current,
            &PruneOptions {
                max_age: 30 * DAY,
                runtime_grace: 7 * DAY,
                dry_run: false,
            },
            &mut r,
        );
        assert_eq!(
            r.runtime_projects,
            vec![
                "default-preview-1.0.10".to_string(),
                "generators-2.2.164".to_string()
            ]
        );
        assert!(r.runtime_bytes >= 1000);
        assert_eq!(r.leftovers, 1);
        assert!(!old_preview.exists() && !old_generators.exists() && !interrupted.exists());
        assert!(recent_other.exists() && foreign.exists() && busy.exists());
        assert!(current
            .iter()
            .all(|c| rt.join(c).join("node_modules/pkg/index.js").exists()));

        // `bitx store prune`: every earlier generation, recent or not
        drop(busy_lock);
        let mut r = PruneReport::default();
        prune_runtime_once_released(
            &rt,
            &current,
            &PruneOptions {
                max_age: 30 * DAY,
                runtime_grace: Duration::ZERO,
                dry_run: false,
            },
            &mut r,
            &[&busy],
        );
        assert_eq!(r.runtime_projects, vec!["bit-2.3.0".to_string()]);
        assert!(
            !busy.exists(),
            "no longer held: an interrupted install's leftover"
        );
        assert!(foreign.exists());
        fs::remove_dir_all(&rt).unwrap();
    }

    /// The packages a current runtime project's bit.lock records are the store paths kept.
    #[test]
    fn runtime_packages_come_from_their_lock() {
        let rt = tmp();
        fs::create_dir_all(rt.join("bit-2.2.164")).unwrap();
        // sha512-AAAA… decodes to zero bytes: hex "0000…"
        let integrity = format!("sha512-{}", "A".repeat(86) + "==");
        // (as bitx writes it: a comment line first; the integrity both in an entry and in the integrity map)
        let lock = serde_json::json!({ "packages": { "resolved": { "a@1.0.0": { "integrity": integrity } }, "integrity": { "a@1.0.0": integrity } } });
        fs::write(
            rt.join("bit-2.2.164/bit.lock"),
            format!("# Generated by bitx\n{lock}"),
        )
        .unwrap();
        fs::create_dir_all(rt.join("bit-2.0.0")).unwrap();
        fs::write(
            rt.join("bit-2.0.0/bit.lock"),
            serde_json::json!({ "x": { "integrity": "sha1-AAAAAAAAAAAAAAAAAAAAAAAAAAA=" } })
                .to_string(),
        )
        .unwrap();
        let live = runtime_packages(&rt, &["bit-2.2.164".to_string()]);
        // (the store pins this machine's registry cache knows are in it too: only what the locks decide is asserted)
        assert!(live.contains(&Path::new("sha512").join("00").join("0".repeat(126))));
        assert!(
            !live.iter().any(|p| p.starts_with("sha1")),
            "a runtime that isn't current kept its packages: {live:?}"
        );
        fs::remove_dir_all(&rt).unwrap();
    }

    /// A runtime project installed: its earlier generations nothing uses go at once (renamed aside, then removed; a
    /// link only as a link), not a newer one, not another kind's, not the current ones, not leftovers or locks.
    #[test]
    fn an_installed_generation_removes_the_earlier_ones() {
        let rt = tmp();
        let project = |name: &str| {
            fs::create_dir_all(rt.join(name).join("node_modules/pkg")).unwrap();
            fs::write(rt.join(name).join("node_modules/pkg/index.js"), "x").unwrap();
        };
        for n in [
            "default-preview-1.0.10",
            "default-preview-1.0.9-3",
            "default-preview-1.0.10-2",
            "default-preview-1.0.11",
            "generators-2.2.164",
            "bit-2.2.164",
            "bit-2.2.164-2",
        ] {
            project(n);
        }
        fs::write(rt.join("default-preview-1.0.10.lock"), "").unwrap();
        fs::create_dir_all(rt.join("default-preview-1.0.8.old-abc")).unwrap();
        // (one the harness or a user linked in: only the link goes)
        let elsewhere = tmp();
        fs::create_dir_all(elsewhere.join("node_modules")).unwrap();
        crate::platform::link_dir_absolute(&elsewhere, &rt.join("default-preview-1.0.7")).unwrap();
        let current = vec![
            "bit-2.2.164-2".to_string(),
            "default-preview-1.0.10-2".to_string(),
            "generators-2.2.164".to_string(),
        ];
        let mut removed = remove_earlier_generations_in(&rt, "default-preview-1.0.10-2", &current);
        removed.sort();
        assert_eq!(
            removed,
            vec![
                "default-preview-1.0.10",
                "default-preview-1.0.7",
                "default-preview-1.0.9-3"
            ]
        );
        let left: HashSet<String> = fs::read_dir(&rt)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        for kept in [
            "default-preview-1.0.10-2",
            "default-preview-1.0.11",
            "generators-2.2.164",
            "bit-2.2.164",
            "bit-2.2.164-2",
            "default-preview-1.0.8.old-abc",
        ] {
            assert!(left.contains(kept), "{kept} went: {left:?}");
        }
        assert!(!left.iter().any(|n| n.contains(".trash-")), "{left:?}");
        assert!(!left.contains("default-preview-1.0.10.lock"));
        assert!(
            elsewhere.join("node_modules").exists(),
            "the link's target was removed"
        );
        // Bit's runtime: bit-2.2.164 once bit-2.2.164-2 is installed
        assert_eq!(
            remove_earlier_generations_in(&rt, "bit-2.2.164-2", &current),
            vec!["bit-2.2.164"]
        );
        fs::remove_dir_all(&rt).unwrap();
        fs::remove_dir_all(&elsewhere).unwrap();
    }

    /// An earlier generation something uses - a process working in it, or its install lock held - is kept; the daily
    /// pruning removes it once it's unused.
    #[cfg(unix)]
    #[test]
    fn an_earlier_generation_in_use_is_kept_and_pruned_later() {
        let rt = tmp();
        for n in [
            "default-preview-1.0.10",
            "default-preview-1.0.10-2",
            "generators-2.2.163",
        ] {
            fs::create_dir_all(rt.join(n).join("node_modules")).unwrap();
        }
        let current = vec![
            "default-preview-1.0.10-2".to_string(),
            "generators-2.2.164".to_string(),
        ];
        // a stand-in for an app running from it: a process whose working directory is in it - another process's, not
        // this one's child (bitx's own children never count): started by a shell that leaves it behind
        let out = std::process::Command::new("sh")
            .args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!"])
            .current_dir(rt.join("default-preview-1.0.10/node_modules"))
            .output()
            .unwrap();
        let user: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        // (ps and lsof see it once it runs)
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            remove_earlier_generations_in(&rt, "default-preview-1.0.10-2", &current).is_empty()
        );
        assert!(rt.join("default-preview-1.0.10").exists());
        // its install lock held
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(rt.join("generators-2.2.163.lock"))
            .unwrap();
        lock.lock().unwrap();
        assert!(remove_earlier_generations_in(&rt, "generators-2.2.164", &current).is_empty());
        assert!(rt.join("generators-2.2.163").exists());
        drop(lock);

        unsafe {
            libc::kill(user, libc::SIGKILL);
        }
        // (gone from ps and lsof)
        std::thread::sleep(Duration::from_millis(300));
        let mut r = PruneReport::default();
        prune_runtime_once_released(
            &rt,
            &current,
            &PruneOptions {
                max_age: DAY,
                runtime_grace: Duration::ZERO,
                dry_run: false,
            },
            &mut r,
            &[&rt.join("generators-2.2.163")],
        );
        r.runtime_projects.sort();
        assert_eq!(
            r.runtime_projects,
            vec!["default-preview-1.0.10", "generators-2.2.163"]
        );
        assert!(!rt.join("default-preview-1.0.10").exists());
        fs::remove_dir_all(&rt).unwrap();
    }
}
