//! `bitx link --as bit`: a `bit` command that runs bitx, created next to the bitx that ran (npm's global bin
//! directory for the npm package, else the directory of the bitx on PATH), for teams moving from the classic CLI
//! whose scripts and habits say `bit`. Opt-in, and undone with `--remove`.

use bit_core::program::BIT;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;

use crate::pretty::Style;

/// A line in the Windows shim that marks it as bitx's (what `--remove` and a second run recognize).
const SHIM_MARK: &str = "REM created by bitx link --as";

/// What the link runs.
#[derive(Debug, PartialEq)]
enum Target {
    /// the bitx entry in the same directory (`bitx`, npm's `bitx.cmd`, `bitx.exe`): the link follows it through
    /// updates
    Sibling(String),
    /// the running executable, when the directory has no bitx entry (`--dir` somewhere else)
    Exe(PathBuf),
}

#[derive(Debug)]
struct Place {
    dir: PathBuf,
    target: Target,
}

pub fn link_as(name: &str, remove: bool, force: bool, dir: Option<&str>, json: bool) -> Result<()> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        bail!("--as takes a command name (e.g. bit), not a path");
    }
    let st = Style::detect();
    let place = match dir {
        Some(d) => {
            let d = std::env::current_dir()?.join(d);
            anyhow::ensure!(d.is_dir(), "{}: no such directory", d.display());
            let target = bitx_entry_in(&d)
                .map(Target::Sibling)
                .unwrap_or(Target::Exe(std::env::current_exe()?));
            Place { dir: d, target }
        }
        None => locate()?,
    };
    let mut place = place;
    if let Target::Sibling(entry) = &place.target {
        if file_stem(entry) == name {
            // run through the link itself (`bit link --as bit --remove`): the bitx it points to is the entry
            match std::fs::read_link(place.dir.join(entry))
                .ok()
                .filter(|t| t.parent().is_none_or(|p| p.as_os_str().is_empty()))
            {
                Some(t) => place.target = Target::Sibling(t.to_string_lossy().to_string()),
                None => bail!(
                    "bitx already runs as {name} here ({})",
                    place.dir.join(entry).display()
                ),
            }
        }
    }
    if remove {
        return unlink(&st, name, &place, json);
    }
    let link = link_path(&place.dir, name);
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let existing: Vec<PathBuf> = existing_commands(&place.dir, name);
    let ours = existing.iter().any(|p| is_ours(p, &place));
    if ours && existing.len() == 1 {
        report(&st, json, "linked", name, &link, &[], true);
        return Ok(());
    }
    let foreign: Vec<&PathBuf> = existing.iter().filter(|p| !is_ours(p, &place)).collect();
    if !foreign.is_empty() {
        if !force {
            bail!(
                "{} exists and isn't bitx (the classic Bit CLI?): left alone. --force moves it aside as {name}-legacy, and {BIT} link --as {name} --remove puts it back",
                foreign[0].display()
            );
        }
        for p in &foreign {
            let aside = legacy_path(p, name);
            if exists(&aside) {
                bail!(
                    "{} exists already: move it away first, {} would replace it",
                    aside.display(),
                    p.display()
                );
            }
            std::fs::rename(p, &aside).with_context(|| format!("moving {} aside", p.display()))?;
            moved.push(((*p).clone(), aside));
        }
    }
    // a stale link of ours next to a foreign command that was just moved: written again below
    for p in existing.iter().filter(|p| is_ours(p, &place)) {
        std::fs::remove_file(p).with_context(|| format!("removing {}", p.display()))?;
    }
    write_link(&link, name, &place.target)
        .with_context(|| format!("creating {}", link.display()))?;
    report(&st, json, "linked", name, &link, &moved, false);
    if !json {
        path_notes(&st, name, &place.dir, &link);
    }
    Ok(())
}

