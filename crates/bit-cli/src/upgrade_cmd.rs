//! `bitx upgrade`: upgrades this bitx the way it was installed (install_method's detection), by that method's own
//! command - npm (or pnpm, Yarn, Bun) for a global npm install, Homebrew for a brew one, the installer again (same
//! directory, same mirror) for an installer one, cargo for a cargo one. Never another method over it, never sudo:
//! a directory this user can't write is reported with the command to run. It prints the command it runs, exactly.
//! `--check` only compares with the latest release; `--dry-run` prints the command and runs nothing.
//!
//! It upgrades bitx only: every command names @cocycles/bitx, the bitx formula, bitx's installer or bitx's crate
//! (bit-cli), never a classic `bit`. bvm (which links bitx as `bit`) and a project's dependency are upgraded where
//! they're managed, so for those it says what to run.

use anyhow::{bail, Context, Result};
use bit_core::program::BIT;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use crate::install_method::{self, Method};
use crate::pretty::Style;

const REPO: &str = "https://github.com/Cocycles/bitx";
const RELEASES: &str = "https://github.com/Cocycles/bitx/releases";
const NPM_LATEST: &str = "https://registry.npmjs.org/@cocycles/bitx/latest";
/// a URL answering the latest version as JSON (`{"version": "…"}` or GitHub's `{"tag_name": "v…"}`), in place of
/// npm's registry and GitHub (tests, mirrors)
pub const LATEST_URL_ENV: &str = "BITX_UPGRADE_LATEST_URL";

pub struct Opts {
    pub check: bool,
    pub version: Option<String>,
    pub dry_run: bool,
}

/// A command to run: the program, its arguments, and the line printed for it.
#[derive(Debug, PartialEq, Eq)]
struct Step {
    program: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    /// printed before it runs (and alone under --dry-run): what a user would type
    line: String,
    /// the directory the command writes to: when this user can't write it, nothing runs
    writes: Option<PathBuf>,
}

/// What upgrading this copy takes.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    Run(Step),
    /// bitx doesn't upgrade it itself: what to do instead
    Manual(String),
}

pub fn run(opts: Opts) -> Result<()> {
    let st = Style::detect();
    let current = env!("CARGO_PKG_VERSION");
    let (exe, method) = install_method::current();
    let pinned = opts
        .version
        .as_deref()
        .map(|v| v.trim().trim_start_matches('v').to_string())
        .filter(|v| !v.is_empty());
    if let Some(v) = &pinned {
        if !v
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        {
            bail!("not a version: {v}");
        }
    }
    println!(
        " {} bitx {current} · installed by {}",
        st.dim("·"),
        method.describe()
    );

    if opts.check {
        let latest = latest_version(&method).context("couldn't find the latest bitx release")?;
        match compare(&latest, current) {
            Ordering::Greater => println!(
                " {} bitx {} is available: {}",
                st.yellow("↑"),
                st.bold(&latest),
                st.bold(&format!("{BIT} upgrade"))
            ),
            _ => println!(" {} bitx {current} is the latest", st.green("✓")),
        }
        return Ok(());
    }

    // the version to install: --version, else the latest (looked up for what needs it: cargo's tag, and skipping an
    // upgrade that has nothing to do; a dry run looks up only what the command itself needs)
    let needs_version = matches!(method, Method::Cargo);
    let target = match &pinned {
        Some(v) => Some(v.clone()),
        None if needs_version || !opts.dry_run => match latest_version(&method) {
            Ok(v) => Some(v),
            Err(e) if needs_version => {
                return Err(e.context("couldn't find the latest bitx release (pass --version)"))
            }
            Err(_) => None,
        },
        None => None,
    };
    if !opts.dry_run {
        if let Some(t) = &target {
            let up_to_date = if pinned.is_some() {
                compare(t, current) == Ordering::Equal
            } else {
                compare(t, current) != Ordering::Greater
            };
            if up_to_date {
                println!(
                    " {} bitx {current} is {}",
                    st.green("✓"),
                    if pinned.is_some() {
                        "already that version"
                    } else {
                        "the latest"
                    }
                );
                return Ok(());
            }
        }
    }

    let step = match plan(&exe, &method, pinned.as_deref(), target.as_deref()) {
        Plan::Run(step) => step,
        Plan::Manual(what) => {
            if opts.dry_run {
                println!(
                    " {} bitx doesn't upgrade this copy itself: {what}",
                    st.dim("·")
                );
                return Ok(());
            }
            bail!("bitx doesn't upgrade this copy itself: {what}");
        }
    };
    if opts.dry_run {
        println!(" {} would run: {}", st.dim("·"), step.line);
        return Ok(());
    }
    if let Some(dir) = &step.writes {
        if !writable(dir) {
            bail!("{} isn't writable by this user, so nothing ran (bitx never uses sudo). Run it yourself, as the user that installed bitx:\n  {}", dir.display(), step.line);
        }
    }
    let program = resolve(&step.program).with_context(|| {
        format!(
            "`{}` isn't on PATH; to upgrade, run:\n  {}",
            step.program, step.line
        )
    })?;
    println!(" {} running: {}", st.dim("·"), step.line);
    let mut cmd = std::process::Command::new(program);
    cmd.args(&step.args);
    if let Some(d) = &step.cwd {
        cmd.current_dir(d);
    }
    let status = cmd
        .status()
        .with_context(|| format!("couldn't run {}", step.program))?;
    if !status.success() {
        bail!(
            "the upgrade failed ({}): {}",
            status
                .code()
                .map(|c| format!("exit code {c}"))
                .unwrap_or_else(|| "killed".into()),
            step.line
        );
    }
    println!(
        " {} upgraded; `{BIT} --version` to see the version",
        st.green("✓")
    );
    Ok(())
}

