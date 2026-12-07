//! Detached background work on a workspace's local scope (`refresh-heads` after an offline-first switch,
//! `__complete-fetch` after a lean lane import): the command returns at once and the work finishes behind it.
//!
//! The work holds an exclusive lock on `<scope>/.bitx-background.lock` for as long as it runs, so the next bitx
//! command (or anything else that copies or removes the workspace: `wait`) waits for it instead of racing its
//! writes. On unix the spawning command takes the lock before the spawn and hands it to the child as its stdin -
//! the lock belongs to the open file, which the child keeps until it exits - so there is no moment between the
//! spawn and the child's start where the scope looks idle.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `<scope>/<this>`: locked while background work writes the scope.
pub const LOCK_FILE: &str = ".bitx-background.lock";

/// How long a command waits for background work before going ahead anyway (a hung network fetch never blocks the
/// workspace for good).
const MAX_WAIT: Duration = Duration::from_secs(60);

/// Start `bitx <args>` detached in `workspace_root`, holding the background lock of `scope` until it exits.
pub fn spawn(workspace_root: &Path, scope: &Path, args: &[&std::ffi::OsStr]) -> std::io::Result<()> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(args).current_dir(workspace_root).stdout(Stdio::null()).stderr(Stdio::null());
    bit_core::program::pass_to(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // its own process group: a ctrl-c in the terminal doesn't stop it
        cmd.process_group(0);
        match lock(scope) {
            // the child's stdin is the locked file: the lock lives as long as the child
            Some(f) => cmd.stdin(f),
            None => cmd.stdin(Stdio::null()),
        };
    }
    #[cfg(not(unix))]
    {
        // (the child takes the lock itself: `hold`)
        let _ = scope;
        cmd.stdin(Stdio::null());
    }
    cmd.spawn().map(drop)
}

/// In the background child: keep the lock for the rest of the process. On unix it already holds it (its stdin);
/// elsewhere it takes it now.
pub fn hold(scope: &Path) -> Option<File> {
    #[cfg(unix)]
    {
        let _ = scope;
        None
    }
    #[cfg(not(unix))]
    lock(scope)
}

/// Wait until no background work writes `scope` (up to [`MAX_WAIT`]).
pub fn wait(scope: &Path) {
    // no lock file: background work never ran here
    let Ok(f) = OpenOptions::new().read(true).write(true).open(scope.join(LOCK_FILE)) else { return };
    let _ = acquire(&f);
}

/// The background lock of `scope`, taken (waiting up to [`MAX_WAIT`] for work holding it); None when the scope
/// is gone or the wait ran out.
fn lock(scope: &Path) -> Option<File> {
    let f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(scope.join(LOCK_FILE)).ok()?;
    acquire(&f).then_some(f)
}

/// Lock `f` exclusively, polling so the wait stays bounded.
fn acquire(f: &File) -> bool {
    let started = Instant::now();
    loop {
        match f.try_lock() {
            Ok(()) => return true,
            Err(TryLockError::WouldBlock) if started.elapsed() < MAX_WAIT => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return false,
        }
    }
}
