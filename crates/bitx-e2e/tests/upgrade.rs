//! `bitx upgrade`: each install method's own command (bitx copied into the layout npm, pnpm, Homebrew, the installer
//! and cargo leave, so `version --verbose`'s detection sees that method), printed by `--dry-run` and never run;
//! `--check` against a loopback stand-in for the latest-version endpoint (BITX_UPGRADE_LATEST_URL).

use crate::common;

use common::{bin, strip_ansi};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A case's directory (canonical, as bitx sees its own path), with a HOME in it. On Windows without the verbatim
/// `\\?\` prefix `fs::canonicalize` adds: bitx drops it from its own path (and so from the commands it prints), and a
/// LOCALAPPDATA with it would be another spelling of the same directory.
fn case_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "bitx-e2e-upgrade-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("home")).unwrap();
    let c = std::fs::canonicalize(&d).unwrap();
    match c.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(plain) if !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => c,
    }
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "bitx.exe"
    } else {
        "bitx"
    }
}

/// bitx copied to `rel` under `root` (a copy, not a link: bitx reads its own canonical path).
fn place(root: &Path, rel: &str) -> PathBuf {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::copy(bin(), &p).unwrap();
    common::make_executable(&p);
    p
}

/// `<exe> <args>` with the case's HOME (and %LOCALAPPDATA%): its success and output.
fn run(root: &Path, exe: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let home = root.join("home");
    let mut c = Command::new(exe);
    c.args(args)
        .current_dir(root)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("LOCALAPPDATA", home.join("AppData/Local"))
        .env("NO_COLOR", "1")
        .env("BITX_BIT_CLOUD", "off");
    // never the network: a case without its own stand-in points at a closed port
    c.env("BITX_UPGRADE_LATEST_URL", "http://127.0.0.1:9/latest");
    for (k, v) in env {
        c.env(k, v);
    }
    // a binary copied a moment ago can't always be started yet on Linux: another test's fork may still hold the
    // copy's write handle ("Text file busy") - retried briefly
    let mut tries = 0;
    let out = loop {
        match c.output() {
            Err(e) if e.raw_os_error() == Some(26) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r => break r.unwrap(),
        }
    };
    (
        out.status.success(),
        strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )),
    )
}

fn ok(root: &Path, exe: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let (success, out) = run(root, exe, args, env);
    assert!(success, "bitx {} failed:\n{out}", args.join(" "));
    out
}

/// `version --verbose --json`'s installedBy: the detection `upgrade` acts on.
fn installed_by(root: &Path, exe: &Path) -> String {
    let out = ok(root, exe, &["version", "--verbose", "--json"], &[]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    v["installedBy"].as_str().unwrap().to_string()
}

fn current_version() -> String {
    let out = Command::new(bin()).arg("--version").output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .last()
        .unwrap()
        .to_string()
}

/// A loopback HTTP server answering every request with `body` (JSON); its URL.
fn serve_json(body: String) -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    format!("http://127.0.0.1:{port}/latest")
}

/// The line `--dry-run` says it would run.
fn would_run(out: &str) -> String {
    out.lines()
        .find_map(|l| l.trim().strip_prefix("· would run: "))
        .unwrap_or_else(|| panic!("no command:\n{out}"))
        .to_string()
}

#[test]
fn npm_global_upgrades_with_npm_into_the_same_prefix() {
    let root = case_dir();
    let (rel, prefix) = if cfg!(windows) {
        (
            "npm/node_modules/@cocycles/bitx-win32-x64/bin/bitx.exe",
            root.join("npm"),
        )
    } else {
        (
            "prefix/lib/node_modules/@cocycles/bitx-linux-x64/bin/bitx",
            root.join("prefix"),
        )
    };
    let exe = place(&root, rel);
    assert_eq!(installed_by(&root, &exe), "npm");
    let out = ok(&root, &exe, &["upgrade", "--dry-run"], &[]);
    let p = prefix.display().to_string();
    let quoted = if p.contains(' ') { format!("'{p}'") } else { p };
    assert_eq!(
        would_run(&out),
        format!("npm install --global --prefix {quoted} @cocycles/bitx@latest"),
        "{out}"
    );
    assert!(out.contains("installed by npm, globally"), "{out}");
    let out = ok(
        &root,
        &exe,
        &["upgrade", "--dry-run", "--version", "v0.1.0-alpha.15"],
        &[],
    );
    assert!(
        would_run(&out).ends_with(" @cocycles/bitx@0.1.0-alpha.15"),
        "a pinned version, without its v:\n{out}"
    );
}

