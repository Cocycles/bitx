//! The git side of `ci sync` (legacy git-ops): run in the workspace, with the sync bot's identity when none is
//! configured. Never force-pushes except a leased delete/re-fork the callers decide on.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Result};

pub const DEFAULT_USER_NAME: &str = "bit-sync[bot]";
pub const DEFAULT_USER_EMAIL: &str = "bit-sync[bot]@users.noreply.github.com";
pub const ALL_HEADS_REFSPEC: &str = "+refs/heads/*:refs/remotes/origin/*";
/// never part of a sync commit, never cleaned
pub const EXCLUDED: &[&str] = &[".bit", "node_modules"];

pub struct Git {
    pub root: PathBuf,
}

pub struct Out {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Git {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    /// A git command; its outcome whatever the exit.
    pub fn run(&self, args: &[&str]) -> Result<Out> {
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.root).args(args);
        // the sync bot's identity when the repository has none (legacy commitWithIdentity)
        if !self.has_identity() {
            cmd.env("GIT_AUTHOR_NAME", DEFAULT_USER_NAME)
                .env("GIT_AUTHOR_EMAIL", DEFAULT_USER_EMAIL)
                .env("GIT_COMMITTER_NAME", DEFAULT_USER_NAME)
                .env("GIT_COMMITTER_EMAIL", DEFAULT_USER_EMAIL);
        }
        let o = crate::diag::proc::output(&mut cmd)?;
        Ok(Out {
            ok: o.status.success(),
            stdout: String::from_utf8_lossy(&o.stdout).to_string(),
            stderr: String::from_utf8_lossy(&o.stderr).to_string(),
        })
    }

    /// A git command that must succeed: its stdout, trimmed.
    pub fn ok(&self, args: &[&str]) -> Result<String> {
        let o = self.run(args)?;
        if !o.ok {
            // (some failures say why on stdout only: commit's "nothing to commit")
            let why = if o.stderr.trim().is_empty() {
                o.stdout.trim()
            } else {
                o.stderr.trim()
            };
            bail!("git {} failed: {why}", args.join(" "));
        }
        Ok(o.stdout.trim().to_string())
    }

    fn has_identity(&self) -> bool {
        let get = |k: &str| {
            Command::new("git")
                .current_dir(&self.root)
                .args(["config", "--get", k])
                .output()
                .ok()
                .is_some_and(|o| o.status.success() && !o.stdout.is_empty())
        };
        get("user.name") && get("user.email")
    }

    pub fn fetch_all(&self) -> Result<()> {
        self.ok(&["fetch", "--prune", "origin", ALL_HEADS_REFSPEC])
            .map(|_| ())
    }

