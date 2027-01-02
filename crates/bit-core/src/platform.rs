//! What differs between macOS, Linux and Windows, in one place: the home directory, links (symlinks on
//! Unix; junctions for directories and symlink → hard link → copy for files on Windows, so nothing
//! needs admin rights or developer mode), and finding executables (`PATHEXT`, `.cmd` shims).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The user's home directory (`HOME` on Unix, the profile directory on Windows).
pub fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// `fs::canonicalize`, without Windows' verbatim prefix on drive paths (`\\?\C:\…` → `C:\…`): Node can't take one
/// (`realpathSync` fails with "EISDIR: illegal operation on a directory, lstat 'C:'"), and paths canonicalized here
/// never mix the two forms when compared. (A `\\?\UNC\…` path stays as it is.)
pub fn canonicalize(p: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    let c = fs::canonicalize(p)?;
    #[cfg(windows)]
    {
        if let Some(s) = c.to_str() {
            let b = s.as_bytes();
            if s.starts_with(r"\\?\") && b.len() > 6 && b[4].is_ascii_alphabetic() && b[5] == b':' && b[6] == b'\\' {
                return Ok(PathBuf::from(&s[4..]));
            }
        }
    }
    Ok(c)
}

/// [`canonicalize`] as a method: `path.canonical()` where `path.canonicalize()` would be.
pub trait Canonical {
    fn canonical(&self) -> std::io::Result<PathBuf>;
}

impl Canonical for Path {
    fn canonical(&self) -> std::io::Result<PathBuf> {
        canonicalize(self)
    }
}

/// `~/.bitx` (store, caches, the env host's files).
pub fn bitx_dir() -> PathBuf {
    home_dir().join(".bitx")
}

/// The package store's base directory: `BITX_STORE`, else the global config's `package-manager.cache` (legacy's
/// package-manager cache directory, which Ripple CI points at its cache volume), else `~/.bitx/store`.
pub fn store_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("BITX_STORE").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    static CONFIGURED: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    CONFIGURED
        .get_or_init(|| crate::global_config::GlobalConfig::load().get("package-manager.cache").map(|v| v.trim().trim_matches('\'').trim_matches('"').to_string()).filter(|v| !v.is_empty()).map(PathBuf::from))
        .clone()
        .unwrap_or_else(|| bitx_dir().join("store"))
}

/// Link directory `link` → `target`, replacing what's there: a relative symlink on Unix, a junction
/// (absolute, no privileges needed) on Windows.
pub fn link_dir(target: &Path, link: &Path) -> Result<()> {
    if let Some(p) = link.parent() {
        fs::create_dir_all(p)?;
    }
    #[cfg(unix)]
    {
        let rel = relative(link.parent().unwrap(), target);
        replace_symlink(&rel, link)?;
    }
    #[cfg(windows)]
    {
        let abs = absolute(target);
        if junction::get_target(link).ok().as_deref() == Some(abs.as_path()) {
            return Ok(());
        }
        remove_link(link);
        junction::create(&abs, link).with_context(|| format!("linking {}", link.display()))?;
    }
    Ok(())
}

/// Link directory `link` → `target` by its absolute path: for targets outside the workspace (Bit's runtime in
/// ~/.bitx), which a relative link would lose when the workspace is moved or copied to another depth.
pub fn link_dir_absolute(target: &Path, link: &Path) -> Result<()> {
    if let Some(p) = link.parent() {
        fs::create_dir_all(p)?;
    }
    let abs = absolute(target);
    #[cfg(unix)]
    {
        replace_symlink(&abs, link)?;
    }
    #[cfg(windows)]
    {
        if junction::get_target(link).ok().as_deref() == Some(abs.as_path()) {
            return Ok(());
        }
        remove_link(link);
        junction::create(&abs, link).with_context(|| format!("linking {}", link.display()))?;
    }
    Ok(())
}