#[test]
fn pnpm_global_upgrades_with_pnpm() {
    let root = case_dir();
    let exe = place(&root, &format!("pnpm/global/5/node_modules/.pnpm/@cocycles+bitx-x@1/node_modules/@cocycles/bitx-x/bin/{}", exe_name()));
    assert_eq!(installed_by(&root, &exe), "npm");
    assert_eq!(
        would_run(&ok(&root, &exe, &["upgrade", "--dry-run"], &[])),
        "pnpm add --global @cocycles/bitx@latest"
    );
}

#[test]
fn a_project_dependency_is_upgraded_in_the_project() {
    let root = case_dir();
    std::fs::write(root.join("package.json"), "{}").unwrap();
    std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
    let exe = place(
        &root,
        &format!("node_modules/@cocycles/bitx-x/bin/{}", exe_name()),
    );
    let out = ok(&root, &exe, &["upgrade", "--dry-run"], &[]);
    assert!(
        out.contains("doesn't upgrade this copy itself")
            && out.contains("pnpm add -D @cocycles/bitx@latest"),
        "{out}"
    );
    assert!(!out.contains("would run"), "{out}");
    // without --dry-run: it says so and fails, having run nothing
    let (success, out) = run(&root, &exe, &["upgrade"], &[]);
    assert!(
        !success && out.contains("pnpm add -D @cocycles/bitx@latest"),
        "{out}"
    );
}

#[test]
fn homebrew_upgrades_with_its_own_brew() {
    let root = case_dir();
    let exe = place(&root, &format!("Cellar/bitx/0.1.0/bin/{}", exe_name()));
    assert_eq!(installed_by(&root, &exe), "homebrew");
    assert_eq!(
        would_run(&ok(&root, &exe, &["upgrade", "--dry-run"], &[])),
        "brew upgrade bitx"
    );
    // the prefix's own brew, when it's there (two Homebrews never mix)
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::write(root.join("bin/brew"), "").unwrap();
    let brew = root.join("bin").join("brew").display().to_string();
    let line = would_run(&ok(&root, &exe, &["upgrade", "--dry-run"], &[]));
    assert!(
        line == format!("{brew} upgrade bitx") || line == format!("'{brew}' upgrade bitx"),
        "{line}"
    );
    // the tap has one version: --version is refused, nothing else offered to run over it
    let out = ok(
        &root,
        &exe,
        &["upgrade", "--dry-run", "--version", "0.1.0"],
        &[],
    );
    assert!(
        out.contains("Homebrew installs the tap's current version only")
            && !out.contains("would run"),
        "{out}"
    );
}

#[test]
fn the_installer_reruns_into_the_same_directory() {
    let root = case_dir();
    // its default directory
    // (joined per component: on Windows bitx prints it with `\` throughout)
    let default_dir = if cfg!(windows) {
        root.join("home")
            .join("AppData")
            .join("Local")
            .join("bitx")
            .join("bin")
    } else {
        root.join("home/.bitx/bin")
    };
    let exe = place(&default_dir, exe_name());
    assert_eq!(installed_by(&root, &exe), "installer");
    let line = would_run(&ok(&root, &exe, &["upgrade", "--dry-run"], &[]));
    if cfg!(windows) {
        assert!(
            line.starts_with("powershell -NoProfile -ExecutionPolicy Bypass -Command \"")
                && line.contains(&format!(
                    "$env:BITX_INSTALL_DIR='{}'",
                    default_dir.display()
                )),
            "{line}"
        );
        assert!(
            line.contains(
                "irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 | iex"
            ),
            "{line}"
        );
    } else {
        assert_eq!(line, format!("curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh -s -- --dir {}", default_dir.display()));
    }
    // any directory, by the installer's marker, and the mirror it came from
    let tools = root.join("tools");
    let exe = place(&tools, exe_name());
    std::fs::write(
        tools.join(".bitx-install"),
        "method=installer\nversion=0.1.0\ntarget=x\nsource=https://mirror.example/bitx/releases\n",
    )
    .unwrap();
    assert_eq!(installed_by(&root, &exe), "installer");
    let line = would_run(&ok(
        &root,
        &exe,
        &["upgrade", "--dry-run", "--version", "0.1.0"],
        &[],
    ));
    if cfg!(windows) {
        assert!(
            line.contains("$env:BITX_RELEASES_URL='https://mirror.example/bitx/releases'")
                && line.contains("$env:BITX_VERSION='0.1.0'"),
            "{line}"
        );
    } else {
        assert_eq!(
            line,
            format!("curl -fsSL https://mirror.example/bitx/releases/download/v0.1.0/install.sh | BITX_RELEASES_URL=https://mirror.example/bitx/releases sh -s -- --dir {} --version 0.1.0", tools.display())
        );
    }
}