/// The command that upgrades the binary at `exe`, installed by `method`: to `pinned` (--version), else the latest
/// (`target`, the version found to be latest, when the method needs one named).
fn plan(exe: &Path, method: &Method, pinned: Option<&str>, target: Option<&str>) -> Plan {
    let spec = format!("@cocycles/bitx@{}", pinned.unwrap_or("latest"));
    let bin_dir = exe.parent().map(Path::to_path_buf);
    match method {
        Method::NpmGlobal => {
            let root = install_method::npm_root(exe).unwrap_or_default();
            let prefix = install_method::npm_prefix(&root);
            // --prefix: the global directory this copy is in, whichever node's npm is first on PATH
            let p = prefix.display().to_string();
            Plan::Run(step(
                "npm",
                &["install", "--global", "--prefix", &p, &spec],
                Some(root.join("node_modules")),
            ))
        }
        Method::NpmOther(root) => {
            let writes = Some(root.clone());
            match install_method::global_manager(root) {
                Some("pnpm") => Plan::Run(step("pnpm", &["add", "--global", &spec], writes)),
                Some("bun") => Plan::Run(step("bun", &["add", "--global", &spec], writes)),
                Some("yarn") => Plan::Run(step("yarn", &["global", "add", &spec], writes)),
                _ => Plan::Manual(format!("@cocycles/bitx is in {}; upgrade it with the package manager that installed it there", root.display())),
            }
        }
        Method::NpmProject(root) => {
            let pm = if root.join("pnpm-lock.yaml").is_file() {
                "pnpm add -D"
            } else if root.join("yarn.lock").is_file() {
                "yarn add -D"
            } else if root.join("bun.lock").is_file() || root.join("bun.lockb").is_file() {
                "bun add -d"
            } else {
                "npm i -D"
            };
            Plan::Manual(format!(
                "it's a dependency of {} (its package.json pins it); upgrade it there: {pm} {spec}",
                root.display()
            ))
        }
        Method::Homebrew => {
            if let Some(v) = pinned {
                return Plan::Manual(format!("Homebrew installs the tap's current version only (brew upgrade bitx); {v} comes from the installer or npm instead, after brew uninstall bitx"));
            }
            // the brew of this copy's prefix (a Mac can have two: /opt/homebrew and /usr/local)
            let prefix = install_method::homebrew_prefix(exe);
            let own = prefix
                .as_ref()
                .map(|p| p.join("bin").join("brew"))
                .filter(|b| b.is_file());
            let brew = own
                .map(|b| b.display().to_string())
                .unwrap_or_else(|| "brew".into());
            Plan::Run(step(
                &brew,
                &["upgrade", "bitx"],
                prefix.map(|p| p.join("Cellar")),
            ))
        }
        Method::Installer { dir, source } => {
            Plan::Run(installer_step(dir, source.as_deref(), pinned, target))
        }
        Method::Cargo => {
            let Some(v) = target else {
                return Plan::Manual(format!(
                    "pass --version: cargo installs a release by its tag ({RELEASES})"
                ));
            };
            let tag = format!("v{v}");
            // the root this copy is in (<root>/bin/bit), so it's replaced, not installed again elsewhere
            let root = bin_dir
                .as_ref()
                .and_then(|b| b.parent())
                .map(Path::to_path_buf)
                .unwrap_or_default();
            let r = root.display().to_string();
            // cargo-binstall's record: a prebuilt one stays prebuilt
            let binstalled = std::fs::read_to_string(root.join("binstall").join("crates-v1.json"))
                .is_ok_and(|s| s.contains("\"bit-cli\""));
            if binstalled {
                Plan::Run(step(
                    "cargo",
                    &[
                        "binstall",
                        "--no-confirm",
                        "--git",
                        REPO,
                        "--tag",
                        &tag,
                        "--root",
                        &r,
                        "bit-cli",
                    ],
                    bin_dir,
                ))
            } else {
                Plan::Run(step(
                    "cargo",
                    &[
                        "install", "--locked", "--git", REPO, "--tag", &tag, "--root", &r,
                        "bit-cli",
                    ],
                    bin_dir,
                ))
            }
        }
        Method::Bvm => {
            Plan::Manual("bvm manages it (and links it as `bit`): bvm upgrade --next".into())
        }
        Method::Unknown => {
            let parts: Vec<String> = exe
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect();
            // cargo's target directory (any CARGO_TARGET_DIR: cargo tags it with CACHEDIR.TAG)
            let profile_dir = exe.parent().filter(|d| {
                d.file_name()
                    .is_some_and(|n| n == "release" || n == "debug")
            });
            let in_target = profile_dir.and_then(Path::parent).is_some_and(|t| {
                t.join("CACHEDIR.TAG").is_file() || t.join(".rustc_info.json").is_file()
            });
            if in_target
                || parts
                    .windows(2)
                    .any(|w| w[0] == "target" && (w[1] == "release" || w[1] == "debug"))
            {
                Plan::Manual(format!("{} is a build from source: pull and rebuild it in that clone (git pull && cargo build --release -p bit-cli)", exe.display()))
            } else {
                Plan::Manual(format!(
                    "{} isn't from npm, Homebrew, the installer or cargo; replace it with the latest from {RELEASES}/latest, or install bitx one of those ways (npm i -g @cocycles/bitx · brew install cocycles/tap/bitx · curl -fsSL {RELEASES}/latest/download/install.sh | sh)",
                    exe.display()
                ))
            }
        }
    }
}