/// Link file `link` → `target` (absolute): a symlink on Unix; on Windows a symlink when allowed, else a
/// hard link (same volume), else a copy.
pub fn link_file(target: &Path, link: &Path) -> Result<()> {
    if let Some(p) = link.parent() {
        fs::create_dir_all(p)?;
    }
    #[cfg(unix)]
    {
        replace_symlink(target, link)?;
    }
    #[cfg(windows)]
    {
        if fs::read_link(link).ok().as_deref() == Some(target) {
            return Ok(());
        }
        // made beside it and renamed over it (MoveFileEx replaces a file or file symlink), as replace_symlink does on
        // Unix: two linkers of one path at once (an import and a watcher's compile) never find it half-replaced
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let name = link.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if fs::symlink_metadata(link).is_ok_and(|m| m.is_dir()) {
            remove_link(link);
        }
        let tmp = link.with_file_name(format!(".{name}.bitx-link-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
        if std::os::windows::fs::symlink_file(target, &tmp).is_err() && fs::hard_link(target, &tmp).is_err() {
            fs::copy(target, &tmp).with_context(|| format!("copying {}", link.display()))?;
        }
        if let Err(e) = fs::rename(&tmp, link) {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("linking {}", link.display()));
        }
    }
    Ok(())
}

/// Set a directory's modification time (`node_modules` given back its own: see `install::NodeModulesMtime`).
pub fn set_dir_mtime(dir: &Path, mtime: std::time::SystemTime) -> std::io::Result<()> {
    #[cfg(windows)]
    let f = {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_WRITE_ATTRIBUTES on a directory handle (FILE_FLAG_BACKUP_SEMANTICS)
        fs::OpenOptions::new().access_mode(0x0100).custom_flags(0x0200_0000).open(dir)?
    };
    #[cfg(not(windows))]
    let f = fs::File::open(dir)?;
    f.set_modified(mtime)
}

/// Write `path` whole, replacing what's there (a file, or a link - never written through) by renaming a temporary
/// file beside it over it: a reader at the same time sees the old content or the new, never a half-written file.
pub fn write_replacing(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.bitx-write-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let written = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.with_context(|| format!("writing {}", path.display()))
}

/// Write a file that holds a secret (the bit.cloud token, the signing key) whole, readable by its owner alone: a
/// temporary file beside it, created 0600, renamed over it - so an existing file that was 0644 ends up 0600 too, and
/// a reader at the same time sees the old content or the new. A missing parent directory is created 0700. A link at
/// `path` is written through (a dotfiles repo's ~/.npmrc stays a link). Windows: no permissions to set.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    write_secret_file(path, bytes, 0o600)
}

/// [`write_private`], the file left at `mode` (unix; ~/.npmrc keeps a mode of its own when only its owner can read
/// it).
pub fn write_secret_file(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let path = &match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty() && !d.exists()) {
        create_private_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.bitx-write-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        // exactly `mode`, whatever the umask
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.with_context(|| format!("writing {}", path.display()))
}

/// `create_dir_all`, `dir` itself - a directory that holds secrets - created 0700 (unix; its ancestors as usual). An
/// existing one stays as it is.
pub fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    match b.create(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        r => r,
    }
}

/// Remove a link (or file / empty junction) at `path`, ignoring absence.
pub fn remove_link(path: &Path) {
    if fs::symlink_metadata(path).is_err() {
        return;
    }
    #[cfg(windows)]
    {
        if junction::exists(path).unwrap_or(false) {
            let _ = junction::delete(path);
            let _ = fs::remove_dir(path);
            return;
        }
    }
    let _ = fs::remove_file(path).or_else(|_| fs::remove_dir_all(path));
}

/// Remove the link at `path` itself (never what it points at): a file or a symlink; on Windows also a directory
/// link (a junction or a directory symlink), which `remove_file` refuses ("Access is denied") and `remove_dir` takes.
pub fn remove_symlink(path: &Path) -> std::io::Result<()> {
    let removed = fs::remove_file(path);
    #[cfg(windows)]
    if removed.is_err() && fs::remove_dir(path).is_ok() {
        return Ok(());
    }
    removed
}

/// An executable on PATH: `name`, plus `PATHEXT` extensions on Windows (`node.exe`, `bit.cmd`).
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT".into()).split(';').filter(|e| !e.is_empty()).map(|e| e.to_ascii_lowercase()).collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for ext in &exts {
            let cand = dir.join(format!("{name}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// A command line run by the system shell, as npm runs scripts: `sh -c <line>`, or on Windows
/// `cmd /d /s /c "<line>"` with the line passed verbatim. std's own argument quoting (`\"`) is for programs that
/// parse their command line like MSVC's runtime, and cmd doesn't: `node -e "require('fs')…"` reached node cut at
/// its first space.
pub fn shell(line: &str) -> std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("cmd");
        c.args(["/d", "/s", "/c"]).raw_arg(format!("\"{line}\""));
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = std::process::Command::new("sh");
        c.arg("-c").arg(line);
        c
    }
}

