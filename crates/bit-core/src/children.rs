//! Child processes that mustn't outlive bitx (preview servers): bitx registers them, and its signal handlers stop
//! them before it exits. A closed terminal (SIGHUP) or a plain `kill` (SIGTERM) used to end `bitx start` alone,
//! leaving its dev servers building and serving on their own - one ran for 13 days at four cores.
//! Signal-safe: fixed atomic slots, no allocation, `kill(2)` only.

use std::sync::atomic::{AtomicI32, Ordering};

const SLOTS: usize = 128;
static CHILDREN: [AtomicI32; SLOTS] = [const { AtomicI32::new(0) }; SLOTS];

/// `pid` is stopped when bitx is (until `unregister`)
pub fn register(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else { return };
    if pid > 0 {
        register_slot(pid);
    }
}

/// `pid` exited (or bitx stopped it): never signalled again - its pid may be another process's by then
pub fn unregister(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else { return };
    for slot in &CHILDREN {
        let _ = slot.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// The process group `pgid` (a child started as its own group's leader - out of the terminal's foreground group, so a
/// Ctrl-C reaches bitx alone) is stopped, every process in it, when bitx is (until `unregister_group`)
pub fn register_group(pgid: u32) {
    let Ok(pgid) = i32::try_from(pgid) else {
        return;
    };
    if pgid > 0 {
        register_slot(-pgid);
    }
}

/// The group `pgid` is gone (or bitx stopped it): never signalled again
pub fn unregister_group(pgid: u32) {
    let Ok(pgid) = i32::try_from(pgid) else {
        return;
    };
    for slot in &CHILDREN {
        let _ = slot.compare_exchange(-pgid, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

fn register_slot(v: i32) {
    for slot in &CHILDREN {
        if slot
            .compare_exchange(0, v, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return;
        }
    }
}

/// How long registered children get after the SIGTERM before they're killed
const GRACE_MS: u32 = 3000;

/// SIGTERM to every registered child, and to every process of each registered group (a negative slot is a group:
/// `kill(-pgid)`); what's still there [`GRACE_MS`] later gets SIGKILL. A Node app whose startup blocks its event loop
/// never runs its SIGTERM handler, and outlived bitx, reparented. Async-signal-safe (for bitx's signal handlers):
/// `kill(2)`, `waitpid(2)` and `nanosleep(2)` only.
#[cfg(unix)]
pub fn terminate_all() {
    for slot in &CHILDREN {
        let pid = slot.load(Ordering::SeqCst);
        if pid != 0 {
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }
    let alive = |v: i32| unsafe {
        // (a child that exited is reaped first: a zombie still answers kill(0); a group's leader is the group's id)
        let leader = v.abs();
        if libc::waitpid(leader, std::ptr::null_mut(), libc::WNOHANG) == leader && v > 0 {
            return false;
        }
        libc::kill(v, 0) == 0
    };
    let mut waited = 0;
    while waited < GRACE_MS
        && CHILDREN
            .iter()
            .any(|s| s.load(Ordering::SeqCst) != 0 && alive(s.load(Ordering::SeqCst)))
    {
        let pause = libc::timespec {
            tv_sec: 0,
            tv_nsec: 50_000_000,
        };
        unsafe {
            libc::nanosleep(&pause, std::ptr::null_mut());
        }
        waited += 50;
    }
    for slot in &CHILDREN {
        let pid = slot.load(Ordering::SeqCst);
        if pid != 0 && alive(pid) {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

/// `cmd`, a process meant to run long (an app, a dev server, the env host), started so that it and everything it starts
/// can be stopped together: its own process group on Unix (out of the terminal's foreground group: a Ctrl-C reaches
/// bitx, which stops the group). Register it after the spawn with [`register_tree`].
pub fn own_tree(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// `child` (started with [`own_tree`]) and everything it starts are stopped when bitx is, however bitx ends: its
/// group on Unix (see [`terminate_all`]); on Windows a job of its own that the OS ends with bitx's process
pub fn register_tree(child: &std::process::Child) {
    #[cfg(unix)]
    register_group(child.id());
    #[cfg(windows)]
    win_job::contain(child);
}

/// `pid`'s tree (see [`register_tree`]) is done with, or bitx stopped it: what it left running (a daemon a script
/// started) is no longer stopped with bitx
pub fn unregister_tree(pid: u32) {
    #[cfg(unix)]
    unregister_group(pid);
    #[cfg(windows)]
    win_job::release(pid);
    #[cfg(not(any(unix, windows)))]
    let _ = pid;
}

/// Kills `child` and everything it started: its group on Unix (started with [`own_tree`]), its job on Windows
/// (registered with [`register_tree`]; else `taskkill /T`)
pub fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Ok(pgid) = i32::try_from(child.id()) {
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    if !win_job::terminate(child.id()) {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// Runs `cmd` (an app: `bitx run`) as a tree of its own that's stopped with bitx (see [`register_tree`]), and waits
/// for it. On a terminal it keeps the keyboard: its group becomes the terminal's foreground, as a shell's job does -
/// stdin, Ctrl-C and Ctrl-Z go to it - and bitx takes the terminal back when it exits, or when it's suspended (bitx
/// suspends itself along with it, and hands the terminal back on `fg`). The terminal is only ever taken back from the
/// app's group: a bitx continued in the background (`bg`) leaves it with whoever has it - the shell - or the shell
/// would be left without its terminal (bash exits then). Without a terminal it runs detached, its stdin closed.
/// Windows has no groups: stdin stays, the job does the stopping.
pub fn run_tree(cmd: &mut std::process::Command) -> std::io::Result<std::process::ExitStatus> {
    #[cfg(unix)]
    {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        let fg = unsafe { libc::isatty(0) == 1 && libc::tcgetpgrp(0) == libc::getpgrp() };
        own_tree(cmd);
        if fg {
            // (in the child, before it runs: the terminal is its group's from its first read - the parent's handover
            // below may come after. SIGTTOU ignored meanwhile: a background group's tcsetpgrp would stop it)
            unsafe {
                cmd.pre_exec(|| {
                    let prev = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
                    libc::setpgid(0, 0);
                    libc::tcsetpgrp(0, libc::getpid());
                    libc::signal(libc::SIGTTOU, prev);
                    Ok(())
                });
            }
        } else {
            cmd.stdin(std::process::Stdio::null());
        }
        let child = crate::diag::proc::spawn(cmd)?;
        let pid = child.id() as i32;
        register_group(child.id());
        let tracked = crate::diag::proc::track(cmd, child.id());
        // while the app has the terminal bitx is a background group: SIGTTOU ignored, so a line bitx writes meanwhile
        // doesn't stop it (a terminal set to `stty tostop`). (After the spawn: the app doesn't inherit it.)
        let ttou = if fg {
            Some(unsafe { libc::signal(libc::SIGTTOU, libc::SIG_IGN) })
        } else {
            None
        };
        // whether bitx gave the app the terminal and has been in the foreground since (not suspended, not `bg`)
        let mut handed = false;
        if fg {
            give_terminal(pid);
            handed = true;
        }
        let status = loop {
            let mut st = 0;
            let r = unsafe { libc::waitpid(pid, &mut st, if fg { libc::WUNTRACED } else { 0 }) };
            if r == -1 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                unregister_group(child.id());
                if let Some(prev) = ttou {
                    unsafe { libc::signal(libc::SIGTTOU, prev) };
                }
                return Err(e);
            }
            if libc::WIFSTOPPED(st) {
                // suspended (Ctrl-Z): bitx too, the terminal back with the shell's job when the app had it; continued,
                // the app is too - in the foreground again unless bitx was continued in the background (`bg`)
                if handed && unsafe { libc::tcgetpgrp(0) } == pid {
                    give_terminal(unsafe { libc::getpgrp() });
                }
                handed = false;
                unsafe {
                    libc::kill(libc::getpid(), libc::SIGSTOP);
                    if libc::tcgetpgrp(0) == libc::getpgrp() {
                        give_terminal(pid);
                        handed = true;
                    }
                    libc::kill(-pid, libc::SIGCONT);
                }
                continue;
            }
            break std::process::ExitStatus::from_raw(st);
        };
        // the terminal back from the app's group - which may be gone, a terminal's foreground then naming no group
        if handed {
            let owner = unsafe { libc::tcgetpgrp(0) };
            let gone = owner > 0
                && unsafe { libc::kill(-owner, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            if owner == pid || gone {
                give_terminal(unsafe { libc::getpgrp() });
            }
        }
        if let Some(prev) = ttou {
            unsafe { libc::signal(libc::SIGTTOU, prev) };
        }
        unregister_group(child.id());
        tracked.finish(&status);
        // (reaped above: nothing for the handle to wait for)
        drop(child);
        Ok(status)
    }
    #[cfg(not(unix))]
    {
        let mut child = crate::diag::proc::spawn(cmd)?;
        register_tree(&child);
        let tracked = crate::diag::proc::track(cmd, child.id());
        let status = child.wait();
        unregister_tree(child.id());
        if let Ok(s) = &status {
            tracked.finish(s);
        }
        status
    }
}

/// The terminal (stdin's) to the process group `pgid`; SIGTTOU ignored for it (bitx may be in the background then)
#[cfg(unix)]
fn give_terminal(pgid: i32) {
    unsafe {
        let prev = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::tcsetpgrp(0, pgid);
        libc::signal(libc::SIGTTOU, prev);
    }
}

/// Windows: a Ctrl-C reaches every process of the console, bitx's children too; this gives the contained ones (see
/// [`register_tree`]) up to the grace period to run their exit hooks before bitx exits and their jobs end them
#[cfg(windows)]
pub fn wait_for_contained() {
    win_job::wait_empty(std::time::Duration::from_millis(GRACE_MS as u64));
}

/// A job object per registered tree: `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so the OS ends what's in it when bitx's
/// process ends, however it ends; `JOB_OBJECT_LIMIT_BREAKAWAY_OK`, so a process started with `CREATE_BREAKAWAY_FROM_JOB`
/// leaves the job. Few openers ask for that (`cmd /c start` and the `open` packages don't): a browser a dev server
/// opens that way is in the job, and ends with bitx. A child is assigned right after it starts (the standard library
/// has no suspended start: a process it starts within that moment isn't in the job).
#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::sync::Mutex;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimit {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimit {
        basic: BasicLimit,
        io: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }
    #[repr(C)]
    #[derive(Default)]
    struct BasicAccounting {
        total_user_time: i64,
        total_kernel_time: i64,
        this_period_total_user_time: i64,
        this_period_total_kernel_time: i64,
        total_page_fault_count: u32,
        total_processes: u32,
        active_processes: u32,
        total_terminated_processes: u32,
    }
    const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: i32 = 1;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const JOB_OBJECT_LIMIT_BREAKAWAY_OK: u32 = 0x800;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: i32,
            info: *mut c_void,
            len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn QueryInformationJobObject(
            job: *mut c_void,
            class: i32,
            info: *mut c_void,
            len: u32,
            returned: *mut u32,
        ) -> i32;
        fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    /// each registered tree's root pid and its job's handle (as an address: a raw pointer isn't Send)
    static JOBS: Mutex<Vec<(u32, usize)>> = Mutex::new(Vec::new());

    fn set_flags(job: *mut c_void, flags: u32) {
        let mut info = ExtendedLimit::default();
        info.basic.limit_flags = flags;
        unsafe {
            SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                &mut info as *mut _ as *mut c_void,
                std::mem::size_of::<ExtendedLimit>() as u32,
            );
        }
    }

    pub fn contain(child: &std::process::Child) {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if job.is_null() {
                return;
            }
            set_flags(
                job,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            );
            if AssignProcessToJobObject(job, child.as_raw_handle() as *mut c_void) == 0 {
                CloseHandle(job);
                return;
            }
            JOBS.lock()
                .unwrap_or_else(|p| p.into_inner())
                .push((child.id(), job as usize));
        }
    }

    /// The tree's job let go: what it left running stays (its kill-on-close flag off before the handle closes)
    pub fn release(pid: u32) {
        let job = {
            let mut jobs = JOBS.lock().unwrap_or_else(|p| p.into_inner());
            let Some(i) = jobs.iter().position(|(p, _)| *p == pid) else {
                return;
            };
            jobs.remove(i).1
        };
        set_flags(job as *mut c_void, JOB_OBJECT_LIMIT_BREAKAWAY_OK);
        unsafe {
            CloseHandle(job as *mut c_void);
        }
    }

    /// Ends every process of `pid`'s job; false when it has none
    pub fn terminate(pid: u32) -> bool {
        let jobs = JOBS.lock().unwrap_or_else(|p| p.into_inner());
        match jobs.iter().find(|(p, _)| *p == pid) {
            Some(&(_, job)) => unsafe { TerminateJobObject(job as *mut c_void, 1) != 0 },
            None => false,
        }
    }

    /// Waits (at most `limit`) until no process is left in any registered job
    pub fn wait_empty(limit: std::time::Duration) {
        let started = std::time::Instant::now();
        while started.elapsed() < limit {
            let active: u32 = JOBS
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .map(|&(_, job)| {
                    let mut info = BasicAccounting::default();
                    let ok = unsafe {
                        QueryInformationJobObject(
                            job as *mut c_void,
                            JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
                            &mut info as *mut _ as *mut c_void,
                            std::mem::size_of::<BasicAccounting>() as u32,
                            std::ptr::null_mut(),
                        )
                    };
                    if ok == 0 {
                        0
                    } else {
                        info.active_processes
                    }
                })
                .sum();
            if active == 0 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Temp files that go when bitx is stopped by a signal (the run's script): the handlers re-raise the signal, so the
/// code that removes them after the child exits never runs. Paths kept as C strings, leaked, for `unlink(2)` alone.
const FILE_SLOTS: usize = 8;
static TEMP_FILES: [std::sync::atomic::AtomicPtr<libc::c_char>; FILE_SLOTS] =
    [const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; FILE_SLOTS];

/// `path` is removed when a signal stops bitx (until `unregister_temp_file`)
pub fn register_temp_file(path: &std::path::Path) {
    let Ok(c) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else {
        return;
    };
    let raw = c.into_raw();
    for slot in &TEMP_FILES {
        if slot
            .compare_exchange(
                std::ptr::null_mut(),
                raw,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
        {
            return;
        }
    }
    // no slot: not registered (freed)
    drop(unsafe { std::ffi::CString::from_raw(raw) });
}

/// `path` was removed (or is kept): not removed by a signal any more
pub fn unregister_temp_file(path: &std::path::Path) {
    let want = path.to_string_lossy();
    for slot in &TEMP_FILES {
        let p = slot.load(Ordering::SeqCst);
        if !p.is_null()
            && unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy() == want
            && slot
                .compare_exchange(p, std::ptr::null_mut(), Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            drop(unsafe { std::ffi::CString::from_raw(p) });
        }
    }
}

/// `unlink(2)` every registered temp file; async-signal-safe (for bitx's signal handlers)
#[cfg(unix)]
pub fn remove_temp_files() {
    for slot in &TEMP_FILES {
        let p = slot.load(Ordering::SeqCst);
        if !p.is_null() {
            unsafe {
                libc::unlink(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_pids_come_and_go() {
        register(4_000_001);
        register(4_000_002);
        assert!(CHILDREN
            .iter()
            .any(|s| s.load(Ordering::SeqCst) == 4_000_001));
        unregister(4_000_001);
        assert!(!CHILDREN
            .iter()
            .any(|s| s.load(Ordering::SeqCst) == 4_000_001));
        assert!(CHILDREN
            .iter()
            .any(|s| s.load(Ordering::SeqCst) == 4_000_002));
        unregister(4_000_002);
    }

    #[test]
    fn registered_groups_are_negative_slots() {
        register_group(4_000_003);
        assert!(CHILDREN
            .iter()
            .any(|s| s.load(Ordering::SeqCst) == -4_000_003));
        // (a pid of the same number isn't the group)
        unregister(4_000_003);
        assert!(CHILDREN
            .iter()
            .any(|s| s.load(Ordering::SeqCst) == -4_000_003));
        unregister_group(4_000_003);
        assert!(!CHILDREN
            .iter()
            .any(|s| s.load(Ordering::SeqCst) == -4_000_003));
    }
}
