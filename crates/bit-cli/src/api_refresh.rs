//! `bitx status` never waits for the workspace's TypeScript: it shows the API verdicts TypeScript gave an earlier run
//! (the cache under `<scope>/cache/api-types/`) and syntax's for the rest, and starts `bitx __api-types-refresh`
//! detached to judge those and cache the verdicts - the next status shows TypeScript's.
//!
//! The refresh only reads the workspace and the scope's objects and writes caches (the verdicts, each written to a
//! temporary file and renamed into place): not the scope's objects, index or refs. So it doesn't take the background
//! lock other commands wait on (`crate::background`), only its own (`<scope>/.bitx-api-refresh.lock`, outside the
//! caches pruning or `clear-cache` removes), which keeps a second refresh from starting while one runs. On unix the
//! spawning status takes that lock and hands it to the child as its stdin - the lock lives as long as the child, with
//! no moment where none holds it. The components it judges are in `<scope>/.bitx-api-refresh.ids` (a file, not the
//! command line: Windows limits its length) until it ends - what a status run meanwhile reads to tell which of its
//! components that refresh covers.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Result;
use bit_core::models::ComponentId;
use bit_core::workspace::Workspace;

/// Whether status uses the background refresh on this platform. Not on Windows yet: until it's verified on a Windows
/// runner, status there judges with TypeScript itself, as before (`StatusReport::with_judged_api`).
pub const SUPPORTED: bool = cfg!(not(windows));

/// The hidden command the refresh runs as.
pub const COMMAND: &str = "__api-types-refresh";

/// `<scope>/<this>`: locked while a refresh runs.
pub const LOCK_FILE: &str = ".bitx-api-refresh.lock";

/// `<scope>/<this>`: the ids the running refresh judges, one a line.
const IDS_FILE: &str = ".bitx-api-refresh.ids";

fn lock_path(scope: &Path) -> PathBuf {
    scope.join(LOCK_FILE)
}

fn ids_path(scope: &Path) -> PathBuf {
    scope.join(IDS_FILE)
}

/// Whether a status may start the refresh: not in CI (no process left behind a CI step: there, syntax's verdicts
/// stand) - `CI` or a provider's own variable (Jenkins, Azure Pipelines and TeamCity don't set `CI`), not redirected
/// output alone: an IDE or a script running status still gets the refresh - not under `BITX_NO_BACKGROUND=1`, and not
/// when the cache is off (`BITX_NO_CACHE=1`: nothing it judges would be kept).
pub fn enabled() -> bool {
    if !SUPPORTED {
        return false;
    }
    let set = |k: &str| std::env::var(k).is_ok_and(|v| !v.is_empty() && v != "false" && v != "0");
    let ci = bit_core::ci_format::detect_from(|k| std::env::var(k).ok(), true).is_some();
    !ci && !set("BITX_NO_BACKGROUND")
        && !bit_core::workspace::stat_cache::no_cache()
        && !bit_core::read_only::on()
}

/// What `spawn` did: the components a refresh judges now (one it started, or one already running), or None when
/// none may run (`enabled`).
pub struct Refresh {
    pub covered: BTreeSet<String>,
}

/// Starts the refresh of `ids`' verdicts detached, unless one is running already - then it says what that one covers
/// (the rest wait for a later status). None when no refresh may run.
pub fn spawn(ws: &Workspace, ids: &BTreeSet<ComponentId>) -> Option<Refresh> {
    if !enabled() {
        return None;
    }
    if ids.is_empty() {
        return Some(Refresh {
            covered: BTreeSet::new(),
        });
    }
    let none = || {
        Some(Refresh {
            covered: BTreeSet::new(),
        })
    };
    let Ok(lock) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(&ws.scope_path))
    else {
        return none();
    };
    match lock.try_lock() {
        Ok(()) => {}
        // one is running: it judges what it was started with; a later status starts another for what's left
        Err(TryLockError::WouldBlock) => {
            let covered = std::fs::read_to_string(ids_path(&ws.scope_path))
                .unwrap_or_default()
                .lines()
                .map(String::from)
                .collect();
            return Some(Refresh { covered });
        }
        Err(_) => return none(),
    }
    let list: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    let ids_file = ids_path(&ws.scope_path);
    let tmp = ids_file.with_extension(format!("tmp-{}", std::process::id()));
    if std::fs::write(&tmp, list.join("\n"))
        .and_then(|_| std::fs::rename(&tmp, &ids_file))
        .is_err()
    {
        let _ = std::fs::remove_file(&tmp);
        return none();
    }
    let Ok(exe) = std::env::current_exe() else {
        return none();
    };
    let mut cmd = Command::new(exe);
    cmd.arg(COMMAND)
        .current_dir(&ws.root)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    bit_core::program::pass_to(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // its own process group: a ctrl-c in the terminal doesn't stop it
        cmd.process_group(0);
        // the child's stdin is the locked file: the lock lives as long as the child
        cmd.stdin(lock);
    }
    #[cfg(not(unix))]
    {
        // (the child takes the lock itself: released here first)
        drop(lock);
        cmd.stdin(Stdio::null());
    }
    #[cfg(windows)]
    detach(&mut cmd);
    match cmd.spawn() {
        #[allow(unused_mut)]
        Ok(mut child) => {
            // (not unix: the lock was released for the child to take - status returns once it holds it, so whatever
            // runs next sees the refresh running, not a moment where none holds the lock)
            #[cfg(not(unix))]
            wait_until_taken(&ws.scope_path, &mut child);
            bit_core::progress::log(&format!("status: {} components' API verdicts judged by TypeScript in the background (pid {})", list.len(), child.id()));
            Some(Refresh {
                covered: list.into_iter().collect(),
            })
        }
        Err(e) => {
            bit_core::progress::log(&format!(
                "status: the API verdicts' background refresh couldn't start: {e}"
            ));
            let _ = std::fs::remove_file(&ids_file);
            none()
        }
    }
}