/// Windows: this process's own standard handles (stdin, stdout, stderr) no longer inherited by every child it starts.
/// std spawns with handle inheritance on, which passes a child *every* inheritable handle of this process - its
/// standard ones included, whatever the child's own stdio is - and on down to what the child starts. A daemon a
/// lifecycle script leaves running would hold the pipe a caller reads bitx's output through (a test, `execSync`)
/// until it exits. Children still get them where asked (`Stdio::inherit`): std duplicates a handle for each child.
/// Unix: nothing (std's descriptors are close-on-exec; a child gets only its own 0-2).
pub fn keep_std_handles_from_children() {
    #[cfg(windows)]
    {
        type Handle = *mut core::ffi::c_void;
        extern "system" {
            fn GetStdHandle(which: u32) -> Handle;
            fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
        }
        const HANDLE_FLAG_INHERIT: u32 = 0x1;
        // STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE
        for which in [-10i32, -11, -12] {
            unsafe {
                let h = GetStdHandle(which as u32);
                if !h.is_null() && h as isize != -1 {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
    }
}

/// The executable file name of a program (`node` → `node.exe` on Windows).
pub fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_string() }
}

/// `node_modules/.bin/<cmd>` for a package's bin: a symlink on Unix; `.cmd`, `.ps1` and sh shims on
/// Windows (like npm's cmd-shim), running the script with node.
pub fn link_bin(target: &Path, bin_dir: &Path, cmd: &str) -> Result<()> {
    fs::create_dir_all(bin_dir)?;
    #[cfg(unix)]
    {
        link_dir_or_file_rel(target, &bin_dir.join(cmd))?;
        // the bin runs through the link: its file executable, as npm and pnpm make it (a package published without the
        // mode - tsdx's dist/index.js is 644 in its tarball - is otherwise "Permission denied")
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(target) {
            let mode = meta.permissions().mode();
            if meta.is_file() && mode & 0o111 != 0o111 {
                let _ = fs::set_permissions(target, fs::Permissions::from_mode(mode | 0o111));
            }
        }
    }
    #[cfg(windows)]
    {
        let rel = relative(bin_dir, target).to_string_lossy().replace('/', "\\");
        fs::write(bin_dir.join(format!("{cmd}.cmd")), format!("@ECHO off\r\nnode \"%~dp0\\{rel}\" %*\r\n"))?;
        fs::write(bin_dir.join(format!("{cmd}.ps1")), format!("#!/usr/bin/env pwsh\r\n& node \"$PSScriptRoot\\{rel}\" $args\r\nexit $LASTEXITCODE\r\n"))?;
        fs::write(bin_dir.join(cmd), format!("#!/bin/sh\nexec node \"$(dirname \"$0\")/{}\" \"$@\"\n", rel.replace('\\', "/")))?;
    }
    Ok(())
}

#[cfg(unix)]
fn link_dir_or_file_rel(target: &Path, link: &Path) -> Result<()> {
    replace_symlink(&relative(link.parent().unwrap(), target), link)
}

/// Make `link` a symlink to `target` (as given: relative to the link's directory, or absolute), replacing what's
/// there atomically: anything already at the path is replaced by a link made under a temporary name beside it and
/// renamed over the path (nothing there: the link is made in place). Two processes
/// linking the same path at once (an import's link step and a watcher compiling the component it just imported)
/// both succeed and the path is never missing - removing it first and then creating it left a window where the
/// other's link landed in between ("File exists"). A real directory there can't be renamed over: it goes first.
#[cfg(unix)]
fn replace_symlink(target: &Path, link: &Path) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = link.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut attempt = 0;
    loop {
        match fs::read_link(link) {
            Ok(t) if t == target => return Ok(()),
            // nothing there (the common case: a fresh node_modules): made in place, one call; a link that lands
            // meanwhile ("File exists") is replaced below
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::os::unix::fs::symlink(target, link) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                made => return made.with_context(|| format!("linking {}", link.display())),
            },
            _ => {}
        }
        if fs::symlink_metadata(link).is_ok_and(|m| m.is_dir()) {
            let _ = fs::remove_dir_all(link);
        }
        let tmp = link.with_file_name(format!(".{name}.bitx-link-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
        let made = std::os::unix::fs::symlink(target, &tmp).and_then(|()| fs::rename(&tmp, link));
        let Err(e) = made else { return Ok(()) };
        let _ = fs::remove_file(&tmp);
        // another process put a directory there meanwhile, or pruned our temporary link: look again
        attempt += 1;
        if attempt == 3 {
            return Err(e).with_context(|| format!("linking {}", link.display()));
        }
    }
}

/// Path from directory `from` to `to` (both absolute).
pub fn relative(from: &Path, to: &Path) -> PathBuf {
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..f.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c);
    }
    out
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn absolute_links_survive_a_moved_workspace() {
        let base = std::env::temp_dir().join(format!("bitx-abs-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target = base.join("runtime/pkg");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("index.js"), "x").unwrap();
        let link = base.join("ws/node_modules/pkg");
        super::link_dir_absolute(&target, &link).unwrap();
        assert!(std::fs::read_link(&link).unwrap().is_absolute());
        // the workspace moved one level deeper: the link still resolves
        std::fs::create_dir_all(base.join("deeper")).unwrap();
        std::fs::rename(base.join("ws"), base.join("deeper/ws")).unwrap();
        assert!(base.join("deeper/ws/node_modules/pkg/index.js").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    use super::*;
    #[test]
    fn links_directories_and_files() {
        let dir = std::env::temp_dir().join(format!("bitx-platform-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(dir.join("pkg")).unwrap();
        fs::write(dir.join("pkg/index.js"), "x").unwrap();
        link_dir(&dir.join("pkg"), &dir.join("nm/pkg")).unwrap();
        assert_eq!(fs::read_to_string(dir.join("nm/pkg/index.js")).unwrap(), "x");
        link_dir(&dir.join("pkg"), &dir.join("nm/pkg")).unwrap(); // idempotent
        link_file(&dir.join("pkg/index.js"), &dir.join("copy/index.js")).unwrap();
        assert_eq!(fs::read_to_string(dir.join("copy/index.js")).unwrap(), "x");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Two linkers of the same paths at once (an import and a watcher's compile) both succeed: no "File exists".
    #[test]
    fn concurrent_links_of_one_path_all_succeed() {
        let dir = std::env::temp_dir().join(format!("bitx-platform-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.js"), "a").unwrap();
        fs::write(dir.join("b.js"), "b").unwrap();
        for round in 0..50 {
            let link = dir.join(format!("nm/pkg{round}/index.js"));
            std::thread::scope(|s| {
                for i in 0..8 {
                    let (dir, link) = (&dir, &link);
                    s.spawn(move || link_file(&dir.join(if i % 2 == 0 { "a.js" } else { "b.js" }), link).unwrap());
                }
            });
            assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    /// A secret's file is 0600 in a 0700 directory it creates; one that was 0644 ends up 0600; nothing left beside it.
    #[cfg(unix)]
    #[test]
    fn private_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("bitx-private-{}", uuid::Uuid::new_v4().simple()));
        let file = base.join("config").join("config.json");
        write_private(&file, b"{\"user.token\":\"fake-token\"}").unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&base.join("config")), 0o700);
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\"user.token\":\"fake-token\"}");
        // an existing install's world-readable file
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&file, b"{}").unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(fs::read_to_string(&file).unwrap(), "{}");
        assert_eq!(fs::read_dir(base.join("config")).unwrap().count(), 1, "no temporary file left");
        // an existing directory keeps its mode
        let open_dir = base.join("open");
        fs::create_dir_all(&open_dir).unwrap();
        fs::set_permissions(&open_dir, fs::Permissions::from_mode(0o755)).unwrap();
        write_private(&open_dir.join("f"), b"x").unwrap();
        assert_eq!(mode(&open_dir), 0o755);
        assert_eq!(mode(&open_dir.join("f")), 0o600);
        // a narrower mode is kept exactly; a link is written through, still a link
        write_secret_file(&open_dir.join("ro"), b"x", 0o400).unwrap();
        assert_eq!(mode(&open_dir.join("ro")), 0o400);
        std::os::unix::fs::symlink(open_dir.join("f"), base.join("link")).unwrap();
        write_private(&base.join("link"), b"through").unwrap();
        assert!(fs::symlink_metadata(base.join("link")).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(open_dir.join("f")).unwrap(), "through");
        fs::remove_dir_all(&base).unwrap();
    }
}

pub use crate::net::HttpAgent;

/// The HTTP client every non-install request uses (scope servers, bit.cloud, its APIs): Bit's proxy, no-proxy and
/// TLS settings as legacy's scope requests honor them ([`crate::net`]), `configure` adding timeouts and status
/// handling. `purpose` labels its requests ("scope", "bit-cloud", ...).
pub fn http_agent(purpose: &'static str, configure: impl Fn(ureq::config::ConfigBuilder<ureq::typestate::AgentScope>) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope>) -> HttpAgent {
    crate::net::http_agent(purpose, configure)
}
