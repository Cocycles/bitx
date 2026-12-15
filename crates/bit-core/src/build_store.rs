//! The build root's own package store: `<root>/node_modules/.pnpm`, a clone of the workspace's, so every package a
//! build directory resolves has its real path under the build root - as in legacy's capsules, whose root holds the
//! isolated install. TypeScript names an inferred type by a portable path only through a `node_modules` that is an
//! ancestor of the file being compiled (a declaration emit fails with TS2742 otherwise), and tools that resolve real
//! paths (Node, bundlers) then stay inside the root too.
//!
//! The clone is a copy-on-write `clonefile` on APFS (instant, no space), hard links elsewhere, a copy as the last
//! resort. pnpm's links inside the store are relative and stay inside the clone; a link that leaves the workspace's
//! store (an absolute one, or a global virtual store's node) is pointed at the clone's copy, else at its target.
//! The store is keyed on the workspace's install (its plan and the store's state) and reused while that stays the
//! same; a new one is built beside it and swapped in, so a store that's there is always complete.

use crate::platform::Canonical;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result};
use rayon::prelude::*;

/// The store's dir in a `node_modules` (pnpm's)
pub const STORE_DIR: &str = ".pnpm";
/// Written into a complete store: the key of the install it was cloned from
const KEY_FILE: &str = ".bitx-build-store";
/// bump when the store's layout logic changes: stores made before it are cloned again
const LAYOUT: &str = "build-store 3";

/// Where the workspace's packages are in the build root's store.
pub struct StoreMap {
    /// the workspace's store, by its real path
    ws_store: PathBuf,
    /// the build root's store
    dir: PathBuf,
    /// the workspace store's entries that are links (a global virtual store's nodes): their real path → entry name
    linked: HashMap<PathBuf, String>,
    /// the build root's node_modules
    root_nm: PathBuf,
    /// the workspace's top-level packages: name → real path
    top: HashMap<String, PathBuf>,
}

impl StoreMap {
    /// The build root's copy of a path of the workspace's install (given by its real path), if it has one.
    pub fn locate(&self, real: &Path) -> Option<PathBuf> {
        if let Ok(rest) = real.strip_prefix(&self.ws_store) {
            return Some(self.dir.join(rest));
        }
        real.ancestors().find_map(|a| {
            Some(
                self.dir
                    .join(self.linked.get(a)?)
                    .join(real.strip_prefix(a).ok()?),
            )
        })
    }

    /// A workspace component's package dir (`<ws>/node_modules/<package>`, real: bitx's link of the component, its
    /// files linked to its sources, its `dist` and `node_modules` its own) copied to `at` in the build root, its
    /// dependency links pointed into the build's store - as legacy's capsule of a dependency resolves only what its
    /// capsules root holds. A link to the workspace's package instead had the component's compiled code resolve its
    /// dependencies from the workspace's store, by its real path: a second copy of every package the build's own
    /// copies are also loaded from - two Reacts in one test ("Invalid hook call"), two instances of a context.
    /// A copy-on-write clone where the filesystem has one; what was at `at` is replaced.
    pub fn materialize(&self, package_dir: &Path, at: &Path) -> Result<()> {
        crate::platform::remove_link(at);
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent)?;
        }
        let how = clone_tree(package_dir, at, None)
            .with_context(|| format!("copying {} into the build root", package_dir.display()))?;
        // a hard-linked dist would share its files with the workspace's: a workspace compile rewriting them in place
        // during the build would change the build's copy too (a clone is copy-on-write; links elsewhere are replaced
        // by copies - a dist is small)
        let dist = at.join("dist");
        if how != "cloned" && fs::symlink_metadata(&dist).is_ok_and(|m| m.is_dir()) {
            fs::remove_dir_all(&dist)?;
            link_tree(&package_dir.join("dist"), &dist, &AtomicBool::new(false))?;
        }
        let nm = at.join("node_modules");
        if fs::symlink_metadata(&nm).is_ok_and(|m| m.is_dir()) {
            relink_level(&nm, &package_dir.join("node_modules"), "", true, self)?;
        }
        // its own files (bitx links them to the component's sources) copied in: a link into the workspace has a tool
        // that resolves real paths (Jest, through an env's `<package>/index.ts` mapping; a bundler) load the source
        // from the workspace and its imports from the workspace's node_modules - a second React beside the build's.
        // Legacy's capsule of a component holds its files themselves.
        let source = package_dir
            .canonical()
            .unwrap_or_else(|_| package_dir.to_path_buf());
        own_files_copied(at, at, &source)?;
        Ok(())
    }
}