fn unlink(st: &Style, name: &str, place: &Place, json: bool) -> Result<()> {
    let link = link_path(&place.dir, name);
    let existing = existing_commands(&place.dir, name);
    let removed = match existing.iter().find(|p| is_ours(p, place)) {
        Some(p) => {
            std::fs::remove_file(p).with_context(|| format!("removing {}", p.display()))?;
            true
        }
        None => {
            if let Some(other) = existing.first() {
                bail!("{} isn't bitx's: left alone", other.display());
            }
            false
        }
    };
    // what --force moved aside comes back
    let mut restored: Vec<(PathBuf, PathBuf)> = Vec::new();
    for ext in command_exts() {
        let aside = place.dir.join(format!("{name}-legacy{ext}"));
        let back = place.dir.join(format!("{name}{ext}"));
        if exists(&aside) && !exists(&back) {
            std::fs::rename(&aside, &back)
                .with_context(|| format!("restoring {}", aside.display()))?;
            restored.push((aside, back));
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({ "removed": removed.then(|| link.display().to_string()), "restored": restored.iter().map(|(_, b)| b.display().to_string()).collect::<Vec<_>>() })
            )?
        );
        return Ok(());
    }
    match removed {
        true => println!(
            " {} {}  {}",
            st.green("✓"),
            st.bold(&format!("removed {name}")),
            st.dim(&link.display().to_string())
        ),
        false => println!(
            " {} {}",
            st.dim("·"),
            format!("no {name} link of bitx's in {}", place.dir.display())
        ),
    }
    for (aside, back) in &restored {
        println!(
            "   {} {} {} {}",
            st.cyan("↩"),
            aside.display(),
            st.dim("restored as"),
            back.display()
        );
    }
    Ok(())
}

fn report(
    st: &Style,
    json: bool,
    what: &str,
    name: &str,
    link: &Path,
    moved: &[(PathBuf, PathBuf)],
    already: bool,
) {
    if json {
        let v = json!({ what: link.display().to_string(), "already": already, "movedAside": moved.iter().map(|(from, to)| json!({ "from": from.display().to_string(), "to": to.display().to_string() })).collect::<Vec<_>>() });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return;
    }
    if already {
        println!(
            " {} {}  {}",
            st.dim("·"),
            format!("{name} already runs bitx"),
            st.dim(&link.display().to_string())
        );
        return;
    }
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!("{name} runs bitx")),
        st.dim(&link.display().to_string())
    );
    for (from, to) in moved {
        println!(
            "   {} {} {} {}",
            st.yellow("⚠"),
            from.display(),
            st.dim("moved aside as"),
            to.display()
        );
    }
    println!(
        "   {}",
        st.dim(&format!(
            "{BIT} link --as {name} --remove undoes it{}",
            if moved.is_empty() {
                ""
            } else {
                " and puts it back"
            }
        ))
    );
}

/// Where the command would be shadowed or not found: the directory off PATH, or another `name` earlier on it.
fn path_notes(st: &Style, name: &str, dir: &Path, link: &Path) {
    let Some(path) = std::env::var_os("PATH") else {
        return;
    };
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let at = dirs.iter().position(|d| canon(d) == canon(dir));
    if at.is_none() {
        println!(
            "   {} {}",
            st.yellow("⚠"),
            format!("{} isn't on PATH: add it to run {name}", dir.display())
        );
        return;
    }
    for d in &dirs[..at.unwrap_or(0)] {
        if let Some(p) = existing_commands(d, name).into_iter().next() {
            if canon(&p) != canon(link) {
                println!(
                    "   {} {}",
                    st.yellow("⚠"),
                    format!(
                        "{} comes first on PATH: {name} still runs it there",
                        p.display()
                    )
                );
                return;
            }
        }
    }
}

/// Where the running bitx was installed: npm's global bin directory for the npm package (its native binary lives
/// in a platform package under `node_modules`, run by the launcher npm linked as `bitx`), else the directory of the
/// bitx on PATH that ran (a symlink's own directory, not its target's), else the executable's own directory.
fn locate() -> Result<Place> {
    let exe = std::env::current_exe().context("finding the running bitx")?;
    let argv0 = std::env::args_os().next().map(PathBuf::from);
    let path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    locate_from(&exe, argv0.as_deref(), &path, &std::env::current_dir()?)
}

fn locate_from(exe: &Path, argv0: Option<&Path>, path: &[PathBuf], cwd: &Path) -> Result<Place> {
    if let Some(p) = npm_place(exe) {
        return Ok(p);
    }
    if exe
        .ancestors()
        .any(|a| a.file_name().is_some_and(|f| f == "node_modules"))
    {
        bail!("bitx runs from a local npm install ({}): pass --dir with the directory for the command", exe.display());
    }
    let canon = |p: &Path| std::fs::canonicalize(p).ok();
    let me = canon(exe);
    if let Some(a) = argv0 {
        let found = match a.parent().filter(|p| !p.as_os_str().is_empty()) {
            // run by a path (`./bitx`, `~/bin/bitx`)
            Some(_) => Some(cwd.join(a)),
            // run by name: the PATH entry that's this binary
            None => path
                .iter()
                .flat_map(|d| exe_names(a).into_iter().map(move |n| d.join(n)))
                .find(|c| c.is_file() && canon(c).is_some() && canon(c) == me),
        };
        if let Some(f) = found.filter(|f| canon(f).is_some() && canon(f) == me) {
            if let (Some(dir), Some(entry)) = (f.parent(), f.file_name()) {
                return Ok(Place {
                    dir: dir.to_path_buf(),
                    target: Target::Sibling(entry.to_string_lossy().to_string()),
                });
            }
        }
    }
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow!("{}: no directory", exe.display()))?;
    let entry = exe
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| "bitx".into());
    Ok(Place {
        dir: dir.to_path_buf(),
        target: Target::Sibling(entry),
    })
}

