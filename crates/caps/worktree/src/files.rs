//! A workspace's tracked files (what a base snapshot records, and what `diff` and `apply` compare): every file under
//! the root that isn't build output or state, by path relative to the root, with its content hash, mode or link
//! target. The same rules on every side (base, parent, child), so a path is tracked everywhere or nowhere.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

/// A tracked file: its bytes' sha1 (the hash of a Bit `Source` object) and mode, or a symlink's target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// 0o644 or 0o755 (the executable bit; Windows: always 0o644)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

impl FileEntry {
    pub fn is_link(&self) -> bool {
        self.link.is_some()
    }
}

/// Tracked files by relative path (`/`-separated).
pub type Files = BTreeMap<String, FileEntry>;

/// Directories never tracked, wherever they are: installed packages, scopes, git, caches.
const ALWAYS_EXCLUDED_DIRS: &[&str] = &["node_modules", ".bit", ".git", ".cache", "coverage"];
/// Build output: excluded at the workspace root and directly under a component's root dir.
const OUTPUT_DIRS: &[&str] = &["dist", "build", "artifacts", "public"];
/// In the name of a file an apply staged next to its target (never tracked).
pub const STAGING_MARK: &str = ".bitx-wt-";
/// Lockfiles: tracked for the base, never copied by apply (install regenerates them).
pub const LOCKFILES: &[&str] = &["bit.lock", "pnpm-lock.yaml", "package-lock.json", "yarn.lock"];

/// The exclusion rules, as a base records them (informational: the rules are the code's, the same on every side).
pub fn excluded_rules() -> Vec<String> {
    let mut out: Vec<String> = ALWAYS_EXCLUDED_DIRS.iter().map(|d| format!("**/{d}/")).collect();
    out.push(bit_core::worktree::MARKER.to_string());
    out.push("**/*.tsbuildinfo".into());
    out.extend(OUTPUT_DIRS.iter().map(|d| format!("{{root,<component root>}}/{d}/")));
    out.push(".gitignore".into());
    out.push(".bitxignore".into());
    out
}

/// What decides whether a path is tracked: the components' root dirs (for their build output).
#[derive(Debug, Clone, Default)]
pub struct Rules {
    pub component_roots: BTreeSet<String>,
}

impl Rules {
    /// The root dirs of a `.bitmap`'s components (its parsed JSON).
    pub fn from_bitmaps<'a>(bitmaps: impl IntoIterator<Item = &'a serde_json::Value>) -> Self {
        let mut roots = BTreeSet::new();
        for b in bitmaps {
            for (k, e) in b.as_object().into_iter().flatten() {
                if k.starts_with('$') || k.starts_with('_') {
                    continue;
                }
                if let Some(r) = e["rootDir"].as_str() {
                    roots.insert(r.trim_end_matches('/').to_string());
                }
            }
        }
        Rules { component_roots: roots }
    }

    /// Whether the directory at `rel` (relative, `/`-separated) is excluded with everything under it.
    pub fn excludes_dir(&self, rel: &str) -> bool {
        let (parent, name) = match rel.rsplit_once('/') {
            Some((p, n)) => (p, n),
            None => ("", rel),
        };
        if ALWAYS_EXCLUDED_DIRS.contains(&name) {
            return true;
        }
        OUTPUT_DIRS.contains(&name) && (parent.is_empty() || self.component_roots.contains(parent))
    }

    /// Whether the file at `rel` is excluded (its directories aren't).
    pub fn excludes_file(&self, rel: &str) -> bool {
        rel == bit_core::worktree::MARKER || rel.ends_with(".tsbuildinfo") || rel.contains(STAGING_MARK)
    }
}

/// A file's stat, as the stat cache keys it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stat {
    size: u64,
    mtime_ns: i128,
    ino: u64,
    mode: u32,
}

fn stat_of(m: &fs::Metadata) -> Stat {
    let mtime_ns = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128);
    #[cfg(unix)]
    let (ino, mode) = {
        use std::os::unix::fs::MetadataExt;
        (m.ino(), if m.mode() & 0o111 != 0 { 0o755 } else { 0o644 })
    };
    #[cfg(not(unix))]
    let (ino, mode) = (0, 0o644);
    Stat { size: m.len(), mtime_ns, ino, mode }
}