    pub fn remote_branch_exists(&self, branch: &str) -> bool {
        self.run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/origin/{branch}"),
        ])
        .is_ok_and(|o| o.ok && !o.stdout.trim().is_empty())
    }

    pub fn local_branch_exists(&self, branch: &str) -> bool {
        self.run(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .is_ok_and(|o| o.ok && !o.stdout.trim().is_empty())
    }

    pub fn rev(&self, r: &str) -> Option<String> {
        self.run(&["rev-parse", "--verify", "--quiet", r])
            .ok()
            .filter(|o| o.ok)
            .map(|o| o.stdout.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// The repository's default branch as it states it (legacy detectDefaultBranchName): the local origin/HEAD,
    /// the remote's own answer, then main/master among the remote branches.
    pub fn detect_default_branch(&self) -> Option<String> {
        let valid = |b: &str| super::config::validate_branch_name(b).is_none();
        if let Some(r) = self
            .run(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
            .ok()
            .filter(|o| o.ok)
        {
            if let Some(b) = r.stdout.trim().strip_prefix("origin/").filter(|b| valid(b)) {
                return Some(b.to_string());
            }
        }
        if let Ok(o) = self.run(&["ls-remote", "--symref", "origin", "HEAD"]) {
            if let Some(b) = o
                .stdout
                .lines()
                .find_map(|l| {
                    l.strip_prefix("ref: refs/heads/")
                        .and_then(|r| r.split_whitespace().next())
                })
                .filter(|b| valid(b))
            {
                return Some(b.to_string());
            }
        }
        let remote = self
            .run(&["branch", "-r"])
            .map(|o| o.stdout)
            .unwrap_or_default();
        let has = |b: &str| remote.lines().any(|l| l.trim() == b);
        if has("origin/main") {
            return Some("main".into());
        }
        if has("origin/master") {
            return Some("master".into());
        }
        None
    }

    pub fn current_branch(&self) -> Option<String> {
        self.run(&["symbolic-ref", "--short", "HEAD"])
            .ok()
            .filter(|o| o.ok)
            .map(|o| o.stdout.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Untracked files go, except .bit and node_modules (legacy cleanUntrackedScoped).
    pub fn clean_scoped(&self) -> Result<()> {
        let mut args = vec!["clean", "-fdx"];
        for e in EXCLUDED {
            args.push("-e");
            args.push(e);
        }
        self.ok(&args).map(|_| ())
    }

    /// The working tree on `branch` at a pristine `start` (legacy checkoutPristine): refuses to reset a local
    /// branch carrying commits no remote branch has.
    pub fn checkout_pristine(&self, branch: &str, start: Option<&str>) -> Result<()> {
        if start.is_some() && self.local_branch_exists(branch) {
            let contained = self.run(&[
                "branch",
                "-r",
                "--contains",
                &format!("refs/heads/{branch}"),
            ])?;
            if contained.stdout.trim().is_empty() {
                bail!("local branch \"{branch}\" has commits that no remote branch contains — resetting it would orphan them (recoverable only from the reflog). Push or back up the local branch, delete it, or run from a clean checkout");
            }
        }
        match start {
            Some(s) => self.ok(&["checkout", "-f", "-B", branch, s])?,
            None => self.ok(&["checkout", "-f", branch])?,
        };
        self.clean_scoped()
    }

    /// Changed paths of the working tree (porcelain), without .bit / node_modules.
    pub fn dirty_files(&self) -> Result<Vec<String>> {
        let o = self.run(&["status", "--porcelain", "--untracked-files=all"])?;
        if !o.ok {
            bail!("git status failed: {}", o.stderr.trim());
        }
        // a file status calls modified whose content git normalizes back to the committed one isn't drift: with
        // core.autocrlf (Git for Windows' default) a CRLF checkout rewritten with LF shows " M", and staging it
        // leaves nothing to commit. `git diff` compares the normalized content.
        let modified_only = |code: &str| code.chars().all(|c| c == 'M' || c == ' ');
        // (None inside: git diff failed - no HEAD yet - and every such file counts)
        let mut changed: Option<Option<std::collections::HashSet<String>>> = None;
        let mut files = Vec::new();
        for l in o.stdout.lines() {
            let (Some(code), Some(p)) = (l.get(..2), l.get(3..)) else {
                continue;
            };
            let p = p.trim_matches('"').to_string();
            if is_non_content_path(&p) {
                continue;
            }
            if modified_only(code) {
                let changed = changed.get_or_insert_with(|| {
                    self.run(&["diff", "--name-only", "HEAD"])
                        .ok()
                        .filter(|d| d.ok)
                        .map(|d| {
                            d.stdout
                                .lines()
                                .map(|x| x.trim_matches('"').to_string())
                                .collect()
                        })
                });
                if changed.as_ref().is_some_and(|c| !c.contains(&p)) {
                    continue;
                }
            }
            files.push(p);
        }
        Ok(files)
    }

    /// Stages everything but .bit / node_modules.
    pub fn add_all(&self) -> Result<()> {
        let mut args = vec!["add", "-A", "--", "."];
        let excl: Vec<String> = EXCLUDED.iter().map(|e| format!(":(exclude){e}")).collect();
        args.extend(excl.iter().map(String::as_str));
        // git refuses an excluded path that .gitignore already matches: add everything, then unstage those
        if self.run(&args)?.ok {
            return Ok(());
        }
        self.ok(&["add", "-A", "--", "."])?;
        let mut reset = vec!["reset", "-q", "--"];
        reset.extend(EXCLUDED);
        self.ok(&reset).map(|_| ())
    }

    pub fn commit(&self, message: &str) -> Result<()> {
        self.ok(&["commit", "-q", "--no-verify", "-m", message])
            .map(|_| ())
    }
}

/// .bit, node_modules (and what's under them): not content.
pub fn is_non_content_path(p: &str) -> bool {
    EXCLUDED
        .iter()
        .any(|e| p == *e || p.starts_with(&format!("{e}/")) || p.contains(&format!("/{e}/")))
}

/// A push refused because the remote ref moved under a lease (or the ref transaction): legacy isStaleLeaseRejection.
pub fn is_stale_lease_rejection(message: &str) -> bool {
    let m = message.to_lowercase();
    [
        "stale info",
        "force-with-lease",
        "but expected",
        "incorrect old value",
    ]
    .iter()
    .any(|k| m.contains(k))
}
