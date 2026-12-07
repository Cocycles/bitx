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
    detach(&mut cmd);
    cmd.spawn().map(drop)
}

/// On Windows, `cmd` detached from this process: a console of its own, hidden (`CREATE_NO_WINDOW`: the console tools
/// it runs - node, git - share it instead of each opening a window, as they would under `DETACHED_PROCESS`, which has
/// none), its own process group, and none of this process's standard handles inherited - a caller reading bitx's output through a pipe (`execSync('bitx status --json')`)
/// would otherwise wait for the child to end too. (Its own stdio is set explicitly by the caller.) Elsewhere nothing:
/// the caller sets its process group and stdio.
pub fn detach(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        type Handle = *mut core::ffi::c_void;
        extern "system" {
            fn GetStdHandle(which: u32) -> Handle;
            fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
        }
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const HANDLE_FLAG_INHERIT: u32 = 0x1;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE: not inheritable (the children bitx starts later still
        // get them - std duplicates an inherited handle for each child)
        for which in [-10i32, -11, -12] {
            unsafe {
                let h = GetStdHandle(which as u32);
                if !h.is_null() && h as isize != -1 {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = cmd;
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
