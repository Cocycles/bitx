//! Lock waits, logged: the first line names the lock and the process holding it (the pid its holder wrote into the
//! lock file, and whether that process is alive), another line every 30 s while the wait goes on, and one when it's
//! taken. [`flock`] for a lock file held with flock/LockFileEx; [`Waiter`] for a wait loop of the caller's own (a
//! pid file created exclusively).

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::human;
use crate::progress;

/// How often a wait repeats its line.
pub const REPEAT: Duration = Duration::from_secs(30);

/// The pid written in a lock file, when there is one.
pub fn holder(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|p| p.parse().ok()))
}

/// Whether process `pid` is running.
pub fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // (EPERM: it's there, another user's)
        unsafe {
            libc::kill(pid as libc::pid_t, 0) == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

fn holder_text(pid: Option<u32>) -> String {
    match pid {
        Some(p) if p == std::process::id() => format!("pid {p} (this process)"),
        Some(p) if alive(p) => format!("pid {p}"),
        Some(p) => format!("pid {p} (not running)"),
        None => "another process".into(),
    }
}

/// A wait for a lock, logged: [`Waiter::waiting`] on each turn of the caller's loop, [`Waiter::acquired`] once it has it.
pub struct Waiter {
    what: String,
    path: PathBuf,
    started: Instant,
    last: Option<Instant>,
}

impl Waiter {
    /// A wait for `what` (`the workspace's install lock`) at `path`.
    pub fn new(what: impl Into<String>, path: &Path) -> Self {
        Waiter {
            what: what.into(),
            path: path.to_path_buf(),
            started: Instant::now(),
            last: None,
        }
    }

    /// Still waiting, `holder` holding it: the first call and one every 30 s write a line.
    pub fn waiting(&mut self, holder: Option<u32>) {
        let line = match self.last {
            None => format!(
                "lock: waiting for {} ({}), held by {}",
                self.what,
                self.path.display(),
                holder_text(holder)
            ),
            Some(t) if t.elapsed() >= REPEAT => format!(
                "lock: still waiting for {} after {}, held by {}",
                self.what,
                human(self.started.elapsed()),
                holder_text(holder)
            ),
            Some(_) => return,
        };
        self.last = Some(Instant::now());
        progress::log_file(&line);
    }

    /// How long it has waited.
    pub fn waited(&self) -> Duration {
        self.started.elapsed()
    }

    /// Whether it waited at all (a line was written).
    pub fn has_waited(&self) -> bool {
        self.last.is_some()
    }

    /// Got it: a line when it had to wait.
    pub fn acquired(self) {
        if self.last.is_some() {
            progress::log_file(&format!(
                "lock: got {} after {}",
                self.what,
                human(self.started.elapsed())
            ));
        }
    }

    /// Gave up waiting (`why`).
    pub fn gave_up(self, why: &str) {
        progress::log_file(&format!(
            "lock: gave up waiting for {} after {}: {why}",
            self.what,
            human(self.started.elapsed())
        ));
    }
}

/// An exclusive lock on `file` (opened at `path`, writable), waited for while another process holds it - logged as
/// [`Waiter`] does - then this process' pid written into it, for the next waiter to name. `on_wait` runs once when
/// it has to wait (a console line). `timeout`: give up after it (`Ok(false)`).
pub fn flock(
    file: &File,
    path: &Path,
    what: &str,
    timeout: Option<Duration>,
    on_wait: impl FnOnce(),
) -> std::io::Result<bool> {
    flock_with(file, path, what, timeout, true, on_wait)
}

/// [`flock`]; `record_holder: false` for a caller that only waits for the lock to be free (and lets it go at once):
/// the file is emptied instead of naming it.
pub fn flock_with(
    file: &File,
    path: &Path,
    what: &str,
    timeout: Option<Duration>,
    record_holder: bool,
    on_wait: impl FnOnce(),
) -> std::io::Result<bool> {
    let write_pid = |f: &File| {
        if record_holder {
            write_pid(f)
        } else {
            let _ = f.set_len(0);
        }
    };
    match file.try_lock() {
        Ok(()) => {
            write_pid(file);
            return Ok(true);
        }
        // (a filesystem that can't lock at all is an error now, not a wait that times out)
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
        Err(std::fs::TryLockError::WouldBlock) => {}
    }
    on_wait();
    let mut w = Waiter::new(what, path);
    let mut pause = Duration::from_millis(20);
    loop {
        w.waiting(holder(path));
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(250));
        match file.try_lock() {
            Ok(()) => {
                write_pid(file);
                w.acquired();
                return Ok(true);
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
        if timeout.is_some_and(|t| w.waited() >= t) {
            w.gave_up("timed out");
            return Ok(false);
        }
    }
}

/// This process' pid in a lock file it holds (nothing when the file isn't writable: a directory).
pub fn write_pid(mut file: &File) {
    if file.set_len(0).is_ok() && file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = write!(file, "{}", std::process::id());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-lock-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_free_lock_is_taken_with_this_pid() {
        let d = tmp("free");
        let p = d.join("x.lock");
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&p)
            .unwrap();
        assert!(flock(&f, &p, "x", None, || panic!("no wait")).unwrap());
        // (Windows locks the file's bytes: its pid is read once it's let go)
        if cfg!(windows) {
            assert_eq!(holder(&p), None);
            drop(f);
        }
        assert_eq!(holder(&p), Some(std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_held_lock_is_waited_for_until_released() {
        let d = tmp("held");
        let p = d.join("x.lock");
        let open = || {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&p)
                .unwrap()
        };
        let first = open();
        assert!(flock(&first, &p, "x", None, || {}).unwrap());
        let second = open();
        let waited = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let w2 = waited.clone();
        let t = std::thread::spawn(move || {
            flock(
                &second,
                &d.join("x.lock"),
                "x",
                Some(Duration::from_secs(10)),
                || w2.store(true, std::sync::atomic::Ordering::SeqCst),
            )
            .unwrap()
        });
        std::thread::sleep(Duration::from_millis(200));
        drop(first);
        assert!(t.join().unwrap(), "the lock was taken once released");
        assert!(waited.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn a_wait_times_out() {
        let d = tmp("timeout");
        let p = d.join("x.lock");
        let open = || {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&p)
                .unwrap()
        };
        let first = open();
        assert!(flock(&first, &p, "x", None, || {}).unwrap());
        assert!(!flock(&open(), &p, "x", Some(Duration::from_millis(100)), || {}).unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_waiter_names_the_holder_and_repeats_only_every_30s() {
        let mut w = Waiter::new("x", Path::new("/tmp/x.lock"));
        assert!(!w.has_waited());
        w.waiting(Some(std::process::id()));
        let first = w.last;
        assert!(first.is_some());
        w.waiting(Some(std::process::id()));
        assert_eq!(w.last, first, "a second line within 30 s");
        assert_eq!(
            holder_text(Some(std::process::id())),
            format!("pid {} (this process)", std::process::id())
        );
        assert_eq!(holder_text(None), "another process");
    }
}