#[test]
fn cargo_installs_the_latest_release_tag_into_the_same_root() {
    let root = case_dir();
    let exe = place(
        &root,
        &format!(
            ".cargo/bin/{}",
            if cfg!(windows) { "bit.exe" } else { "bit" }
        ),
    );
    assert_eq!(installed_by(&root, &exe), "cargo");
    let cargo_root = root.join(".cargo").display().to_string();
    let latest = serve_json(r#"{"tag_name":"v0.1.0-alpha.99"}"#.into());
    let env = [("BITX_UPGRADE_LATEST_URL", latest.as_str())];
    assert_eq!(
        would_run(&ok(&root, &exe, &["upgrade", "--dry-run"], &env)),
        format!("cargo install --locked --git https://github.com/Cocycles/bitx --tag v0.1.0-alpha.99 --root {cargo_root} bit-cli")
    );
    // the latest unknown (the stand-in's port closed): --version names it
    let (success, out) = run(&root, &exe, &["upgrade", "--dry-run"], &[]);
    assert!(!success && out.contains("pass --version"), "{out}");
    // installed by cargo-binstall: binstall again
    std::fs::create_dir_all(root.join(".cargo/binstall")).unwrap();
    std::fs::write(
        root.join(".cargo/binstall/crates-v1.json"),
        r#"{"name":"bit-cli","version":"0.1.0-alpha.15"}"#,
    )
    .unwrap();
    assert_eq!(
        would_run(&ok(&root, &exe, &["upgrade", "--dry-run", "--version", "0.1.0-alpha.15"], &[])),
        format!("cargo binstall --no-confirm --git https://github.com/Cocycles/bitx --tag v0.1.0-alpha.15 --root {cargo_root} bit-cli")
    );
}

#[test]
fn an_unknown_copy_says_what_to_do() {
    let root = case_dir();
    let exe = place(&root, &format!("somewhere/{}", exe_name()));
    assert_eq!(installed_by(&root, &exe), "unknown");
    let out = ok(&root, &exe, &["upgrade", "--dry-run"], &[]);
    assert!(
        out.contains("doesn't upgrade this copy itself")
            && out.contains("releases/latest")
            && !out.contains("would run"),
        "{out}"
    );
    let (success, _) = run(&root, &exe, &["upgrade"], &[]);
    assert!(!success, "an upgrade it can't do fails");
}

#[test]
fn check_compares_with_the_latest() {
    let root = case_dir();
    let exe = place(
        &root,
        &format!(
            "prefix/lib/node_modules/@cocycles/bitx-x/bin/{}",
            exe_name()
        ),
    );
    let current = current_version();
    let newer = serve_json(r#"{"version":"99.0.0"}"#.into());
    let out = ok(
        &root,
        &exe,
        &["upgrade", "--check"],
        &[("BITX_UPGRADE_LATEST_URL", &newer)],
    );
    assert!(
        out.contains("bitx 99.0.0 is available: bitx upgrade"),
        "{out}"
    );
    let same = serve_json(format!(r#"{{"version":"{current}"}}"#));
    let out = ok(
        &root,
        &exe,
        &["upgrade", "--check"],
        &[("BITX_UPGRADE_LATEST_URL", &same)],
    );
    assert!(
        out.contains(&format!("bitx {current} is the latest")),
        "{out}"
    );
    // an upgrade with nothing newer runs nothing
    let out = ok(
        &root,
        &exe,
        &["upgrade"],
        &[("BITX_UPGRADE_LATEST_URL", &same)],
    );
    assert!(
        out.contains("is the latest") && !out.contains("running:"),
        "{out}"
    );
    // the endpoint unreachable: --check fails, saying so
    let (success, out) = run(&root, &exe, &["upgrade", "--check"], &[]);
    assert!(
        !success && out.contains("couldn't find the latest bitx release"),
        "{out}"
    );
}

/// An installer copy from a mirror without GitHub's releases/latest redirect (get.bit.dev): `latest` is a file
/// holding the version. `--check` reads it from there, and the upgrade runs the mirror's own installer.
#[test]
fn an_installer_copy_from_a_mirror_reads_its_latest_file() {
    let root = case_dir();
    let tools = root.join("tools");
    let exe = place(&tools, exe_name());
    let mirror = serve_text("99.0.0\n".into());
    std::fs::write(
        tools.join(".bitx-install"),
        format!("method=installer\nversion=0.1.0\ntarget=x\nsource={mirror}\n"),
    )
    .unwrap();
    assert_eq!(installed_by(&root, &exe), "installer");
    // (no latest-version stand-in: the mirror's own latest is what's read)
    let out = ok(
        &root,
        &exe,
        &["upgrade", "--check"],
        &[("BITX_UPGRADE_LATEST_URL", "")],
    );
    assert!(out.contains("bitx 99.0.0 is available"), "{out}");
    if !cfg!(windows) {
        // a dry run knows no version: the mirror's root installer; a pinned one: that version's own
        let line = would_run(&ok(
            &root,
            &exe,
            &["upgrade", "--dry-run"],
            &[("BITX_UPGRADE_LATEST_URL", "")],
        ));
        assert_eq!(
            line,
            format!(
                "curl -fsSL {mirror}/install.sh | BITX_RELEASES_URL={mirror} sh -s -- --dir {}",
                tools.display()
            )
        );
        let line = would_run(&ok(
            &root,
            &exe,
            &["upgrade", "--dry-run", "--version", "99.0.0"],
            &[],
        ));
        assert!(
            line.starts_with(&format!(
                "curl -fsSL {mirror}/download/v99.0.0/install.sh | "
            )),
            "{line}"
        );
    }
}

/// A loopback HTTP server answering every request (HEAD or GET, no redirect) with `body` as text; its base URL.
fn serve_text(body: String) -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let head = buf[..n].starts_with(b"HEAD");
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), if head { "" } else { &body });
        }
    });
    format!("http://127.0.0.1:{port}")
}

