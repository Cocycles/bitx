//! How this bitx was installed, read from where its binary is, and how to upgrade that copy (`bitx version
//! --verbose`): npm's platform package, Homebrew's Cellar, the installer's directory (install.sh / install.ps1 leave
//! a `.bitx-install` marker next to the binary), bvm, or cargo. Paths only: nothing is run or downloaded.

use std::path::{Path, PathBuf};

const RELEASES: &str = "https://github.com/Cocycles/bitx/releases";
/// the installer writes this next to the binary (`method=installer`, `version=`, `target=`, `source=`)
pub const MARKER: &str = ".bitx-install";

#[derive(Debug, PartialEq, Eq)]
pub enum Method {
    /// npm's global install (`<prefix>/lib/node_modules`, or `%APPDATA%\npm\node_modules`)
    NpmGlobal,
    /// a project's dependency: the directory holding its node_modules
    NpmProject(PathBuf),
    /// installed from npm by another package manager (pnpm, Yarn, Bun global dirs): its node_modules' parent
    NpmOther(PathBuf),
    Homebrew,
    /// install.sh / install.ps1: the directory, and the mirror it came from when it isn't GitHub
    Installer {
        dir: PathBuf,
        source: Option<String>,
    },
    Bvm,
    Cargo,
    Unknown,
}

impl Method {
    pub fn name(&self) -> &'static str {
        match self {
            Method::NpmGlobal | Method::NpmProject(_) | Method::NpmOther(_) => "npm",
            Method::Homebrew => "homebrew",
            Method::Installer { .. } => "installer",
            Method::Bvm => "bvm",
            Method::Cargo => "cargo",
            Method::Unknown => "unknown",
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Method::NpmGlobal => "npm, globally (@cocycles/bitx)".into(),
            Method::NpmProject(root) => format!("npm, as a dependency of {}", root.display()),
            Method::NpmOther(root) => format!(
                "a package manager, from npm (@cocycles/bitx in {})",
                root.display()
            ),
            Method::Homebrew => "Homebrew (cocycles/tap/bitx)".into(),
            Method::Installer { dir, .. } => format!("the installer, into {}", dir.display()),
            Method::Bvm => "bvm".into(),
            Method::Cargo => "cargo (a build from source)".into(),
            Method::Unknown => {
                "a release archive or a build (not npm, Homebrew or the installer)".into()
            }
        }
    }

    /// the command that upgrades this copy (for `Unknown`, where to get a new one)
    pub fn upgrade(&self, default_installer_dir: &Path) -> String {
        match self {
            Method::NpmGlobal => "npm i -g @cocycles/bitx@latest".into(),
            Method::NpmProject(root) => format!("npm i -D @cocycles/bitx@latest (in {})", root.display()),
            Method::NpmOther(root) => match global_manager(root) {
                Some("pnpm") => "pnpm add -g @cocycles/bitx@latest".into(),
                Some("bun") => "bun add -g @cocycles/bitx@latest".into(),
                Some("yarn") => "yarn global add @cocycles/bitx@latest".into(),
                _ => "upgrade @cocycles/bitx with the package manager that installed it (npm: npm i -g @cocycles/bitx@latest)".into(),
            },
            Method::Homebrew => "brew upgrade bitx".into(),
            Method::Installer { dir, source } => installer_command(dir, source.as_deref(), dir == default_installer_dir),
            Method::Bvm => "bvm upgrade --next".into(),
            Method::Cargo => "bitx upgrade (cargo install --git https://github.com/Cocycles/bitx --tag v<latest> --locked bit-cli)".into(),
            Method::Unknown => format!("download the latest from {RELEASES}/latest, or install it with npm, Homebrew or the installer"),
        }
    }
}