/// path → (stat, hash): a file whose stat didn't change isn't hashed again (git's index, in short).
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct StatCache {
    #[serde(default)]
    entries: HashMap<String, (Stat, String)>,
    #[serde(skip)]
    path: Option<PathBuf>,
    #[serde(skip)]
    dirty: bool,
}

impl StatCache {
    /// The cache at `path` (empty when it's missing or unreadable).
    pub fn load(path: &Path) -> Self {
        let mut c: StatCache = fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        c.path = Some(path.to_path_buf());
        c
    }

    pub fn save(&self) -> Result<()> {
        let Some(p) = &self.path else { return Ok(()) };
        if !self.dirty {
            return Ok(());
        }
        if let Some(d) = p.parent() {
            fs::create_dir_all(d)?;
        }
        let tmp = p.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&tmp, serde_json::to_vec(self)?)?;
        fs::rename(&tmp, p)?;
        Ok(())
    }
}

/// The workspace's tracked files under `root` (see the module docs): listed with `.gitignore` and `.bitxignore` read as
/// git reads them (in git or not), hashed in parallel, unchanged files from `cache`.
pub fn tracked(root: &Path, rules: &Rules, cache: &mut StatCache) -> Result<Files> {
    let mut found: Vec<(String, PathBuf, fs::Metadata)> = Vec::new();
    let root_buf = root.to_path_buf();
    let walk_rules = rules.clone();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .parents(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .ignore(false)
        .add_custom_ignore_filename(".bitxignore")
        .follow_links(false)
        .filter_entry(move |e| {
            let Ok(rel) = e.path().strip_prefix(&root_buf) else { return true };
            let rel = rel_str(rel);
            if rel.is_empty() {
                return true;
            }
            if e.file_type().is_some_and(|t| t.is_dir()) {
                !walk_rules.excludes_dir(&rel)
            } else {
                !walk_rules.excludes_file(&rel)
            }
        })
        .build();
    for entry in walker {
        let entry = entry.with_context(|| format!("listing {}", root.display()))?;
        let Some(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            continue;
        }
        let rel = rel_str(entry.path().strip_prefix(root).unwrap_or(entry.path()));
        if rel.is_empty() {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        found.push((rel, entry.path().to_path_buf(), meta));
    }
    use rayon::prelude::*;
    let hashed: Vec<Result<(String, FileEntry, Option<(Stat, String)>)>> = found
        .par_iter()
        .map(|(rel, path, meta)| {
            if meta.file_type().is_symlink() {
                let target = fs::read_link(path)?;
                return Ok((rel.clone(), FileEntry { hash: None, mode: None, link: Some(target.to_string_lossy().replace('\\', "/")) }, None));
            }
            let st = stat_of(meta);
            if let Some((s, h)) = cache.entries.get(rel) {
                if *s == st {
                    return Ok((rel.clone(), FileEntry { hash: Some(h.clone()), mode: Some(st.mode), link: None }, None));
                }
            }
            let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
            let h = bit_core::hash::sha1_hex(&bytes);
            Ok((rel.clone(), FileEntry { hash: Some(h.clone()), mode: Some(st.mode), link: None }, Some((st, h))))
        })
        .collect();
    let mut out = Files::new();
    let mut seen = BTreeSet::new();
    for r in hashed {
        let (rel, entry, fresh) = r?;
        if let Some(f) = fresh {
            cache.entries.insert(rel.clone(), f);
            cache.dirty = true;
        }
        seen.insert(rel.clone());
        out.insert(rel, entry);
    }
    let before = cache.entries.len();
    cache.entries.retain(|k, _| seen.contains(k));
    cache.dirty |= cache.entries.len() != before;
    Ok(out)
}

/// A relative path with `/` separators.
pub fn rel_str(p: &Path) -> String {
    p.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// The hash of a file map: `path\0hash-or-link\0mode\n` per file, sorted - a side's identity (the apply record's).
pub fn files_hash(files: &Files) -> String {
    let mut buf = Vec::new();
    for (p, e) in files {
        buf.extend_from_slice(p.as_bytes());
        buf.push(0);
        buf.extend_from_slice(e.hash.as_deref().or(e.link.as_deref()).unwrap_or_default().as_bytes());
        buf.push(0);
        buf.extend_from_slice(e.mode.unwrap_or(0).to_string().as_bytes());
        buf.push(b'\n');
    }
    bit_core::hash::sha1_hex(&buf)
}

/// Copy a regular file: a copy-on-write clone where the file system has one (APFS `clonefile`, Linux `FICLONE`),
/// else a copy. Never a hard link: an editor writing in place would change the other side's file. The mode is kept.
pub fn clone_file(from: &Path, to: &Path) -> Result<()> {
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let (s, d) = (std::ffi::CString::new(from.as_os_str().as_bytes())?, std::ffi::CString::new(to.as_os_str().as_bytes())?);
        // CLONE_NOFOLLOW | CLONE_NOOWNERCOPY
        if unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0x0001 | 0x0002) } == 0 {
            return Ok(());
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        if let (Ok(src), Ok(dst)) = (fs::File::open(from), fs::File::create(to)) {
            if unsafe { libc::ioctl(dst.as_raw_fd(), libc::FICLONE as _, src.as_raw_fd()) } == 0 {
                fs::set_permissions(to, fs::metadata(from)?.permissions())?;
                return Ok(());
            }
        }
    }
    fs::copy(from, to).with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
    Ok(())
}

/// Make a symlink at `to` pointing at `target` (as written: relative stays relative).
pub fn make_link(target: &str, to: &Path) -> Result<()> {
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    bit_core::platform::remove_link(to);
    let _ = fs::remove_file(to);
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, to).with_context(|| format!("linking {}", to.display()))?;
    #[cfg(windows)]
    {
        let abs = to.parent().map(|p| p.join(target)).unwrap_or_else(|| PathBuf::from(target));
        if abs.is_dir() {
            std::os::windows::fs::symlink_dir(target, to)?;
        } else {
            std::os::windows::fs::symlink_file(target, to)?;
        }
    }
    Ok(())
}

