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

/// SIGTERM to every registered child, and to every process of each registered group (a negative slot is a group:
/// `kill(-pgid)`); async-signal-safe (for bitx's signal handlers)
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