fn installer_command(dir: &Path, source: Option<&str>, default_dir: bool) -> String {
    let mirror = source
        .map(|s| s.trim_end_matches('/'))
        .filter(|s| *s != RELEASES);
    let url = format!("{}/latest/download", mirror.unwrap_or(RELEASES));
    if cfg!(windows) {
        let mut env = String::new();
        if let Some(m) = mirror {
            env.push_str(&format!("$env:BITX_RELEASES_URL='{m}'; "));
        }
        if !default_dir {
            env.push_str(&format!("$env:BITX_INSTALL_DIR='{}'; ", dir.display()));
        }
        format!("{env}irm {url}/install.ps1 | iex")
    } else {
        let env = mirror
            .map(|m| format!("BITX_RELEASES_URL='{m}' "))
            .unwrap_or_default();
        let args = if default_dir {
            String::new()
        } else {
            format!(" -s -- --dir '{}'", dir.display())
        };
        format!("curl -fsSL {url}/install.sh | {env}sh{args}")
    }
}

/// The installer's default directory: `~/.bitx/bin`, `%LOCALAPPDATA%\bitx\bin` on Windows (there canonical when it
/// exists, as the running binary's own path is: a LOCALAPPDATA spelled with a short `RUNNER~1` name or `/`
/// separators is still the same directory).
pub fn default_installer_dir() -> PathBuf {
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let dir = PathBuf::from(local).join("bitx").join("bin");
            return bit_core::platform::canonicalize(&dir).unwrap_or(dir);
        }
    }
    bit_core::platform::bitx_dir().join("bin")
}

/// The running binary's install method.
pub fn current() -> (PathBuf, Method) {
    let exe = std::env::current_exe()
        .ok()
        .map(|p| bit_core::platform::canonicalize(&p).unwrap_or(p))
        .unwrap_or_default();
    let marker = exe
        .parent()
        .and_then(|d| std::fs::read_to_string(d.join(MARKER)).ok());
    let is_project = |root: &Path| root.join("package.json").is_file();
    let m = match detect(
        &exe,
        &default_installer_dir(),
        marker.as_deref(),
        is_project,
    ) {
        // npm's global install under a prefix of its own (`npm config set prefix`, a Node install's directory on
        // Windows: <prefix>\node_modules): npm's shims for bitx sit beside that node_modules
        Method::NpmOther(root)
            if global_manager(&root).is_none() && root.join("bitx.cmd").is_file() =>
        {
            Method::NpmGlobal
        }
        m => m,
    };
    (exe, m)
}

/// For a binary in npm's platform package (`…/node_modules/@cocycles/bitx-<platform>/bin/bitx`), the index of the
/// outermost node_modules among the path's components (pnpm nests the package in node_modules/.pnpm/<pkg>/node_modules).
fn npm_outermost(parts: &[String]) -> Option<usize> {
    let has = |i: usize, s: &str| parts.get(i).is_some_and(|p| p.eq_ignore_ascii_case(s));
    let i = (0..parts.len()).find(|&i| {
        has(i, "node_modules")
            && has(i + 1, "@cocycles")
            && parts.get(i + 2).is_some_and(|p| p.starts_with("bitx-"))
    })?;
    Some((0..i).find(|&j| has(j, "node_modules")).unwrap_or(i))
}

/// The directory holding an npm-installed bitx's outermost node_modules: for npm's global install `<prefix>/lib`
/// (Unix) or `<prefix>` (Windows, `%APPDATA%\npm`); a project; a package manager's global directory.
pub fn npm_root(exe: &Path) -> Option<PathBuf> {
    let parts: Vec<String> = exe
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    npm_outermost(&parts).map(|first| parts[..first].iter().collect())
}

/// npm's global prefix for a global install's node_modules parent: `<prefix>/lib` → `<prefix>` on Unix; on Windows
/// node_modules sits in the prefix itself.
pub fn npm_prefix(root: &Path) -> PathBuf {
    match root.file_name() {
        Some(n) if n.eq_ignore_ascii_case("lib") && !cfg!(windows) => root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.to_path_buf()),
        _ => root.to_path_buf(),
    }
}

/// The package manager whose global directory holds an npm-installed bitx (`Method::NpmOther`): pnpm
/// (`…/pnpm/global/5`), Bun (`~/.bun/install/global`) or Yarn (`~/.config/yarn/global`, `%LOCALAPPDATA%\Yarn\Data\global`).
pub fn global_manager(root: &Path) -> Option<&'static str> {
    let has = |name: &str| {
        root.components()
            .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(name))
    };
    if has("pnpm") {
        Some("pnpm")
    } else if has(".bun") {
        Some("bun")
    } else if has("yarn") || has(".yarn") {
        Some("yarn")
    } else {
        None
    }
}