fn step(program: &str, args: &[&str], writes: Option<PathBuf>) -> Step {
    let line = std::iter::once(quote(program))
        .chain(args.iter().map(|a| quote(a)))
        .collect::<Vec<_>>()
        .join(" ");
    Step {
        program: program.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        cwd: None,
        line,
        writes,
    }
}

/// An argument as a shell would take it: as is when plain, else in single quotes.
fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_\\".contains(c))
    {
        s.to_string()
    } else if cfg!(windows) {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// The installer again, into the same directory (`--dir`, always: the one this copy is in) and from the same mirror.
/// The installer script: GitHub's from its latest release; a mirror's (get.bit.dev, or any copy of the releases'
/// layout) from the version's own files, `download/v<version>/`, which every mirror has - it has no `latest/download`
/// redirect - else the mirror's root copy (get.bit.dev's `install.sh`) when no version is known (a dry run).
fn installer_step(
    dir: &Path,
    source: Option<&str>,
    pinned: Option<&str>,
    target: Option<&str>,
) -> Step {
    let mirror = source
        .map(|s| s.trim_end_matches('/'))
        .filter(|s| *s != RELEASES);
    let url = match (mirror, pinned.or(target)) {
        (None, _) => format!("{RELEASES}/latest/download"),
        (Some(m), Some(v)) => format!("{m}/download/v{}", v.trim_start_matches('v')),
        (Some(m), None) => m.to_string(),
    };
    if cfg!(windows) {
        let ps = |s: &str| s.replace('\'', "''");
        let mut env = String::new();
        if let Some(m) = mirror {
            env.push_str(&format!("$env:BITX_RELEASES_URL='{}'; ", ps(m)));
        }
        env.push_str(&format!(
            "$env:BITX_INSTALL_DIR='{}'; ",
            ps(&dir.display().to_string())
        ));
        if let Some(v) = pinned {
            env.push_str(&format!("$env:BITX_VERSION='{v}'; "));
        }
        let script = format!("{env}irm {url}/install.ps1 | iex");
        let args = [
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ];
        let line = format!("powershell -NoProfile -ExecutionPolicy Bypass -Command \"{script}\"");
        Step {
            program: "powershell".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd: None,
            line,
            writes: Some(dir.to_path_buf()),
        }
    } else {
        let env = mirror
            .map(|m| format!("BITX_RELEASES_URL={} ", quote(m)))
            .unwrap_or_default();
        let version = pinned
            .map(|v| format!(" --version {v}"))
            .unwrap_or_default();
        let script = format!(
            "curl -fsSL {url}/install.sh | {env}sh -s -- --dir {}{version}",
            quote(&dir.display().to_string())
        );
        Step {
            program: "sh".into(),
            args: vec!["-c".into(), script.clone()],
            cwd: None,
            line: script,
            writes: Some(dir.to_path_buf()),
        }
    }
}

/// The program to run: a path as is, else found on PATH (`npm.cmd` on Windows).
fn resolve(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    bit_core::platform::which(program)
}

/// Whether this user can create a file in `dir` (it's how the upgrade replaces the binary).
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".bitx-upgrade-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        // a directory that isn't there yet: the parent decides
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => dir.parent().is_some_and(writable),
        Err(_) => false,
    }
}