/// A directory this user can't write: nothing runs, no sudo, the command printed for the user.
#[test]
#[cfg(unix)]
fn an_unwritable_install_is_left_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let root = case_dir();
    let tools = root.join("tools");
    let exe = place(&tools, "bitx");
    std::fs::write(tools.join(".bitx-install"), "method=installer\n").unwrap();
    std::fs::set_permissions(&tools, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(tools.join("probe"), "").is_ok() {
        return; // (root writes anywhere)
    }
    let newer = serve_json(r#"{"version":"99.0.0"}"#.into());
    let (success, out) = run(
        &root,
        &exe,
        &["upgrade"],
        &[("BITX_UPGRADE_LATEST_URL", &newer)],
    );
    std::fs::set_permissions(&tools, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        !success
            && out.contains("isn't writable by this user")
            && out.contains("never uses sudo")
            && out.contains("install.sh | sh -s -- --dir"),
        "{out}"
    );
    assert!(!out.contains("running:"), "{out}");
}

#[test]
fn upgrade_is_in_the_help() {
    let root = case_dir();
    let out = ok(&root, &bin(), &["help", "--all"], &[]);
    assert!(out.contains("\n  upgrade "), "{out}");
    let out = ok(&root, &bin(), &["upgrade", "--help"], &[]);
    assert!(
        out.contains("--check") && out.contains("--version <VERSION>") && out.contains("--dry-run"),
        "{out}"
    );
}