/// Homebrew's prefix for a binary in its Cellar (`<prefix>/Cellar/bitx/<version>/bin/bitx`).
pub fn homebrew_prefix(exe: &Path) -> Option<PathBuf> {
    let parts: Vec<_> = exe.components().collect();
    let is =
        |c: &std::path::Component, s: &str| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(s);
    let i = (0..parts.len())
        .find(|&i| is(&parts[i], "Cellar") && parts.get(i + 1).is_some_and(|c| is(c, "bitx")))?;
    Some(parts[..i].iter().collect())
}

/// The install method of the binary at `exe` (canonical), given the installer's default directory, the installer's
/// marker next to it (if any), and whether a directory is a JS project (has a package.json).
pub fn detect(
    exe: &Path,
    installer_dir: &Path,
    marker: Option<&str>,
    is_project: impl Fn(&Path) -> bool,
) -> Method {
    let parts: Vec<String> = exe
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    let has = |i: usize, s: &str| parts.get(i).is_some_and(|p| p.eq_ignore_ascii_case(s));
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();

    // the installer's marker first: the user chose that directory
    if let Some(m) = marker {
        if m.lines().any(|l| l.trim() == "method=installer") {
            let source = m
                .lines()
                .find_map(|l| l.trim().strip_prefix("source="))
                .map(str::to_string);
            return Method::Installer { dir, source };
        }
    }
    // npm's platform package: …/node_modules/@cocycles/bitx-<platform>/bin/bitx
    if let Some(first) = npm_outermost(&parts) {
        let root: PathBuf = parts[..first].iter().collect();
        let parent = first.checked_sub(1).map(|j| parts[j].to_ascii_lowercase());
        let global_dir = parts[..first].iter().any(|p| {
            p.eq_ignore_ascii_case("global")
                || p.eq_ignore_ascii_case(".bun")
                || p.eq_ignore_ascii_case(".yarn")
        });
        return match parent.as_deref() {
            // npm's global prefix: <prefix>/lib/node_modules (Unix), %APPDATA%\npm\node_modules (Windows)
            Some("lib") | Some("npm") if !global_dir && !is_project(&root) => Method::NpmGlobal,
            _ if !global_dir && is_project(&root) => Method::NpmProject(root),
            _ => Method::NpmOther(root),
        };
    }
    // Homebrew: <prefix>/Cellar/bitx/<version>/bin/bitx
    if (0..parts.len()).any(|i| has(i, "Cellar") && has(i + 1, "bitx")) {
        return Method::Homebrew;
    }
    if dir == installer_dir {
        return Method::Installer { dir, source: None };
    }
    if parts.iter().any(|p| p == ".bvm") {
        return Method::Bvm;
    }
    if parts.windows(2).any(|w| w[0] == ".cargo" && w[1] == "bin") {
        return Method::Cargo;
    }
    Method::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }
    fn d(exe: &str, marker: Option<&str>, projects: &[&str]) -> Method {
        let projects: Vec<PathBuf> = projects.iter().map(|s| p(s)).collect();
        detect(&p(exe), &p("/home/u/.bitx/bin"), marker, |r| {
            projects.iter().any(|x| x == r)
        })
    }

    #[test]
    fn npm_global_and_project_installs() {
        assert_eq!(
            d(
                "/usr/local/lib/node_modules/@cocycles/bitx-linux-x64/bin/bitx",
                None,
                &[]
            ),
            Method::NpmGlobal
        );
        assert_eq!(d("/home/u/.nvm/versions/node/v22.1.0/lib/node_modules/@cocycles/bitx-linux-x64/bin/bitx", None, &[]), Method::NpmGlobal);
        assert_eq!(
            d(
                "/home/u/app/node_modules/@cocycles/bitx-linux-x64/bin/bitx",
                None,
                &["/home/u/app"]
            ),
            Method::NpmProject(p("/home/u/app"))
        );
        // pnpm's layout: the project is the outermost node_modules' parent
        assert_eq!(
            d("/home/u/app/node_modules/.pnpm/@cocycles+bitx-linux-x64@0.1.0/node_modules/@cocycles/bitx-linux-x64/bin/bitx", None, &["/home/u/app"]),
            Method::NpmProject(p("/home/u/app"))
        );
        assert_eq!(
            d("/home/u/Library/pnpm/global/5/node_modules/.pnpm/x/node_modules/@cocycles/bitx-darwin-arm64/bin/bitx", None, &["/home/u/Library/pnpm/global/5"]),
            Method::NpmOther(p("/home/u/Library/pnpm/global/5"))
        );
    }

    #[test]
    fn homebrew_installer_and_others() {
        assert_eq!(
            d("/opt/homebrew/Cellar/bitx/0.1.0/bin/bitx", None, &[]),
            Method::Homebrew
        );
        assert_eq!(
            d(
                "/home/linuxbrew/.linuxbrew/Cellar/bitx/0.1.0/bin/bitx",
                None,
                &[]
            ),
            Method::Homebrew
        );
        assert_eq!(
            d("/home/u/.bitx/bin/bitx", None, &[]),
            Method::Installer {
                dir: p("/home/u/.bitx/bin"),
                source: None
            }
        );
        // the marker: any directory, and the mirror it came from
        let m = "method=installer\nversion=0.1.0\nsource=https://mirror.example/bitx/releases\n";
        assert_eq!(
            d("/opt/tools/bitx", Some(m), &[]),
            Method::Installer {
                dir: p("/opt/tools"),
                source: Some("https://mirror.example/bitx/releases".into())
            }
        );
        assert_eq!(
            d("/home/u/.bvm/versions/0.1.0/bitx", None, &[]),
            Method::Bvm
        );
        assert_eq!(d("/home/u/.cargo/bin/bitx", None, &[]), Method::Cargo);
        assert_eq!(
            d("/home/u/src/bitx/target/release/bit", None, &[]),
            Method::Unknown
        );
    }

    #[test]
    fn npm_roots_managers_and_brew_prefixes() {
        assert_eq!(
            npm_root(&p(
                "/usr/local/lib/node_modules/@cocycles/bitx-linux-x64/bin/bitx"
            )),
            Some(p("/usr/local/lib"))
        );
        assert_eq!(
            npm_prefix(&p("/usr/local/lib")),
            if cfg!(windows) {
                p("/usr/local/lib")
            } else {
                p("/usr/local")
            }
        );
        assert_eq!(
            npm_root(&p(
                "/home/u/app/node_modules/.pnpm/x/node_modules/@cocycles/bitx-linux-x64/bin/bitx"
            )),
            Some(p("/home/u/app"))
        );
        assert_eq!(npm_root(&p("/home/u/.bitx/bin/bitx")), None);
        assert_eq!(
            global_manager(&p("/home/u/Library/pnpm/global/5")),
            Some("pnpm")
        );
        assert_eq!(
            global_manager(&p("/home/u/.bun/install/global")),
            Some("bun")
        );
        assert_eq!(
            global_manager(&p("/home/u/.config/yarn/global")),
            Some("yarn")
        );
        assert_eq!(global_manager(&p("/opt/global")), None);
        assert_eq!(
            homebrew_prefix(&p("/opt/homebrew/Cellar/bitx/0.1.0/bin/bitx")),
            Some(p("/opt/homebrew"))
        );
        assert_eq!(homebrew_prefix(&p("/home/u/.bitx/bin/bitx")), None);
    }

    #[test]
    fn upgrade_commands() {
        let def = p("/home/u/.bitx/bin");
        assert_eq!(
            Method::NpmGlobal.upgrade(&def),
            "npm i -g @cocycles/bitx@latest"
        );
        assert_eq!(Method::Homebrew.upgrade(&def), "brew upgrade bitx");
        if !cfg!(windows) {
            let i = Method::Installer {
                dir: def.clone(),
                source: Some(RELEASES.into()),
            };
            assert_eq!(i.upgrade(&def), "curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh");
            let i = Method::Installer {
                dir: p("/opt/tools"),
                source: None,
            };
            assert_eq!(i.upgrade(&def), "curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh -s -- --dir '/opt/tools'");
        }
    }
}
