//! Detached background work on a workspace's local scope (`refresh-heads` after an offline-first switch,
//! `__complete-fetch` after a lean lane import): the command returns at once and the work finishes behind it.
//!
//! The work holds an exclusive lock on `<scope>/.bitx-background.lock` for as long as it runs, so the next bitx
//! command (or anything else that copies or removes the workspace: `wait`) waits for it instead of racing its
//! writes. On unix the spawning command takes the lock before the spawn and hands it to the child as its stdin -
//! the lock belongs to the open file, which the child keeps until it exits - so there is no moment between the
//! spawn and the child's start where the scope looks idle.
//!
//! On Windows a lock can't be handed over that way: a `LockFileEx` lock belongs to the file object *and* the
//! process that took it, an inherited handle doesn't make the child its owner, and the lock goes when the parent
//! exits. So the child takes the lock itself (`hold`) and says so through a pipe the parent gave it as its stdin;
//! the spawning command waits for that before it returns (bounded, as any lock wait), so again no command after
//! it sees the scope idle while the work hasn't started.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// `<scope>/<this>`: locked while background work writes the scope.
pub const LOCK_FILE: &str = ".bitx-background.lock";

/// How long a command waits for background work before going ahead anyway (a hung network fetch never blocks the
/// workspace for good).
const MAX_WAIT: Duration = Duration::from_secs(60);

/// Set on a background child that reports through its stdin (a pipe's write end) once it holds the lock (Windows).
#[cfg(not(unix))]
const READY_ENV: &str = "BITX_BACKGROUND_READY_PIPE";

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
    // the child takes the lock itself (`hold`) and writes a byte into its stdin, this pipe, once it holds it
    let ready = {
        let _ = scope;
        match std::io::pipe() {
            Ok((reader, writer)) => {
                cmd.stdin(writer).env(READY_ENV, "1");
                Some(reader)
            }
            Err(_) => {
                cmd.stdin(Stdio::null());
                None
            }
        }
    };
    // (detached: its own lines go into the log under its pid)
    let child = bit_core::diag::proc::spawn(&mut cmd)?;
    bit_core::progress::debug(&format!("background: started {} (pid {})", bit_core::diag::proc::describe(&cmd), child.id()));
    // (the pipe's write end in `cmd` closed: the read sees the end if the child exits without a word)
    drop(cmd);
    #[cfg(not(unix))]
    if let Some(reader) = ready {
        wait_until_held(reader, child.id());
    }
    drop(child);
    Ok(())
}

/// Wait until the background child says it holds the lock (or gave up on it, or exited), up to a little more than
/// it waits for the lock itself.
#[cfg(not(unix))]
fn wait_until_held(mut reader: std::io::PipeReader, pid: u32) {
    use std::io::Read;
    let (tx, rx) = std::sync::mpsc::channel();
    // (a thread: a pipe read has no timeout; one still blocked when this command exits goes with it)
    std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        let _ = tx.send(reader.read(&mut byte).map(|n| n == 1).unwrap_or(false));
    });
    match rx.recv_timeout(MAX_WAIT + Duration::from_secs(5)) {
        Ok(true) => {}
        Ok(false) => bit_core::progress::debug(&format!("background: pid {pid} ended before it held the lock")),
        Err(_) => bit_core::progress::debug(&format!("background: pid {pid} didn't take the lock in time")),
    }
}

/// In the background child: keep the lock for the rest of the process. On unix it already holds it (its stdin);
/// elsewhere it takes it now, then tells the spawning command, which waits for that.
pub fn hold(scope: &Path) -> Option<File> {
    #[cfg(unix)]
    {
        // (its pid in the file, for a command waiting on it to name: the spawning command wrote its own)
        let _ = std::fs::write(scope.join(LOCK_FILE), std::process::id().to_string());
        None
    }
    #[cfg(not(unix))]
    {
        let held = lock(scope);
        // (taken or given up: either way the spawning command stops waiting)
        if std::env::var_os(READY_ENV).is_some() {
            tell_spawner();
        }
        held
    }
}

/// One byte into this process' stdin, the write end of the spawning command's pipe (`spawn`).
#[cfg(windows)]
fn tell_spawner() {
    use std::io::Write;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    let handle = std::io::stdin().as_raw_handle();
    if handle.is_null() {
        return;
    }
    // SAFETY: the handle is this process' stdin, valid for its lifetime; `ManuallyDrop` leaves it open
    let mut pipe = std::mem::ManuallyDrop::new(unsafe { File::from_raw_handle(handle) });
    let _ = pipe.write_all(b"1");
}

#[cfg(all(not(unix), not(windows)))]
fn tell_spawner() {}

/// Wait until no background work writes `scope` (up to [`MAX_WAIT`]).
pub fn wait(scope: &Path) {
    // no lock file: background work never ran here
    let path = scope.join(LOCK_FILE);
    let Ok(f) = OpenOptions::new().read(true).write(true).open(&path) else { return };
    let _ = acquire(&f, &path, false);
}

/// The background lock of `scope`, taken (waiting up to [`MAX_WAIT`] for work holding it); None when the scope
/// is gone or the wait ran out.
fn lock(scope: &Path) -> Option<File> {
    let path = scope.join(LOCK_FILE);
    let f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).ok()?;
    acquire(&f, &path, true).then_some(f)
}

/// Lock `f` (`path`) exclusively, polling so the wait stays bounded; a wait is logged with the holder.
/// `record_holder`: the lock is kept (this pid written into it), not only waited for.
fn acquire(f: &File, path: &Path, record_holder: bool) -> bool {
    bit_core::diag::lock::flock_with(f, path, "the scope's background lock", Some(MAX_WAIT), record_holder, || {}).unwrap_or(false)
}
