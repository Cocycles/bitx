//! A process-wide read-only mode, for a command that only looks (`bitx graph`): the workspace's status and graph
//! are worked out without writing anything in the workspace or its local scope - no `.bitmap` / `bit.lock` sync
//! with the scope (status keeps it in memory), no stat cache, and objects fetched from remotes go to a temporary
//! store the local scope reads through (crate::repo), removed when the command ends. Off unless a command turns it
//! on; the other commands write as they always do.

use std::path::PathBuf;
use std::sync::OnceLock;

static OVERLAY: OnceLock<PathBuf> = OnceLock::new();

/// Read-only mode on, for the rest of the process; the temporary object store goes when the guard drops.
pub struct Guard(Option<PathBuf>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(dir) = &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Turn read-only mode on.
pub fn enable() -> Guard {
    let dir = std::env::temp_dir().join(format!("bitx-read-only-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple()));
    if OVERLAY.set(dir.join("objects")).is_err() {
        return Guard(None);
    }
    Guard(Some(dir))
}

pub fn on() -> bool {
    OVERLAY.get().is_some()
}

/// Where objects go in read-only mode, and where the local scope reads what it doesn't have.
pub(crate) fn objects() -> Option<&'static PathBuf> {
    OVERLAY.get()
}

static SETTLE_IN_MEMORY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A release pull request's soft tags already released are settled where the workspace's bitmap is read
/// (`Workspace::bitmap`): settling is never a reason to write bit.lock - so a fresh clone of a repository whose
/// release pull request merged keeps a clean bit.lock through status, list, impact and import (the next release
/// pull request carries it settled). A command that writes bit.lock for its own reasons (tag, install, recover)
/// writes it settled. Off for CI runs, which settle on disk and report what they settled. Narrower than
/// [`enable`]: objects are still fetched into the local scope, and the command's other writes happen as usual.
pub fn settle_in_memory() {
    SETTLE_IN_MEMORY.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether released soft tags are settled in memory only: [`settle_in_memory`], or read-only mode.
pub fn settles_in_memory() -> bool {
    on() || SETTLE_IN_MEMORY.load(std::sync::atomic::Ordering::Relaxed)
}
