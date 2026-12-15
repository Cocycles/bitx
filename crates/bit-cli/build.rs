//! The main thread's stack on Windows: 8 MB, as on Linux and macOS. Windows gives an executable's main thread 1 MB
//! by default, and bitx's recursive walks (a large workspace's install, of 300+ components) overflow it there:
//! "thread 'main' has overflowed its stack".
//!
//! And the build's id (`BITX_BUILD_ID`): `BITX_BUILD_ID` from the environment when set, else the git commit the
//! sources are at (a release's tag, `cargo install --git --rev`'s checkout, a developer's tree), else empty. Two
//! builds with one version string (a build from main before the release bumps Cargo.toml, and the release) differ by
//! it: `bitx version --build` prints `<version>+<id>`, what CI keys the cache of Bit's runtime on.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows-msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    } else if target.contains("windows-gnu") {
        println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=BITX_BUILD_ID");
    let id = match std::env::var("BITX_BUILD_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(id) => id,
        None => git_commit().unwrap_or_default(),
    };
    // (semver build metadata: ASCII alphanumerics and hyphens only)
    let id: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    println!("cargo:rustc-env=BITX_BUILD_ID={id}");
}

/// The short commit the sources are at, and the files whose change moves it (rebuilding this script then).
fn git_commit() -> Option<String> {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR")?);
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    // (only the repository these sources are tracked in: crate sources unpacked inside another repository - a vendored
    // copy, a dotfiles repository at ~ - would take that repository's commit)
    git(&["ls-files", "--error-unmatch", "build.rs"])?;
    let commit = git(&["rev-parse", "--short=12", "HEAD"])?;
    // HEAD, the branch it names and packed-refs (a worktree's HEAD is in its own git dir, the refs in the common one)
    let abs = |p: String| -> PathBuf {
        let p = PathBuf::from(p);
        if p.is_absolute() {
            p
        } else {
            dir.join(p)
        }
    };
    if let Some(git_dir) = git(&["rev-parse", "--git-dir"]).map(abs) {
        watch(&git_dir.join("HEAD"));
        let common = git(&["rev-parse", "--git-common-dir"])
            .map(abs)
            .unwrap_or_else(|| git_dir.clone());
        watch(&common.join("packed-refs"));
        // the branch's loose ref, and the directory it's written in even when the ref is only in packed-refs now: a new
        // commit writes it there (a path that doesn't exist would rerun this script on every build)
        if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
            let loose = common.join(&branch);
            watch(&loose);
            if let Some(dir) = loose
                .ancestors()
                .skip(1)
                .take_while(|d| d.starts_with(&common))
                .find(|d| d.is_dir())
            {
                watch(dir);
            }
        }
    }
    Some(commit)
}

fn watch(p: &Path) {
    if p.exists() {
        println!("cargo:rerun-if-changed={}", p.display());
    }
}