/// A published package (an extracted package in bitx's store, `package_dir`) copied to `at` in the build root: a
/// clone (or hard links) of its files - the store's own entry is never written to (its `node_modules`, the build's
/// links to its dependencies, is made in the copy).
pub fn copy_package(package_dir: &Path, at: &Path) -> Result<()> {
    crate::platform::remove_link(at);
    if let Some(parent) = at.parent() {
        fs::create_dir_all(parent)?;
    }
    clone_tree(package_dir, at, None)
        .with_context(|| format!("copying {} into the build root", package_dir.display()))?;
    // (the store's completion marker isn't the package's)
    let _ = fs::remove_file(at.join(".complete"));
    Ok(())
}

/// The links among a materialized package's own files (all but its `node_modules`) that lead out of it replaced by
/// copies of what they point at (a dir's tree, followed). A dangling link is dropped, and so is a link to a dir the
/// package (`source`, its workspace dir by its real path) is inside: copying it would copy the package into itself.
pub(crate) fn own_files_copied(dir: &Path, top: &Path, source: &Path) -> Result<()> {
    for e in fs::read_dir(dir)?.flatten() {
        let path = e.path();
        let kind = e.file_type()?;
        if dir == top && e.file_name() == "node_modules" {
            continue;
        }
        if kind.is_dir() {
            own_files_copied(&path, top, source)?;
            continue;
        }
        if !kind.is_symlink() {
            continue;
        }
        let Ok(real) = path.canonical() else {
            crate::platform::remove_link(&path);
            continue;
        };
        if real.starts_with(top) {
            continue;
        }
        crate::platform::remove_link(&path);
        if real.is_dir() && source.starts_with(&real) {
            continue;
        }
        if real.is_dir() {
            crate::preview_build::copy_deref(&real, &path)
                .with_context(|| format!("copying {} into the build root", real.display()))?;
        } else {
            fs::copy(&real, &path)
                .with_context(|| format!("copying {} into the build root", real.display()))?;
        }
    }
    Ok(())
}

/// `<root_nm>/.pnpm`, made current with the workspace's `<ws_nm>/.pnpm`: kept when it was cloned from the same
/// install, else cloned again. None when the workspace's install has no store (nothing to clone). The caller holds
/// the build root's lock: one build at a time works in it.
pub fn ensure(ws_nm: &Path, root_nm: &Path) -> Result<Option<StoreMap>> {
    let Ok(ws_store) = ws_nm.join(STORE_DIR).canonical() else {
        return Ok(None);
    };
    if !ws_store.is_dir() {
        return Ok(None);
    }
    let linked = linked_entries(&ws_store);
    let top = top_level_packages(ws_nm).into_iter().collect();
    let map = StoreMap {
        dir: root_nm.join(STORE_DIR),
        ws_store,
        linked,
        root_nm: root_nm.to_path_buf(),
        top,
    };
    let key = store_key(ws_nm, &map.ws_store);
    if fs::read_to_string(map.dir.join(KEY_FILE)).is_ok_and(|k| k == key) {
        return Ok(Some(map));
    }
    crate::progress::phase("setting up the build's package store", 0);
    let started = Instant::now();
    let tmp = root_nm.join(format!("{STORE_DIR}.tmp"));
    crate::platform::remove_link(&tmp);
    fs::create_dir_all(root_nm)?;
    // the previous store's entries are reused (moved into the new one) where the install still has them: no longer
    // marked complete first, since entries leave it
    let old = fs::symlink_metadata(&map.dir)
        .is_ok_and(|m| m.is_dir())
        .then(|| map.dir.clone());
    if let Some(old) = &old {
        fs::remove_file(old.join(KEY_FILE)).ok();
    }
    let how = clone_tree(&map.ws_store, &tmp, old.as_deref()).with_context(|| {
        format!(
            "cloning {} into the build's package store",
            map.ws_store.display()
        )
    })?;
    relink(&tmp, &map)?;
    fs::write(tmp.join(KEY_FILE), &key)?;
    // swapped in whole: a store that's there is complete
    if fs::symlink_metadata(&map.dir).is_ok() {
        discard(&map.dir, root_nm)?;
    }
    fs::rename(&tmp, &map.dir)?;
    crate::progress::log(&format!(
        "build package store {how} from {} in {} ms",
        map.ws_store.display(),
        started.elapsed().as_millis()
    ));
    Ok(Some(map))
}