/// npm's global bin directory when `exe` is the npm package's native binary: `<prefix>/bin` (npm links `bitx`
/// there) above `<prefix>/lib/node_modules`, or on Windows `<prefix>` itself (`bitx.cmd`) above
/// `<prefix>/node_modules`. The outermost `node_modules` counts: npm nests the platform package under the
/// launcher's own `node_modules` in a global install.
fn npm_place(exe: &Path) -> Option<Place> {
    let mut nms: Vec<&Path> = exe
        .ancestors()
        .filter(|a| a.file_name().is_some_and(|f| f == "node_modules"))
        .collect();
    nms.reverse();
    for nm in nms {
        let parent = nm.parent()?;
        let mut candidates = vec![parent.to_path_buf()];
        if parent.file_name().is_some_and(|f| f == "lib") {
            if let Some(prefix) = parent.parent() {
                candidates.insert(0, prefix.join("bin"));
            }
        }
        for dir in candidates {
            for entry in ["bitx.cmd", "bitx"] {
                if (entry == "bitx.cmd") != cfg!(windows) {
                    continue;
                }
                if exists(&dir.join(entry)) {
                    return Some(Place {
                        dir,
                        target: Target::Sibling(entry.into()),
                    });
                }
            }
        }
    }
    None
}

/// The bitx command in `dir`, if there's one (npm's `bitx.cmd` first on Windows).
fn bitx_entry_in(dir: &Path) -> Option<String> {
    let names: &[&str] = if cfg!(windows) {
        &["bitx.cmd", "bitx.exe"]
    } else {
        &["bitx"]
    };
    names
        .iter()
        .find(|n| exists(&dir.join(n)))
        .map(|n| n.to_string())
}

fn exe_names(a: &Path) -> Vec<PathBuf> {
    let mut out = vec![a.to_path_buf()];
    if cfg!(windows) && a.extension().is_none() {
        out.insert(0, a.with_extension("exe"));
    }
    out
}

fn file_stem(f: &str) -> &str {
    f.strip_suffix(".cmd")
        .or_else(|| f.strip_suffix(".exe"))
        .unwrap_or(f)
}

/// The extensions a command can have in a bin directory (Windows runs `bit.cmd`, `bit.exe`, `bit.ps1` as `bit`).
fn command_exts() -> &'static [&'static str] {
    if cfg!(windows) {
        &["", ".cmd", ".exe", ".ps1", ".bat"]
    } else {
        &[""]
    }
}

fn existing_commands(dir: &Path, name: &str) -> Vec<PathBuf> {
    command_exts()
        .iter()
        .map(|e| dir.join(format!("{name}{e}")))
        .filter(|p| exists(p))
        .collect()
}

fn legacy_path(p: &Path, name: &str) -> PathBuf {
    let file = p
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = file.strip_prefix(name).unwrap_or("");
    p.with_file_name(format!("{name}-legacy{ext}"))
}

/// A file or a symlink (a dangling one too: it still takes the name).
fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

fn link_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(if cfg!(windows) {
        format!("{name}.cmd")
    } else {
        name.to_string()
    })
}

