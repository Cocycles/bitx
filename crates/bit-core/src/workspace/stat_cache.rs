//! A stat cache like git's index: remember (mtime, ctime, size, inode) → Bit file hash, so unchanged files
//! are never read again - any of them different, and the file is hashed. Entries whose mtime is not safely older
//! than the cache write time are re-hashed ("racy git" rule).

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

use super::files::file_hash;

const HEADER: &str = "nbit-stat-cache v2";

#[derive(Clone, PartialEq, Eq)]
struct Entry {
    mtime_ns: i128,
    /// the inode's change time (a rename, a chmod, a write that kept the mtime); 0 where there's none (Windows)
    ctime_ns: i128,
    size: u64,
    ino: u64,
    hash: String,
}

pub struct StatCache {
    path: Option<PathBuf>,
    /// when the loaded cache was written; entries modified at/after this are not trusted
    written_ns: i128,
    entries: Mutex<HashMap<String, Entry>>,
    dirty: Mutex<bool>,
}

impl StatCache {
    pub fn disabled() -> Self {
        Self {
            path: None,
            written_ns: 0,
            entries: Mutex::new(HashMap::new()),
            dirty: Mutex::new(false),
        }
    }

    pub fn load(path: PathBuf) -> Self {
        if no_cache() {
            return Self::disabled();
        }
        let mut entries = HashMap::new();
        let mut written_ns = 0;
        if let Ok(s) = fs::read_to_string(&path) {
            let mut lines = s.lines();
            if lines.next() == Some(HEADER) {
                written_ns = lines.next().and_then(|l| l.parse().ok()).unwrap_or(0);
                for line in lines {
                    let mut p = line.splitn(6, '\t');
                    let (Some(m), Some(c), Some(sz), Some(ino), Some(h), Some(key)) =
                        (p.next(), p.next(), p.next(), p.next(), p.next(), p.next())
                    else {
                        continue;
                    };
                    if let (Ok(mtime_ns), Ok(ctime_ns), Ok(size), Ok(ino)) =
                        (m.parse(), c.parse(), sz.parse(), ino.parse())
                    {
                        entries.insert(
                            key.to_string(),
                            Entry {
                                mtime_ns,
                                ctime_ns,
                                size,
                                ino,
                                hash: h.to_string(),
                            },
                        );
                    }
                }
            }
        }
        Self {
            path: Some(path),
            written_ns,
            entries: Mutex::new(entries),
            dirty: Mutex::new(false),
        }
    }

    /// Bit file hash of `abs`, keyed by its workspace-relative path.
    pub fn hash(&self, key: &str, abs: &Path) -> Result<String> {
        let meta = fs::metadata(abs)?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i128)
            .unwrap_or(0);
        let (size, ino, ctime_ns) = (meta.len(), file_id(&meta), ctime_ns(&meta));
        if let Some(e) = self.entries.lock().unwrap().get(key) {
            if e.mtime_ns == mtime_ns
                && e.ctime_ns == ctime_ns
                && e.size == size
                && e.ino == ino
                && mtime_ns < self.written_ns
                && ctime_ns < self.written_ns
            {
                return Ok(e.hash.clone());
            }
        }
        let hash = file_hash(abs)?;
        let entry = Entry {
            mtime_ns,
            ctime_ns,
            size,
            ino,
            hash: hash.clone(),
        };
        let mut entries = self.entries.lock().unwrap();
        if entries.get(key) != Some(&entry) {
            entries.insert(key.to_string(), entry);
            *self.dirty.lock().unwrap() = true;
        }
        Ok(hash)
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if crate::read_only::on() {
            return Ok(());
        }
        if !*self.dirty.lock().unwrap() && self.written_ns != 0 {
            return Ok(());
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos() as i128;
        let entries = self.entries.lock().unwrap();
        let mut out = String::with_capacity(entries.len() * 100);
        out.push_str(HEADER);
        out.push('\n');
        out.push_str(&now.to_string());
        out.push('\n');
        for (k, e) in entries.iter() {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                e.mtime_ns, e.ctime_ns, e.size, e.ino, e.hash, k
            ));
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        fs::File::create(&tmp)?.write_all(out.as_bytes())?;
        fs::rename(tmp, path)?;
        Ok(())
    }
}

/// The inode's change time on Unix, in nanoseconds; 0 elsewhere.
#[cfg(unix)]
fn ctime_ns(meta: &std::fs::Metadata) -> i128 {
    use std::os::unix::fs::MetadataExt;
    meta.ctime() as i128 * 1_000_000_000 + meta.ctime_nsec() as i128
}

#[cfg(not(unix))]
fn ctime_ns(_meta: &std::fs::Metadata) -> i128 {
    0
}

/// `BITX_NO_CACHE=1`: what `status` and the API checks would read from their caches (file hashes, detected imports,
/// extracted APIs, TypeScript's verdicts) is worked out again, and the caches are neither read nor written - to rule
/// a cache out.
pub fn no_cache() -> bool {
    std::env::var_os("BITX_NO_CACHE").is_some_and(|v| v == "1")
}

/// What a cache entry derived by this bitx is valid for: its version and its executable (size and modification time
/// - another build of the same version is another stamp), so an upgrade or a rebuild never reads what the previous one
/// derived.
pub fn build_stamp() -> &'static str {
    static STAMP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    STAMP.get_or_init(|| {
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| fs::metadata(p).ok());
        let mtime = exe
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!(
            "{}-{}-{mtime}",
            env!("CARGO_PKG_VERSION"),
            exe.map(|m| m.len()).unwrap_or(0)
        )
    })
}

/// The inode on Unix; on Windows mtime + size identify a change (like git's index there).
#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> u64 {
    0
}