/// The latest version for this install method: npm's `latest` tag for an npm install, else the GitHub release
/// marked latest (from the installer's mirror, for an installer copy that came from one).
fn latest_version(method: &Method) -> Result<String> {
    let agent: bit_core::platform::HttpAgent = bit_core::platform::http_agent("upgrade", |c| {
        c.timeout_global(Some(std::time::Duration::from_secs(15)))
            .http_status_as_error(false)
            .max_redirects(0)
    });
    if let Some(url) = std::env::var(LATEST_URL_ENV).ok().filter(|u| !u.is_empty()) {
        return latest_from_json(&agent, &url);
    }
    match method {
        Method::NpmGlobal | Method::NpmOther(_) | Method::NpmProject(_) => {
            latest_from_json(&agent, NPM_LATEST).or_else(|_| latest_release(&agent, RELEASES))
        }
        Method::Installer {
            source: Some(s), ..
        } => latest_release(&agent, s.trim_end_matches('/')),
        _ => latest_release(&agent, RELEASES),
    }
}

fn latest_from_json(agent: &bit_core::platform::HttpAgent, url: &str) -> Result<String> {
    let mut res = agent
        .get(url)
        .header("Accept", "application/json")
        .call()
        .with_context(|| format!("couldn't reach {url}"))?;
    if !res.status().is_success() {
        bail!("{url} answered {}", res.status());
    }
    let v: serde_json::Value = res
        .body_mut()
        .read_json()
        .with_context(|| format!("{url} didn't answer JSON"))?;
    let s = v
        .get("version")
        .or_else(|| v.get("tag_name"))
        .and_then(|v| v.as_str())
        .with_context(|| format!("{url} answered no version"))?;
    Ok(s.trim_start_matches('v').to_string())
}