/// A replaced store moved out of the build root (`<root>.trash-<id>`, beside it) and removed in the background:
/// removing hundreds of thousands of files takes far longer than cloning them, and nothing waits for it. What an
/// earlier removal left (the process stopped) goes with it. Without a background remover (Windows), removed here.
fn discard(store: &Path, root_nm: &Path) -> Result<()> {
    let root = root_nm.parent().unwrap_or(root_nm);
    let (Some(parent), Some(name)) = (
        root.parent(),
        root.file_name().map(|n| n.to_string_lossy().to_string()),
    ) else {
        fs::remove_dir_all(store)?;
        return Ok(());
    };
    let prefix = format!("{name}.trash-");
    let trash = parent.join(format!("{prefix}{}", uuid::Uuid::new_v4().simple()));
    fs::rename(store, &trash)?;
    let mut doomed: Vec<PathBuf> = fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect();
    doomed.sort();
    #[cfg(unix)]
    {
        use std::process::{Command, Stdio};
        if Command::new("rm")
            .arg("-rf")
            .args(&doomed)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
    }
    for d in doomed {
        let _ = fs::remove_dir_all(d);
    }
    Ok(())
}

/// The packages at the top of a `node_modules` (`name`, `@scope/name`), by their real paths; dangling links left out.
pub fn top_level_packages(nm: &Path) -> Vec<(String, PathBuf)> {
    let mut names: Vec<String> = Vec::new();
    for e in fs::read_dir(nm).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if name.starts_with('@') {
            names.extend(
                fs::read_dir(e.path())
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|s| format!("{name}/{}", s.file_name().to_string_lossy())),
            );
        } else {
            names.push(name);
        }
    }
    names
        .into_iter()
        .filter_map(|n| Some((n.clone(), nm.join(&n).canonical().ok()?)))
        .collect()
}

/// What the store is cloned from: the install's plan (bitx's state, else pnpm's `.modules.yaml`) and the store's
/// state (its dirs change when an install adds or removes packages), at its real path.
fn store_key(ws_nm: &Path, ws_store: &Path) -> String {
    let state = fs::read(ws_nm.join(".bitx-install.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["plan"].as_str().map(String::from))
        .or_else(|| {
            fs::read(ws_nm.join(".modules.yaml"))
                .ok()
                .map(|b| crate::hash::sha1_hex(&b))
        })
        .unwrap_or_default();
    let mtime = |p: &Path| {
        fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    };
    crate::hash::sha1_hex(
        format!(
            "{LAYOUT}\n{}\n{state}\n{}\n{}\n",
            ws_store.display(),
            mtime(ws_store),
            mtime(&ws_store.join("node_modules"))
        )
        .as_bytes(),
    )
}

/// The store's entries that are links (a global virtual store links its nodes into `.pnpm`): real path → name.
fn linked_entries(ws_store: &Path) -> HashMap<PathBuf, String> {
    fs::read_dir(ws_store)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_symlink()))
        .filter_map(|e| {
            Some((
                e.path().canonical().ok()?,
                e.file_name().to_string_lossy().to_string(),
            ))
        })
        .collect()
}

/// `src`'s tree at `dst` (which doesn't exist), its links as links: a `clonefile` where the filesystem has it, else
/// hard links, else copies - reusing `old`'s entries (a previous clone) that are still the same. Says which.
fn clone_tree(src: &Path, dst: &Path, old: Option<&Path>) -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        // CLONE_NOFOLLOW: a link is cloned as the link
        const CLONE_NOFOLLOW: u32 = 0x0001;
        let (s, d) = (
            std::ffi::CString::new(src.as_os_str().as_bytes())?,
            std::ffi::CString::new(dst.as_os_str().as_bytes())?,
        );
        if unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), CLONE_NOFOLLOW) } == 0 {
            return Ok("cloned".into());
        }
        crate::platform::remove_link(dst);
    }
    let hard = AtomicBool::new(true);
    let reused = AtomicUsize::new(0);
    fs::create_dir_all(dst)?;
    let entries: Vec<fs::DirEntry> = fs::read_dir(src)?.collect::<std::io::Result<_>>()?;
    let total = entries.len();
    // entries in parallel: an entry the previous clone has (a dir there too) is brought up to date and moved over
    entries.par_iter().try_for_each(|e| -> Result<()> {
        let (from, to) = (e.path(), dst.join(e.file_name()));
        let prev = old
            .map(|o| o.join(e.file_name()))
            .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir()));
        match prev {
            Some(prev) if e.file_type()?.is_dir() => {
                sync_tree(&from, &prev, &hard)?;
                fs::rename(&prev, &to).with_context(|| format!("moving {}", prev.display()))?;
                reused.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            _ => link_entry(e, &to, &hard),
        }
    })?;
    let how = if hard.load(Ordering::Relaxed) {
        "hard-linked"
    } else {
        "copied"
    };
    Ok(match reused.load(Ordering::Relaxed) {
        0 => how.to_string(),
        n => format!("{how} ({n} of {total} entries reused)"),
    })
}