/// Set a file's executable bit from a tracked mode (Unix only).
pub fn set_mode(path: &Path, mode: Option<u32>) -> Result<()> {
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        let cur = fs::metadata(path)?.permissions().mode();
        let want = if m & 0o111 != 0 { cur | 0o111 } else { cur & !0o111 };
        if want != cur {
            fs::set_permissions(path, fs::Permissions::from_mode(want))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

/// `src`'s `node_modules` tree at `dst`: one `clonefile` of the whole tree on macOS, else directories made, files
/// hard-linked (store files are never edited in place) or copied where a hard link fails, links recreated. Returns
/// how many entries were linked (0 for a clone).
pub fn link_tree(src: &Path, dst: &Path) -> Result<usize> {
    if let Some(d) = dst.parent() {
        fs::create_dir_all(d)?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let (s, d) = (std::ffi::CString::new(src.as_os_str().as_bytes())?, std::ffi::CString::new(dst.as_os_str().as_bytes())?);
        if unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0x0001 | 0x0002) } == 0 {
            return Ok(0);
        }
    }
    let count = std::sync::atomic::AtomicUsize::new(0);
    let hard = std::sync::atomic::AtomicBool::new(true);
    link_dir(src, dst, &hard, &count)?;
    Ok(count.into_inner())
}

fn link_dir(src: &Path, dst: &Path, hard: &std::sync::atomic::AtomicBool, count: &std::sync::atomic::AtomicUsize) -> Result<()> {
    use rayon::prelude::*;
    use std::sync::atomic::Ordering;
    fs::create_dir_all(dst)?;
    let entries: Vec<fs::DirEntry> = fs::read_dir(src)?.collect::<std::io::Result<_>>()?;
    entries.par_iter().try_for_each(|e| -> Result<()> {
        let (from, to) = (e.path(), dst.join(e.file_name()));
        let ft = e.file_type()?;
        count.fetch_add(1, Ordering::Relaxed);
        if ft.is_symlink() {
            let t = fs::read_link(&from)?;
            make_link(&t.to_string_lossy(), &to)
        } else if ft.is_dir() {
            link_dir(&from, &to, hard, count)
        } else {
            if hard.load(Ordering::Relaxed) && fs::hard_link(&from, &to).is_ok() {
                return Ok(());
            }
            hard.store(false, Ordering::Relaxed);
            fs::copy(&from, &to).with_context(|| format!("copying {}", from.display()))?;
            Ok(())
        }
    })
}