/// `<releases>/latest` redirects to `<releases>/tag/v<version>` (GitHub's, and a mirror of its layout): the version,
/// from the redirect (no API call, so no rate limit).
fn latest_release(agent: &bit_core::platform::HttpAgent, releases: &str) -> Result<String> {
    let url = format!("{releases}/latest");
    let res = agent
        .head(&url)
        .call()
        .with_context(|| format!("couldn't reach {url}"))?;
    let location = res
        .headers()
        .get("location")
        .and_then(|l| l.to_str().ok())
        .unwrap_or_default();
    if let Some((_, tag)) = location.rsplit_once("/tag/").filter(|(_, t)| !t.is_empty()) {
        return Ok(tag.trim_start_matches('v').to_string());
    }
    // a mirror without the redirect (get.bit.dev): `latest` is a file holding the version, as the installers read it
    if res.status().is_success() {
        let mut res = agent
            .get(&url)
            .call()
            .with_context(|| format!("couldn't reach {url}"))?;
        if res.status().is_success() {
            let body = res.body_mut().read_to_string().unwrap_or_default();
            let v = body
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .trim_start_matches('v')
                .to_string();
            let mut parts = v.splitn(3, '.');
            let numeric = |p: Option<&str>| {
                p.is_some_and(|p| {
                    !p.is_empty() && p.chars().take_while(|c| c.is_ascii_digit()).count() > 0
                })
            };
            if numeric(parts.next()) && numeric(parts.next()) {
                return Ok(v);
            }
        }
    }
    bail!("{url} names no release (answered {})", res.status())
}