/// `src`'s tree at `dst`: dirs made, files hard-linked (copied once a hard link fails: another filesystem), links
/// recreated as they are. Top-level entries in parallel.
fn link_tree(src: &Path, dst: &Path, hard: &AtomicBool) -> Result<()> {
    fs::create_dir_all(dst)?;
    let entries: Vec<fs::DirEntry> = fs::read_dir(src)?.collect::<std::io::Result<_>>()?;
    entries
        .par_iter()
        .try_for_each(|e| link_entry(e, &dst.join(e.file_name()), hard))
}

/// One entry of a tree at `to`: a link recreated, a dir's tree linked, a file hard-linked (or copied).
fn link_entry(e: &fs::DirEntry, to: &Path, hard: &AtomicBool) -> Result<()> {
    let from = e.path();
    let kind = e.file_type()?;
    if kind.is_symlink() {
        copy_link(&from, to)
    } else if kind.is_dir() {
        link_tree(&from, to, hard)
    } else {
        link_file(&from, to, hard)
    }
}

fn link_file(from: &Path, to: &Path, hard: &AtomicBool) -> Result<()> {
    if hard.load(Ordering::Relaxed) && fs::hard_link(from, to).is_ok() {
        return Ok(());
    }
    hard.store(false, Ordering::Relaxed);
    fs::copy(from, to).with_context(|| format!("copying {}", from.display()))?;
    Ok(())
}

/// `dst` (a previous clone of `src`) made a clone of `src` as it is now: a file that's still the same file stays
/// (creating hundreds of thousands of hard links is what cloning costs, Windows' most); other files linked anew, links
/// recreated (they're rewritten after the clone), what `src` no longer has removed.
fn sync_tree(src: &Path, dst: &Path, hard: &AtomicBool) -> Result<()> {
    let mut have: HashMap<std::ffi::OsString, fs::DirEntry> = fs::read_dir(dst)?
        .map(|e| e.map(|e| (e.file_name(), e)))
        .collect::<std::io::Result<_>>()?;
    for e in fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        let kind = e.file_type()?;
        let prev = have.remove(&e.file_name());
        let prev_kind = prev.as_ref().map(|p| p.file_type()).transpose()?;
        if kind.is_dir() && prev_kind.is_some_and(|k| k.is_dir()) {
            sync_tree(&e.path(), &to, hard)?;
            continue;
        }
        if kind.is_file()
            && prev_kind.is_some_and(|k| k.is_file())
            && same_file(&e, prev.as_ref().unwrap())
        {
            continue;
        }
        if prev.is_some() {
            crate::platform::remove_link(&to);
        }
        link_entry(&e, &to, hard)?;
    }
    for e in have.into_values() {
        crate::platform::remove_link(&e.path());
    }
    Ok(())
}

/// Whether a clone's file is still the source's: the same file (a hard link of it: inode on Unix), or on Windows -
/// where telling that needs a handle per file - its size and modification time from the directory listing.
fn same_file(src: &fs::DirEntry, clone: &fs::DirEntry) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirEntryExt;
        src.ino() == clone.ino()
    }
    #[cfg(not(unix))]
    {
        match (src.metadata(), clone.metadata()) {
            (Ok(a), Ok(b)) => {
                a.len() == b.len()
                    && a.modified()
                        .ok()
                        .is_some_and(|t| b.modified().ok() == Some(t))
            }
            _ => false,
        }
    }
}

/// The link `from` recreated at `to`, its target as it is.
fn copy_link(from: &Path, to: &Path) -> Result<()> {
    let target = fs::read_link(from)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, to)?;
    #[cfg(windows)]
    {
        let target = if target.is_relative() {
            from.parent().unwrap_or(from).join(&target)
        } else {
            target
        };
        if target.is_dir() {
            crate::platform::link_dir_absolute(&target, to)?;
        } else {
            crate::platform::link_file(&target, to)?;
        }
    }
    Ok(())
}

