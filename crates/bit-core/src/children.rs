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
    let Ok(pgid) = i32::try_from(pgid) else { return };
    if pgid > 0 {
        register_slot(-pgid);
    }
}

/// The group `pgid` is gone (or bitx stopped it): never signalled again
pub fn unregister_group(pgid: u32) {
    let Ok(pgid) = i32::try_from(pgid) else { return };
    for slot in &CHILDREN {
        let _ = slot.compare_exchange(-pgid, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

fn register_slot(v: i32) {
    for slot in &CHILDREN {
        if slot.compare_exchange(0, v, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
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
    while waited < GRACE_MS && CHILDREN.iter().any(|s| s.load(Ordering::SeqCst) != 0 && alive(s.load(Ordering::SeqCst))) {
        let pause = libc::timespec { tv_sec: 0, tv_nsec: 50_000_000 };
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
/// group on Unix (see [`terminate_all`]); on Windows a job that the OS ends with bitx's process
pub fn register_tree(child: &std::process::Child) {
    #[cfg(unix)]
    register_group(child.id());
    #[cfg(windows)]
    win_job::contain(child);
}

/// `pid`'s tree (see [`register_tree`]) is gone, or bitx stopped it
pub fn unregister_tree(pid: u32) {
    #[cfg(unix)]
    unregister_group(pid);
    #[cfg(not(unix))]
    let _ = pid;
}

/// Kills `child` and, on Unix, every process of its group (started with [`own_tree`])
pub fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Ok(pgid) = i32::try_from(child.id()) {
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

/// Windows: a Ctrl-C reaches every process of the console, bitx's children too; this gives the contained ones (see
/// [`register_tree`]) up to the grace period to run their exit hooks before bitx exits and the job ends them
#[cfg(windows)]
pub fn wait_for_contained() {
    win_job::wait_empty(std::time::Duration::from_millis(GRACE_MS as u64));
}

/// One job object for the process (created on first use, never closed): `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so
/// the OS ends what's in it when bitx's process ends, however it ends
#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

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
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, info: *mut c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn QueryInformationJobObject(job: *mut c_void, class: i32, info: *mut c_void, len: u32, returned: *mut u32) -> i32;
    }

    /// the job's handle (as an address: a raw pointer isn't Sync), 0 when it couldn't be made
    static JOB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

    fn job() -> Option<*mut c_void> {
        let h = *JOB.get_or_init(|| unsafe {
            let h = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if h.is_null() {
                return 0;
            }
            let mut info = ExtendedLimit::default();
            info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(h, JOB_OBJECT_EXTENDED_LIMIT_INFORMATION, &mut info as *mut _ as *mut c_void, std::mem::size_of::<ExtendedLimit>() as u32);
            h as usize
        });
        (h != 0).then_some(h as *mut c_void)
    }

    pub fn contain(child: &std::process::Child) {
        if let Some(job) = job() {
            unsafe {
                AssignProcessToJobObject(job, child.as_raw_handle() as *mut c_void);
            }
        }
    }

    /// Waits (at most `limit`) until no process is left in the job
    pub fn wait_empty(limit: std::time::Duration) {
        let Some(&h) = JOB.get() else { return };
        if h == 0 {
            return;
        }
        let started = std::time::Instant::now();
        while started.elapsed() < limit {
            let mut info = BasicAccounting::default();
            let ok = unsafe { QueryInformationJobObject(h as *mut c_void, JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION, &mut info as *mut _ as *mut c_void, std::mem::size_of::<BasicAccounting>() as u32, std::ptr::null_mut()) };
            if ok == 0 || info.active_processes == 0 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Temp files that go when bitx is stopped by a signal (the run's script): the handlers re-raise the signal, so the
/// code that removes them after the child exits never runs. Paths kept as C strings, leaked, for `unlink(2)` alone.
const FILE_SLOTS: usize = 8;
static TEMP_FILES: [std::sync::atomic::AtomicPtr<libc::c_char>; FILE_SLOTS] = [const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; FILE_SLOTS];

/// `path` is removed when a signal stops bitx (until `unregister_temp_file`)
pub fn register_temp_file(path: &std::path::Path) {
    let Ok(c) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else { return };
    let raw = c.into_raw();
    for slot in &TEMP_FILES {
        if slot.compare_exchange(std::ptr::null_mut(), raw, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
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
        if !p.is_null() && unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy() == want && slot.compare_exchange(p, std::ptr::null_mut(), Ordering::SeqCst, Ordering::SeqCst).is_ok() {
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
        assert!(CHILDREN.iter().any(|s| s.load(Ordering::SeqCst) == 4_000_001));
        unregister(4_000_001);
        assert!(!CHILDREN.iter().any(|s| s.load(Ordering::SeqCst) == 4_000_001));
        assert!(CHILDREN.iter().any(|s| s.load(Ordering::SeqCst) == 4_000_002));
        unregister(4_000_002);
    }

    #[test]
    fn registered_groups_are_negative_slots() {
        register_group(4_000_003);
        assert!(CHILDREN.iter().any(|s| s.load(Ordering::SeqCst) == -4_000_003));
        // (a pid of the same number isn't the group)
        unregister(4_000_003);
        assert!(CHILDREN.iter().any(|s| s.load(Ordering::SeqCst) == -4_000_003));
        unregister_group(4_000_003);
        assert!(!CHILDREN.iter().any(|s| s.load(Ordering::SeqCst) == -4_000_003));
    }
}