/// On Windows, the refresh detached from this status (only here: `SUPPORTED` is false there until it's verified on a
/// Windows runner, and other background work keeps `crate::background`'s spawn): a console of its own, hidden
/// (`CREATE_NO_WINDOW`: node shares it instead of opening a window, as it would under `DETACHED_PROCESS`), its own
/// process group, and none of this process's standard handles inherited - a caller reading status's output through a
/// pipe (`execSync('bitx status --json')`) would otherwise wait for the refresh to end too. (Children started later
/// still get them: std duplicates an inherited handle for each child.)
#[cfg(windows)]
fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    bit_core::platform::keep_std_handles_from_children();
}

/// Not unix: wait (up to 5 s) until the refresh just started holds the lock, or has ended.
#[cfg(not(unix))]
fn wait_until_taken(scope: &Path, child: &mut std::process::Child) {
    let Ok(f) = OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path(scope))
    else {
        return;
    };
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(5) {
        match f.try_lock() {
            Err(TryLockError::WouldBlock) => return,
            // free: the child hasn't taken it yet (released at once, for it to)
            Ok(()) => {
                let _ = f.unlock();
            }
            Err(_) => return,
        }
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Not unix: the refresh lock, taken - retrying for a few seconds (the spawning status checks it's taken, briefly
/// taking it itself) - or None when another refresh holds it.
#[cfg(not(unix))]
fn take_lock(scope: &Path) -> Result<Option<File>> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(scope))?;
    let started = std::time::Instant::now();
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(Some(f)),
            Err(TryLockError::WouldBlock)
                if started.elapsed() < std::time::Duration::from_secs(5) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            Err(_) => return Ok(None),
        }
    }
}

/// `bitx __api-types-refresh`: the TypeScript verdicts of the components in the ids file judged and cached, at a low
/// priority. Prints nothing (its output goes nowhere).
pub fn run() -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    // on unix the lock is already held (stdin); elsewhere it's taken now - or another refresh runs, and this one ends
    let _lock: Option<File> = {
        #[cfg(unix)]
        {
            None
        }
        #[cfg(not(unix))]
        {
            match take_lock(&ws.scope_path)? {
                Some(f) => Some(f),
                None => return Ok(()),
            }
        }
    };
    // behind whatever the user runs next
    #[cfg(unix)]
    unsafe {
        libc::nice(10);
    }
    let ids_file = ids_path(&ws.scope_path);
    let r = judge(&ws, &std::fs::read_to_string(&ids_file).unwrap_or_default());
    // (done: a status no longer reads these as covered)
    let _ = std::fs::remove_file(&ids_file);
    r
}

fn judge(ws: &Workspace, ids: &str) -> Result<()> {
    let started = std::time::Instant::now();
    let wanted: BTreeSet<&str> = ids
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let ids: Vec<ComponentId> = ws
        .bitmap()?
        .entries
        .iter()
        .map(|e| e.id())
        .filter(|id| wanted.contains(id.to_string().as_str()))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let mut changes = bit_core::api::workspace_changes(ws, &ids)?;
    let pass = bit_core::api::refine_reviews_for_cache(ws, &mut changes);
    bit_core::progress::log(&format!(
        "api types: background refresh of {} components in {:?} ({} verdicts from TypeScript{})",
        ids.len(),
        started.elapsed(),
        pass.refined,
        pass.skipped
            .as_deref()
            .map(|s| format!("; {s}"))
            .unwrap_or_default()
    ));
    Ok(())
}