/// The clone's links kept inside it: each entry's dependency links (`<entry>/node_modules/<name>`, scoped ones a
/// level down) and the hidden hoist's (`node_modules/<name>`). An entry the workspace's store links to (a global
/// virtual store's node) becomes a clone of its own.
fn relink(tmp: &Path, map: &StoreMap) -> Result<()> {
    let entries: Vec<fs::DirEntry> = fs::read_dir(tmp)?.collect::<std::io::Result<_>>()?;
    entries.par_iter().try_for_each(|e| -> Result<()> {
        let name = e.file_name().to_string_lossy().to_string();
        let kind = e.file_type()?;
        let (dir, orig, materialized) = if kind.is_symlink() {
            let Some(real) = map
                .linked
                .iter()
                .find(|(_, n)| **n == name)
                .map(|(p, _)| p.clone())
            else {
                return Ok(());
            };
            crate::platform::remove_link(&e.path());
            clone_tree(&real, &e.path(), None)?;
            (e.path(), real, true)
        } else if kind.is_dir() {
            (e.path(), map.ws_store.join(&name), false)
        } else {
            return Ok(());
        };
        // the hidden hoist is a node_modules itself; an entry holds its package and dependencies in one
        let hoist = name == "node_modules";
        let (dir, orig) = if hoist {
            (dir, orig)
        } else {
            (dir.join("node_modules"), orig.join("node_modules"))
        };
        relink_level(&dir, &orig, "", materialized, map)?;
        if hoist {
            if let Some(ws_nm) = map.ws_store.parent() {
                drop_root_names_from_hoist(&dir, ws_nm);
            }
        }
        Ok(())
    })
}

/// pnpm never hoists a name the root links itself (the root importer's own dependencies): a hidden-hoist entry of
/// such a name is what an older install left behind, and a package's undeclared lookup would reach it instead of the
/// root's (an `@types/react` 18 next to the root's 19). Out of the build's copy.
fn drop_root_names_from_hoist(hoist: &Path, ws_nm: &Path) {
    for e in fs::read_dir(hoist).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let names: Vec<(PathBuf, String)> = if name.starts_with('@') {
            fs::read_dir(e.path())
                .into_iter()
                .flatten()
                .flatten()
                .map(|s| {
                    (
                        s.path(),
                        format!("{name}/{}", s.file_name().to_string_lossy()),
                    )
                })
                .collect()
        } else if name.starts_with('.') {
            continue;
        } else {
            vec![(e.path(), name)]
        };
        for (path, pkg) in names {
            if ws_nm.join(&pkg).symlink_metadata().is_ok()
                && path
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_symlink())
            {
                crate::platform::remove_link(&path);
            }
        }
    }
}

/// The links of a `node_modules` (`dir`, a clone of `orig`; `scope/` for a scope's dir in it), scoped packages'
/// included.
fn relink_level(
    dir: &Path,
    orig: &Path,
    scope: &str,
    materialized: bool,
    map: &StoreMap,
) -> Result<()> {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let kind = e.file_type()?;
        let name = e.file_name();
        let package = format!("{scope}{}", name.to_string_lossy());
        if kind.is_symlink() {
            relink_one(&e.path(), &orig.join(&name), &package, materialized, map)?;
        } else if kind.is_dir() && scope.is_empty() && package.starts_with('@') {
            relink_level(
                &e.path(),
                &orig.join(&name),
                &format!("{package}/"),
                materialized,
                map,
            )?;
        }
    }
    Ok(())
}

/// A link of the clone (`link`, package `package`, cloned from `orig`): left alone when it already lands inside the
/// store, else pointed at the store's copy of its target; a link out of the store to what the workspace's
/// node_modules has at the top (a workspace component, Bit's runtime) goes through the build root's top-level link,
/// as legacy's capsules link components to each other (a built component's package is its capsule); else at the
/// target itself.
fn relink_one(
    link: &Path,
    orig: &Path,
    package: &str,
    materialized: bool,
    map: &StoreMap,
) -> Result<()> {
    let target = fs::read_link(link)?;
    let parent = orig.parent().unwrap_or(orig);
    let at = normalize(&parent.join(&target));
    if target.is_relative() && !materialized && at.starts_with(&map.ws_store) {
        return Ok(());
    }
    let real = at.canonical().unwrap_or_else(|_| at.clone());
    if let Some(copy) = map.locate(&real) {
        return crate::platform::link_dir(&copy, link);
    }
    if map.top.get(package) == Some(&real) {
        return crate::platform::link_dir(&map.root_nm.join(package), link);
    }
    crate::platform::link_dir_absolute(&at, link)
}