/// Links under `nm` (two levels: `pkg`, `@scope/pkg`, `.bin/x`) whose absolute target is inside `old_root`: pointed at
/// the same path under `new_root` (a relative link already follows the tree it's in). Returns how many.
pub fn rebase_links(nm: &Path, old_root: &Path, new_root: &Path) -> Result<usize> {
    let mut n = 0;
    let mut dirs = vec![(nm.to_path_buf(), 0)];
    while let Some((d, depth)) = dirs.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                let Ok(t) = fs::read_link(&p) else { continue };
                if t.is_absolute() {
                    if let Ok(rest) = t.strip_prefix(old_root) {
                        make_link(&new_root.join(rest).to_string_lossy(), &p)?;
                        n += 1;
                    }
                }
            } else if ft.is_dir() && depth < 1 && e.file_name().to_string_lossy().starts_with(['@', '.']) {
                dirs.push((p, depth + 1));
            }
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_output_and_state_arent_tracked_and_gitignore_applies_outside_git() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        for (p, c) in [
            ("ui/button/button.tsx", "x"),
            ("ui/button/dist/button.js", "built"),
            ("ui/button/public/x.html", "p"),
            ("ui/button/src/public/keep.ts", "kept: public/ below a component's root is a source"),
            ("node_modules/a/index.js", "pkg"),
            ("ui/button/node_modules/b/index.js", "pkg"),
            (".bit/index.json", "{}"),
            ("dist/x.js", "root output"),
            ("tsconfig.tsbuildinfo", "{}"),
            ("workspace.jsonc", "{}"),
            (".gitignore", "*.log\n"),
            ("debug.log", "ignored"),
            (".bitxignore", "secret/\n"),
            ("secret/key", "ignored"),
            ("docs/dist/readme.md", "kept: not a component's"),
        ] {
            let p = r.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, c).unwrap();
        }
        let bitmap = serde_json::json!({ "ui/button": { "rootDir": "ui/button" } });
        let rules = Rules::from_bitmaps([&bitmap]);
        let files = tracked(r, &rules, &mut StatCache::default()).unwrap();
        let got: Vec<&str> = files.keys().map(String::as_str).collect();
        assert_eq!(got, vec![".bitxignore", ".gitignore", "docs/dist/readme.md", "ui/button/button.tsx", "ui/button/src/public/keep.ts", "workspace.jsonc"]);
        assert_eq!(files["ui/button/button.tsx"].hash.as_deref(), Some(bit_core::hash::sha1_hex(b"x").as_str()));
    }

    #[test]
    fn the_stat_cache_skips_unchanged_files_and_sees_changed_ones() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("a.txt"), "one").unwrap();
        let cache_path = d.path().join(".bit/cache.json");
        let mut c = StatCache::load(&cache_path);
        let first = tracked(d.path(), &Rules::default(), &mut c).unwrap();
        c.save().unwrap();
        let mut c = StatCache::load(&cache_path);
        assert_eq!(c.entries.len(), 1);
        // a poisoned entry with the same stat: served from the cache (it isn't read)
        let (st, _) = c.entries["a.txt"].clone();
        c.entries.insert("a.txt".into(), (st, "cached".into()));
        assert_eq!(tracked(d.path(), &Rules::default(), &mut c).unwrap()["a.txt"].hash.as_deref(), Some("cached"));
        // changed (size differs): hashed again
        fs::write(d.path().join("a.txt"), "three").unwrap();
        let again = tracked(d.path(), &Rules::default(), &mut c).unwrap();
        assert_ne!(again["a.txt"], first["a.txt"]);
        assert_eq!(again["a.txt"].hash.as_deref(), Some(bit_core::hash::sha1_hex(b"three").as_str()));
    }

    #[cfg(unix)]
    #[test]
    fn modes_and_links_are_part_of_a_file() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("run.sh"), "#!/bin/sh").unwrap();
        fs::set_permissions(d.path().join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("run.sh", d.path().join("alias")).unwrap();
        let files = tracked(d.path(), &Rules::default(), &mut StatCache::default()).unwrap();
        assert_eq!(files["run.sh"].mode, Some(0o755));
        assert_eq!(files["alias"].link.as_deref(), Some("run.sh"));
    }
}