/// Whether `p` is a link this command made: a symlink to the bitx entry (or to the same file), or the Windows shim.
fn is_ours(p: &Path, place: &Place) -> bool {
    if p.extension().is_some_and(|e| e == "cmd") {
        return std::fs::read_to_string(p).is_ok_and(|s| s.contains(SHIM_MARK));
    }
    let Ok(to) = std::fs::read_link(p) else {
        return false;
    };
    let target = match &place.target {
        Target::Sibling(e) => place.dir.join(e),
        Target::Exe(x) => x.clone(),
    };
    if to == target || place.target == Target::Sibling(to.to_string_lossy().to_string()) {
        return true;
    }
    matches!((std::fs::canonicalize(p), std::fs::canonicalize(&target)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(unix)]
fn write_link(link: &Path, _name: &str, target: &Target) -> Result<()> {
    // relative to the sibling: the link survives the directory moving and follows bitx's updates
    match target {
        Target::Sibling(e) => std::os::unix::fs::symlink(e, link)?,
        Target::Exe(x) => std::os::unix::fs::symlink(x, link)?,
    }
    Ok(())
}

/// A `.cmd` shim: Windows symlinks need privileges, and npm's own `bitx` is a `.cmd` too. argv[0] is the target's
/// there, so the name it runs as goes in `BITX_INVOKED_AS` (scoped to the shim by SETLOCAL; bitx clears it at
/// startup, so nothing bitx runs inherits it).
#[cfg(not(unix))]
fn write_link(link: &Path, name: &str, target: &Target) -> Result<()> {
    std::fs::write(link, shim(name, target))?;
    Ok(())
}

#[cfg_attr(unix, allow(dead_code))]
fn shim(name: &str, target: &Target) -> String {
    let run = match target {
        Target::Sibling(e) => format!("\"%~dp0{e}\""),
        Target::Exe(x) => format!("\"{}\"", x.display()),
    };
    let env = bit_core::program::INVOKED_AS_ENV;
    format!("@ECHO off\r\n{SHIM_MARK} {name}; bitx link --as {name} --remove removes it\r\nSETLOCAL\r\nSET \"{env}={name}\"\r\n{run} %*\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-link-as-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(unix)]
    #[test]
    fn npm_global_bin_above_the_nested_platform_package() {
        let d = tmp("npm");
        let pkg = d.join("lib/node_modules/@cocycles/bitx");
        let exe = pkg.join("node_modules/@cocycles/bitx-darwin-arm64/bin/bitx");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        std::fs::create_dir_all(pkg.join("bin")).unwrap();
        std::fs::write(pkg.join("bin/bitx.js"), "").unwrap();
        std::fs::create_dir_all(d.join("bin")).unwrap();
        std::os::unix::fs::symlink(
            "../lib/node_modules/@cocycles/bitx/bin/bitx.js",
            d.join("bin/bitx"),
        )
        .unwrap();
        let p = locate_from(&exe, Some(Path::new("bitx")), &[], &d).unwrap();
        assert_eq!(p.dir, d.join("bin"));
        assert_eq!(p.target, Target::Sibling("bitx".into()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_local_npm_install_needs_a_dir() {
        let d = tmp("local");
        let exe = d.join("proj/node_modules/@cocycles/bitx-linux-x64/bin/bitx");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        let e = locate_from(&exe, Some(Path::new("bitx")), &[], &d).unwrap_err();
        assert!(e.to_string().contains("--dir"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_plain_binary_links_where_the_path_entry_is_not_where_it_points() {
        let d = tmp("plain");
        let exe = d.join("build/release/bit");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        std::fs::create_dir_all(d.join("bin")).unwrap();
        std::os::unix::fs::symlink(&exe, d.join("bin/bitx")).unwrap();
        // run by name from PATH
        let p = locate_from(
            &exe,
            Some(Path::new("bitx")),
            &[d.join("elsewhere"), d.join("bin")],
            &d,
        )
        .unwrap();
        assert_eq!(
            (p.dir, p.target),
            (d.join("bin"), Target::Sibling("bitx".into()))
        );
        // run by path
        let p = locate_from(&exe, Some(Path::new("bin/bitx")), &[], &d).unwrap();
        assert_eq!(
            (p.dir, p.target),
            (d.join("bin"), Target::Sibling("bitx".into()))
        );
        // not on PATH under its name: the executable's own directory
        let p = locate_from(&exe, Some(Path::new("other")), &[], &d).unwrap();
        assert_eq!(
            (p.dir, p.target),
            (d.join("build/release"), Target::Sibling("bit".into()))
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_windows_shim_names_itself_and_runs_the_sibling() {
        let s = shim("bit", &Target::Sibling("bitx.cmd".into()));
        assert!(
            s.contains(SHIM_MARK)
                && s.contains(
                    "\r\nSETLOCAL\r\nSET \"BITX_INVOKED_AS=bit\"\r\n\"%~dp0bitx.cmd\" %*"
                ),
            "{s}"
        );
        assert_eq!(
            legacy_path(Path::new("/b/bit.cmd"), "bit"),
            Path::new("/b/bit-legacy.cmd")
        );
        assert_eq!(
            legacy_path(Path::new("/b/bit"), "bit"),
            Path::new("/b/bit-legacy")
        );
    }
}