/// Semver's order: numbers numerically, a pre-release before its release, pre-release identifiers numerically when
/// numeric (alpha.9 < alpha.10); build metadata ignored.
fn compare(a: &str, b: &str) -> Ordering {
    fn split(v: &str) -> (Vec<u64>, Option<&str>) {
        let v = v.trim().trim_start_matches('v');
        let v = v.split('+').next().unwrap_or(v);
        let (core, pre) = match v.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (v, None),
        };
        (
            core.split('.').map(|n| n.parse().unwrap_or(0)).collect(),
            pre,
        )
    }
    let (ca, pa) = split(a);
    let (cb, pb) = split(b);
    let len = ca.len().max(cb.len());
    for i in 0..len {
        match ca.get(i).unwrap_or(&0).cmp(cb.get(i).unwrap_or(&0)) {
            Ordering::Equal => {}
            o => return o,
        }
    }
    match (pa, pb) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            let (xs, ys): (Vec<&str>, Vec<&str>) = (x.split('.').collect(), y.split('.').collect());
            for (p, q) in xs.iter().zip(ys.iter()) {
                let o = match (p.parse::<u64>(), q.parse::<u64>()) {
                    (Ok(m), Ok(n)) => m.cmp(&n),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    _ => p.cmp(q),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
            xs.len().cmp(&ys.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }
    fn line(exe: &str, m: &Method, pinned: Option<&str>, target: Option<&str>) -> String {
        match plan(&p(exe), m, pinned, target) {
            Plan::Run(s) => s.line,
            Plan::Manual(m) => format!("manual: {m}"),
        }
    }

    #[test]
    fn versions_in_semver_order() {
        assert_eq!(
            compare("0.1.0-alpha.10", "0.1.0-alpha.9"),
            Ordering::Greater
        );
        assert_eq!(compare("0.1.0", "0.1.0-alpha.15"), Ordering::Greater);
        assert_eq!(
            compare("v0.1.0-alpha.15", "0.1.0-alpha.15"),
            Ordering::Equal
        );
        assert_eq!(compare("0.1.0-alpha.15", "0.1.0-beta.1"), Ordering::Less);
        assert_eq!(compare("0.2.0", "0.10.0"), Ordering::Less);
        assert_eq!(compare("1.0.0+build.5", "1.0.0"), Ordering::Equal);
    }

    #[test]
    #[cfg(unix)]
    fn each_method_its_own_command() {
        let npm = "/usr/local/lib/node_modules/@cocycles/bitx-linux-x64/bin/bitx";
        assert_eq!(
            line(npm, &Method::NpmGlobal, None, None),
            "npm install --global --prefix /usr/local @cocycles/bitx@latest"
        );
        assert_eq!(
            line(npm, &Method::NpmGlobal, Some("0.1.0"), None),
            "npm install --global --prefix /usr/local @cocycles/bitx@0.1.0"
        );
        let pnpm = Method::NpmOther(p("/home/u/.local/share/pnpm/global/5"));
        assert_eq!(
            line("/x", &pnpm, None, None),
            "pnpm add --global @cocycles/bitx@latest"
        );
        assert_eq!(
            line(
                "/x",
                &Method::NpmOther(p("/home/u/.bun/install/global")),
                None,
                None
            ),
            "bun add --global @cocycles/bitx@latest"
        );
        assert_eq!(
            line(
                "/x",
                &Method::NpmOther(p("/home/u/.config/yarn/global")),
                None,
                None
            ),
            "yarn global add @cocycles/bitx@latest"
        );
        assert!(line("/x", &Method::NpmOther(p("/opt/global")), None, None).starts_with("manual: "));
        assert!(
            line("/x", &Method::NpmProject(p("/nonexistent/app")), None, None)
                .contains("npm i -D @cocycles/bitx@latest")
        );
        // brew: no --version; its own prefix's brew when there is one
        assert_eq!(
            line(
                "/nonexistent/Cellar/bitx/0.1.0/bin/bitx",
                &Method::Homebrew,
                None,
                None
            ),
            "brew upgrade bitx"
        );
        assert!(line(
            "/nonexistent/Cellar/bitx/0.1.0/bin/bitx",
            &Method::Homebrew,
            Some("0.1.0"),
            None
        )
        .starts_with("manual: Homebrew installs"));
        // the installer: the same directory, always passed; the mirror kept
        let i = Method::Installer {
            dir: p("/home/u/.bitx/bin"),
            source: None,
        };
        assert_eq!(line("/home/u/.bitx/bin/bitx", &i, None, None), format!("curl -fsSL {RELEASES}/latest/download/install.sh | sh -s -- --dir /home/u/.bitx/bin"));
        let i = Method::Installer {
            dir: p("/opt/my tools"),
            source: Some("https://mirror.example/r/".into()),
        };
        assert_eq!(
            line("/opt/my tools/bitx", &i, Some("0.1.0"), None),
            "curl -fsSL https://mirror.example/r/download/v0.1.0/install.sh | BITX_RELEASES_URL=https://mirror.example/r sh -s -- --dir '/opt/my tools' --version 0.1.0"
        );
        // a mirror (get.bit.dev): the latest version's own installer, or the mirror's root one when none is known
        let i = Method::Installer {
            dir: p("/home/u/.bitx/bin"),
            source: Some("https://get.bit.dev".into()),
        };
        assert_eq!(
            line("/home/u/.bitx/bin/bitx", &i, None, Some("0.1.0-alpha.17")),
            "curl -fsSL https://get.bit.dev/download/v0.1.0-alpha.17/install.sh | BITX_RELEASES_URL=https://get.bit.dev sh -s -- --dir /home/u/.bitx/bin"
        );
        assert_eq!(line("/home/u/.bitx/bin/bitx", &i, None, None), "curl -fsSL https://get.bit.dev/install.sh | BITX_RELEASES_URL=https://get.bit.dev sh -s -- --dir /home/u/.bitx/bin");
        // cargo: the release's tag, into the same root
        assert_eq!(
            line(
                "/home/u/.cargo/bin/bit",
                &Method::Cargo,
                None,
                Some("0.1.0")
            ),
            format!(
                "cargo install --locked --git {REPO} --tag v0.1.0 --root /home/u/.cargo bit-cli"
            )
        );
        assert!(line("/home/u/.cargo/bin/bit", &Method::Cargo, None, None).starts_with("manual: "));
        assert!(
            line("/home/u/.bvm/versions/1/bit", &Method::Bvm, None, None)
                .contains("bvm upgrade --next")
        );
        assert!(
            line("/src/bitx/target/release/bit", &Method::Unknown, None, None)
                .contains("build from source")
        );
    }

    #[test]
    fn writable_dirs() {
        let d = std::env::temp_dir().join(format!("bitx-upgrade-w-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(writable(&d));
        assert!(writable(&d.join("not-yet")));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