/// `p` with its `.` and `..` resolved lexically (no filesystem access: a link's target, as the link sees it).
pub(crate) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "bitx-build-store-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&d).unwrap();
        d.canonical().unwrap()
    }

    /// a pnpm-like install: `a` depends on `b`, `b` is hoisted, `c` (outside the store) is linked by `a` absolutely,
    /// and `w` (a workspace component, linked at the top too) relatively
    fn install(ws: &Path, outside: &Path) {
        let store = ws.join("node_modules/.pnpm");
        for (entry, pkg) in [("a@1.0.0", "a"), ("b@1.0.0", "b")] {
            let dir = store.join(entry).join("node_modules").join(pkg);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("package.json"), format!("{{\"name\":\"{pkg}\"}}")).unwrap();
        }
        fs::create_dir_all(outside).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                "../../b@1.0.0/node_modules/b",
                store.join("a@1.0.0/node_modules/b"),
            )
            .unwrap();
            std::os::unix::fs::symlink(outside, store.join("a@1.0.0/node_modules/c")).unwrap();
            fs::create_dir_all(store.join("node_modules")).unwrap();
            std::os::unix::fs::symlink("../b@1.0.0/node_modules/b", store.join("node_modules/b"))
                .unwrap();
            fs::create_dir_all(ws.join("comps/w")).unwrap();
            std::os::unix::fs::symlink("../comps/w", ws.join("node_modules/w")).unwrap();
            std::os::unix::fs::symlink("../../../../comps/w", store.join("a@1.0.0/node_modules/w"))
                .unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_store_is_cloned_with_its_links_inside_it_and_reused() {
        let base = scratch("clone");
        let (ws, root, outside) = (base.join("ws"), base.join("root"), base.join("elsewhere/c"));
        install(&ws, &outside);
        let root_nm = root.join("node_modules");
        let map = ensure(&ws.join("node_modules"), &root_nm).unwrap().unwrap();
        let store = root_nm.join(STORE_DIR);
        // the relative link resolves inside the clone; the outside one still reaches its target
        assert_eq!(
            store.join("a@1.0.0/node_modules/b").canonical().unwrap(),
            store.join("b@1.0.0/node_modules/b").canonical().unwrap()
        );
        assert_eq!(
            store.join("a@1.0.0/node_modules/c").canonical().unwrap(),
            outside
        );
        assert!(store
            .join("node_modules/b/package.json")
            .canonical()
            .unwrap()
            .starts_with(store.canonical().unwrap()));
        // the workspace component goes through the root's own top-level link (a built one's points at its capsule)
        assert_eq!(
            fs::read_link(store.join("a@1.0.0/node_modules/w")).unwrap(),
            PathBuf::from("../../../w")
        );
        let real_a = ws
            .join("node_modules/.pnpm/a@1.0.0/node_modules/a")
            .canonical()
            .unwrap();
        assert_eq!(
            map.locate(&real_a),
            Some(store.join("a@1.0.0/node_modules/a"))
        );
        // the same install: the store stays (a marker inside it survives)
        fs::write(store.join("marker"), "").unwrap();
        ensure(&ws.join("node_modules"), &root_nm).unwrap().unwrap();
        assert!(store.join("marker").exists());
        // a changed install: cloned again, nothing left beside it
        fs::create_dir_all(ws.join("node_modules/.pnpm/d@1.0.0/node_modules/d")).unwrap();
        ensure(&ws.join("node_modules"), &root_nm).unwrap().unwrap();
        assert!(!store.join("marker").exists() && store.join("d@1.0.0/node_modules/d").is_dir());
        let left: Vec<String> = fs::read_dir(&root_nm)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(left, vec![STORE_DIR.to_string()]);
        // (the replaced store is removed in the background)
        let _ = fs::remove_dir_all(&base);
    }

    /// a workspace component's package dir, copied into the build root: its compiled code resolves its dependencies
    /// from the build's store (one copy of each package, as the capsules have), never the workspace's
    #[cfg(unix)]
    #[test]
    fn a_materialized_component_resolves_from_the_builds_store() {
        let base = scratch("materialize");
        let (ws, root, outside) = (base.join("ws"), base.join("root"), base.join("elsewhere/c"));
        install(&ws, &outside);
        // bitx's link of a component: a real dir with its sources linked, its dist and its dependency links
        let comp = ws.join("node_modules/@s/theme");
        fs::create_dir_all(comp.join("dist")).unwrap();
        fs::create_dir_all(comp.join("node_modules")).unwrap();
        fs::write(
            comp.join("package.json"),
            "{\"name\":\"@s/theme\",\"_bit_local\":true}",
        )
        .unwrap();
        fs::write(comp.join("dist/index.js"), "require('b')").unwrap();
        fs::write(ws.join("comps/w/index.ts"), "export const w = 1;").unwrap();
        std::os::unix::fs::symlink(ws.join("comps/w/index.ts"), comp.join("index.ts")).unwrap();
        std::os::unix::fs::symlink(ws.join("comps/w"), comp.join("assets")).unwrap();
        std::os::unix::fs::symlink(
            "../../../.pnpm/b@1.0.0/node_modules/b",
            comp.join("node_modules/b"),
        )
        .unwrap();
        std::os::unix::fs::symlink("../../../w", comp.join("node_modules/w")).unwrap();
        let root_nm = root.join("node_modules");
        let map = ensure(&ws.join("node_modules"), &root_nm).unwrap().unwrap();
        let at = root_nm.join("@s/theme");
        map.materialize(&comp, &at).unwrap();
        let store = root_nm.join(STORE_DIR).canonical().unwrap();
        assert!(!fs::symlink_metadata(&at).unwrap().file_type().is_symlink());
        assert_eq!(
            fs::read_to_string(at.join("dist/index.js")).unwrap(),
            "require('b')"
        );
        assert!(at
            .join("dist/index.js")
            .canonical()
            .unwrap()
            .starts_with(root.canonical().unwrap()));
        assert!(at
            .join("node_modules/b/package.json")
            .canonical()
            .unwrap()
            .starts_with(&store));
        // another workspace component: through the build root's own top-level link
        assert_eq!(
            fs::read_link(at.join("node_modules/w")).unwrap(),
            PathBuf::from("../../../w")
        );
        // its sources are copies (as a capsule's files are), never links back into the workspace - a source loaded
        // from there would resolve its imports from the workspace's node_modules; the workspace's own dir is untouched
        let root_real = root.canonical().unwrap();
        assert!(!fs::symlink_metadata(at.join("index.ts"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read_to_string(at.join("index.ts")).unwrap(),
            "export const w = 1;"
        );
        assert!(at
            .join("assets/index.ts")
            .canonical()
            .unwrap()
            .starts_with(&root_real));
        assert_eq!(
            fs::read_link(comp.join("index.ts")).unwrap(),
            ws.join("comps/w/index.ts")
        );
        assert_eq!(
            fs::read_link(comp.join("node_modules/b")).unwrap(),
            PathBuf::from("../../../.pnpm/b@1.0.0/node_modules/b")
        );
        // made again over the previous copy
        map.materialize(&comp, &at).unwrap();
        assert!(at.join("dist/index.js").is_file());
        let _ = fs::remove_dir_all(&base);
    }

    /// a materialized package's dir links that point at an ancestor - of the package (its workspace dir) or of the
    /// dir being copied - are left out instead of copied forever
    #[cfg(unix)]
    #[test]
    fn a_materialized_package_s_links_to_an_ancestor_are_left_out() {
        let base = scratch("loops");
        let (ws, root, outside) = (base.join("ws"), base.join("root"), base.join("elsewhere/c"));
        install(&ws, &outside);
        let comp = ws.join("node_modules/@s/loop");
        fs::create_dir_all(&comp).unwrap();
        fs::write(comp.join("package.json"), "{\"name\":\"@s/loop\"}").unwrap();
        // the workspace (an ancestor of the package) linked in, and a source dir whose link points back up at it
        fs::create_dir_all(ws.join("comps/loop/assets")).unwrap();
        fs::write(ws.join("comps/loop/assets/a.svg"), "<svg/>").unwrap();
        std::os::unix::fs::symlink("..", ws.join("comps/loop/assets/up")).unwrap();
        std::os::unix::fs::symlink(&ws, comp.join("workspace")).unwrap();
        std::os::unix::fs::symlink(ws.join("comps/loop"), comp.join("src")).unwrap();
        let root_nm = root.join("node_modules");
        let map = ensure(&ws.join("node_modules"), &root_nm).unwrap().unwrap();
        let at = root.join(".bitx-deps/@s/loop");
        map.materialize(&comp, &at).unwrap();
        assert!(
            fs::symlink_metadata(at.join("workspace")).is_err(),
            "a link to the package's own ancestor is dropped"
        );
        assert_eq!(
            fs::read_to_string(at.join("src/assets/a.svg")).unwrap(),
            "<svg/>"
        );
        assert!(
            !at.join("src/assets/up").exists(),
            "a link back up the copied tree isn't followed"
        );
        let _ = fs::remove_dir_all(&base);
    }

    /// a hidden-hoist entry of a name the root links (an older install's) stays out of the build's copy
    #[cfg(unix)]
    #[test]
    fn a_hoisted_name_the_root_links_is_dropped() {
        let base = scratch("hoist");
        let (ws, root, outside) = (base.join("ws"), base.join("root"), base.join("elsewhere/c"));
        install(&ws, &outside);
        let store = ws.join("node_modules/.pnpm");
        // the root links `b` too (its own version): the hoisted `b` is stale; scoped likewise
        std::os::unix::fs::symlink(".pnpm/b@1.0.0/node_modules/b", ws.join("node_modules/b"))
            .unwrap();
        let typed = store.join("@types+r@18.0.0/node_modules/@types/r");
        fs::create_dir_all(&typed).unwrap();
        fs::create_dir_all(store.join("node_modules/@types")).unwrap();
        std::os::unix::fs::symlink(
            "../../@types+r@18.0.0/node_modules/@types/r",
            store.join("node_modules/@types/r"),
        )
        .unwrap();
        fs::create_dir_all(ws.join("node_modules/@types")).unwrap();
        std::os::unix::fs::symlink(
            "../.pnpm/@types+r@18.0.0/node_modules/@types/r",
            ws.join("node_modules/@types/r"),
        )
        .unwrap();
        let root_nm = root.join("node_modules");
        ensure(&ws.join("node_modules"), &root_nm).unwrap().unwrap();
        let hoist = root_nm.join(STORE_DIR).join("node_modules");
        assert!(
            hoist.join("b").symlink_metadata().is_err()
                && hoist.join("@types/r").symlink_metadata().is_err()
        );
        // the workspace's own install is untouched
        assert!(store.join("node_modules/b").symlink_metadata().is_ok());
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_store_entry_becomes_a_clone_of_its_own() {
        let base = scratch("linked");
        let (ws, root, outside) = (base.join("ws"), base.join("root"), base.join("elsewhere/c"));
        install(&ws, &outside);
        // b's node lives in a global virtual store, linked into the workspace's store
        let gvs = base.join("gvs/hash-b");
        fs::create_dir_all(gvs.parent().unwrap()).unwrap();
        fs::rename(ws.join("node_modules/.pnpm/b@1.0.0"), &gvs).unwrap();
        std::os::unix::fs::symlink(&gvs, ws.join("node_modules/.pnpm/b@1.0.0")).unwrap();
        let root_nm = root.join("node_modules");
        ensure(&ws.join("node_modules"), &root_nm).unwrap().unwrap();
        let store = root_nm.join(STORE_DIR).canonical().unwrap();
        assert!(!fs::symlink_metadata(store.join("b@1.0.0"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(store
            .join("a@1.0.0/node_modules/b/package.json")
            .canonical()
            .unwrap()
            .starts_with(&store));
        fs::remove_dir_all(&base).unwrap();
    }

    /// a re-clone after a reinstall reuses the previous clone's entries, brought up to date with the install
    #[test]
    fn a_reclone_reuses_the_previous_entries_up_to_date() {
        let base = scratch("reuse");
        let (src, first, second) = (base.join("src"), base.join("first"), base.join("second"));
        let write = |p: &Path, s: &str| {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, s).unwrap();
        };
        write(&src.join("a@1/node_modules/a/index.js"), "a");
        write(&src.join("a@1/node_modules/a/gone.js"), "gone");
        write(&src.join("b@1/node_modules/b/index.js"), "b");
        // (APFS clones the whole tree at once: nothing to reuse, nothing stale either)
        let cloned = clone_tree(&src, &first, None).unwrap() == "cloned";
        // reinstalled: a's file changed (another file now), one removed, one added; b removed, c added
        fs::remove_dir_all(&src).unwrap();
        write(&src.join("a@1/node_modules/a/index.js"), "a, changed");
        write(&src.join("a@1/node_modules/a/lib/new.js"), "new");
        write(&src.join("c@1/node_modules/c/index.js"), "c");
        let how = clone_tree(&src, &second, Some(&first)).unwrap();
        assert_eq!(
            how,
            if cloned {
                "cloned"
            } else {
                "hard-linked (1 of 2 entries reused)"
            }
        );
        let read = |p: &str| fs::read_to_string(second.join(p)).unwrap();
        assert_eq!(read("a@1/node_modules/a/index.js"), "a, changed");
        assert_eq!(read("a@1/node_modules/a/lib/new.js"), "new");
        assert_eq!(read("c@1/node_modules/c/index.js"), "c");
        assert!(
            !second.join("a@1/node_modules/a/gone.js").exists() && !second.join("b@1").exists()
        );
        // the reused entry left the previous clone; what it doesn't reuse stays there to be discarded
        if !cloned {
            assert!(!first.join("a@1").exists() && first.join("b@1").exists());
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_path_normalizes_lexically() {
        assert_eq!(
            normalize(Path::new("/s/a/node_modules/../../b/node_modules/b")),
            PathBuf::from("/s/b/node_modules/b")
        );
    }
}
