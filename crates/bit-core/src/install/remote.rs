//! Dependencies that aren't registry ranges: a tarball's URL (`https://…/x-1.0.0.tgz`) and a git repository
//! (`git+https://host/x.git#ref`, `git+ssh://…`, `github:owner/repo#ref`, `owner/repo#ref`, `gitlab:`, `bitbucket:`).
//!
//! Each resolves to the node id pnpm gives it, so bit.lock and a pnpm-lock.yaml bitx writes name it as pnpm does:
//! - a tarball: `name@<its URL>`, its integrity the downloaded file's sha512;
//! - a repository on GitHub, GitLab or Bitbucket: `name@<the host's archive URL for the commit>` (GitHub's
//!   `https://codeload.github.com/<owner>/<repo>/tar.gz/<sha>`), fetched as that archive;
//! - any other repository: `name@git+<url>#<sha>`, fetched with a shallow `git fetch` of the commit.
//!
//! A ref (a branch, a tag) is read with `git ls-remote`, from the repository's own host - nothing else is asked. A
//! repository's archive isn't byte-for-byte stable across time (the host compresses it again), and pnpm records no
//! integrity for one: the commit pins its content, so the package store keys it by an integrity derived from the
//! commit's id, and the download isn't checked against a digest of the file.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha512};

use super::registry::{Downloader, Registries, Store};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hosted {
    GitHub,
    GitLab,
    Bitbucket,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteSpec {
    /// a tarball at a URL
    Tarball(String),
    /// a git repository: the URL `git` reads (`https://…`, `ssh://…`, `file://…`), a committish (None: its default
    /// branch), and its owner/repo on a known host
    Git {
        url: String,
        committish: Option<String>,
        hosted: Option<(Hosted, String, String)>,
    },
}

impl RemoteSpec {
    /// A dependency's spec as a tarball or a repository; None for anything else (a range, `file:`, `workspace:`, …).
    pub fn parse(spec: &str) -> Option<RemoteSpec> {
        let spec = spec.trim();
        let (body, committish) = match spec.split_once('#') {
            Some((b, c)) if !c.is_empty() => (b, Some(c.to_string())),
            Some((b, _)) => (b, None),
            None => (spec, None),
        };
        for (prefix, host) in [
            ("github:", Hosted::GitHub),
            ("gitlab:", Hosted::GitLab),
            ("bitbucket:", Hosted::Bitbucket),
        ] {
            if let Some(path) = body.strip_prefix(prefix) {
                let (owner, repo) = owner_repo(path)?;
                return Some(hosted_spec(host, owner, repo, committish));
            }
        }
        if let Some(rest) = body.strip_prefix("git+") {
            return Some(git_url_spec(rest, committish));
        }
        if body.starts_with("git://") {
            return Some(git_url_spec(body, committish));
        }
        if body.starts_with("http://") || body.starts_with("https://") {
            // a repository's page on a known host (`https://github.com/owner/repo(.git)`): the repository
            if let Some((host, owner, repo)) = hosted_url(body) {
                if !body.ends_with(".tgz") && !body.ends_with(".tar.gz") {
                    return Some(hosted_spec(host, &owner, &repo, committish));
                }
            }
            return Some(RemoteSpec::Tarball(spec.to_string()));
        }
        // `owner/repo` (npm's GitHub shorthand): one slash, nothing else that makes it a path or a range
        if !body.contains(':')
            && !body.starts_with(['.', '/', '@', '~'])
            && body.matches('/').count() == 1
            && !body.contains(' ')
        {
            let (owner, repo) = owner_repo(body)?;
            return Some(hosted_spec(Hosted::GitHub, owner, repo, committish));
        }
        None
    }
}

fn owner_repo(path: &str) -> Option<(&str, &str)> {
    let (owner, repo) = path.split_once('/')?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    (ok(owner) && ok(repo)).then_some((owner, repo))
}

fn hosted_spec(host: Hosted, owner: &str, repo: &str, committish: Option<String>) -> RemoteSpec {
    let domain = match host {
        Hosted::GitHub => "github.com",
        Hosted::GitLab => "gitlab.com",
        Hosted::Bitbucket => "bitbucket.org",
    };
    RemoteSpec::Git {
        url: format!("https://{domain}/{owner}/{repo}.git"),
        committish,
        hosted: Some((host, owner.to_string(), repo.to_string())),
    }
}

/// `https://github.com/owner/repo(.git)`, `ssh://git@github.com/owner/repo.git`, `git@github.com:owner/repo.git` →
/// the host, owner and repo
fn hosted_url(url: &str) -> Option<(Hosted, String, String)> {
    let after_scheme = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let after_user = after_scheme
        .rsplit_once('@')
        .map(|(_, r)| r)
        .unwrap_or(after_scheme);
    let (domain, path) = after_user.split_once(['/', ':'])?;
    let host = match domain.to_ascii_lowercase().as_str() {
        "github.com" | "www.github.com" => Hosted::GitHub,
        "gitlab.com" => Hosted::GitLab,
        "bitbucket.org" => Hosted::Bitbucket,
        _ => return None,
    };
    let (owner, repo) = owner_repo(path.trim_end_matches('/'))?;
    Some((host, owner.to_string(), repo.to_string()))
}

fn git_url_spec(url: &str, committish: Option<String>) -> RemoteSpec {
    // (an unsafe URL stays one: commit_of refuses it, with the reason)
    // (scp-like `git@github.com:owner/repo.git` - `git+ssh://git@github.com:owner/repo.git` in npm's form - is git's own)
    let url = match url.strip_prefix("ssh://") {
        Some(rest)
            if rest.split('/').next().is_some_and(|h| {
                h.contains(':')
                    && !h
                        .rsplit(':')
                        .next()
                        .unwrap_or("")
                        .chars()
                        .all(|c| c.is_ascii_digit())
            }) =>
        {
            rest.to_string()
        }
        _ => url.to_string(),
    };
    let hosted = hosted_url(&url);
    RemoteSpec::Git {
        url,
        committish,
        hosted,
    }
}

/// Whether the declared spec `spec` names the remote package `version` (a node id's version part) without asking its
/// host: a spec it was resolved from (`specs`, recorded in bit.lock), its tarball's URL, or a git spec pinning its
/// commit in the same repository.
pub fn names(spec: &str, version: &str, specs: &[&str]) -> bool {
    if specs.contains(&spec.trim()) {
        return true;
    }
    match RemoteSpec::parse(spec) {
        Some(RemoteSpec::Tarball(url)) => url == version,
        Some(RemoteSpec::Git {
            url,
            committish: Some(c),
            hosted,
        }) if is_sha(&c) => {
            let c = c.to_ascii_lowercase();
            match (hosted, archive_commit(version)) {
                (Some((host, owner, repo)), Some(_)) => {
                    archive_url(&host, &owner, &repo, &c) == version
                }
                _ => git_version_parts(version).is_some_and(|(u, sha)| u == url && sha == c),
            }
        }
        _ => false,
    }
}

/// What a remote spec resolved to.
#[derive(Debug, Clone)]
pub struct Resolved {
    /// the node id's version part (`name@<this>`): the tarball's URL, a host's archive URL, `git+<url>#<sha>`
    pub version: String,
    pub integrity: String,
    /// the package's own package.json
    pub manifest: Value,
}

/// A node id's version part that names a remote package (a URL or a git repository).
pub fn is_remote_version(version: &str) -> bool {
    version.starts_with("https://")
        || version.starts_with("http://")
        || version.starts_with("git+")
        || version.starts_with("git://")
}

/// A remote version whose content its commit pins (a host's archive of a commit, a git repository): stored under the
/// integrity [`commit_integrity`] gives it, not checked against a digest of the download.
pub fn is_commit_version(version: &str) -> bool {
    version.starts_with("git+")
        || version.starts_with("git://")
        || archive_commit(version).is_some()
}

/// GitHub's, GitLab's and Bitbucket's archive URL of a commit → (the repository's https URL, the commit)
fn archive_commit(url: &str) -> Option<(String, String)> {
    if let Some(rest) = url.strip_prefix("https://codeload.github.com/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if let [owner, repo, "tar.gz", sha] = parts.as_slice() {
            return Some((
                format!("https://github.com/{owner}/{repo}.git"),
                sha.to_string(),
            ));
        }
    }
    if let Some(rest) = url.strip_prefix("https://gitlab.com/api/v4/projects/") {
        let (project, query) = rest.split_once("/repository/archive.tar.gz?ref=")?;
        return Some((
            format!("https://gitlab.com/{}.git", project.replace("%2F", "/")),
            query.to_string(),
        ));
    }
    if let Some(rest) = url.strip_prefix("https://bitbucket.org/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if let [owner, repo, "get", file] = parts.as_slice() {
            return Some((
                format!("https://bitbucket.org/{owner}/{repo}.git"),
                file.strip_suffix(".tar.gz")?.to_string(),
            ));
        }
    }
    None
}

fn archive_url(host: &Hosted, owner: &str, repo: &str, sha: &str) -> String {
    match host {
        Hosted::GitHub => format!("https://codeload.github.com/{owner}/{repo}/tar.gz/{sha}"),
        Hosted::GitLab => format!("https://gitlab.com/api/v4/projects/{owner}%2F{repo}/repository/archive.tar.gz?ref={sha}"),
        Hosted::Bitbucket => format!("https://bitbucket.org/{owner}/{repo}/get/{sha}.tar.gz"),
    }
}

/// The package store's key of a package its commit pins.
pub fn commit_integrity(version: &str) -> String {
    format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD
            .encode(Sha512::digest(format!("bitx-git:{version}").as_bytes()))
    )
}

/// `git+<url>#<sha>` → (url, sha)
fn git_version_parts(version: &str) -> Option<(String, String)> {
    let rest = version.strip_prefix("git+").unwrap_or(version);
    let (url, sha) = rest.rsplit_once('#')?;
    Some((url.to_string(), sha.to_string()))
}

fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// The commit a repository's ref names (its default branch's head without one), from `git ls-remote`.
/// The transports a git dependency may use: never `ext::` or another helper that runs a command, whatever the user's
/// git config allows
const GIT_PROTOCOLS: &str = "https:http:ssh:git:file";

/// A repository URL git reads as a URL, never as an option (`--upload-pack=…` from a package.json or a lockfile):
/// `https://`, `http://`, `ssh://`, `git://`, `file://`, or scp-like `user@host:path`
fn safe_git_url(url: &str) -> bool {
    let scheme = ["https://", "http://", "ssh://", "git://", "file://"]
        .iter()
        .any(|s| url.starts_with(s));
    let scp = url.split_once(':').is_some_and(|(host, path)| {
        host.contains('@')
            && !host.contains('/')
            && !path.starts_with("//")
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "@.-_".contains(c))
    });
    !url.starts_with('-')
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && (scheme || scp)
}

fn commit_of(url: &str, committish: Option<&str>) -> Result<String> {
    if !safe_git_url(url) {
        bail!("{url}: not a git repository URL bitx fetches (https, ssh, git, file, or user@host:path)");
    }
    if let Some(c) = committish.filter(|c| is_sha(c)) {
        return Ok(c.to_ascii_lowercase());
    }
    if committish.is_some_and(|c| c.starts_with("semver:")) {
        bail!("a git dependency's semver range (#{}) isn't supported yet: pin a tag, branch or commit", committish.unwrap_or_default());
    }
    let mut out = Command::new("git");
    out.args(["ls-remote", "--", url])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", GIT_PROTOCOLS)
        .stdin(std::process::Stdio::null());
    let out = crate::diag::proc::output(&mut out)
        .with_context(|| format!("running git ls-remote {url} (is git installed?)"))?;
    if !out.status.success() {
        bail!(
            "git ls-remote {url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let refs: Vec<(String, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            l.split_once('\t')
                .map(|(sha, r)| (sha.trim().to_string(), r.trim().to_string()))
        })
        .collect();
    let find = |name: &str| {
        refs.iter()
            .find(|(_, r)| r == name)
            .map(|(sha, _)| sha.clone())
    };
    match committish {
        None => find("HEAD").ok_or_else(|| anyhow!("{url} has no HEAD")),
        Some(c) => find(&format!("refs/tags/{c}^{{}}"))
            .or_else(|| find(&format!("refs/tags/{c}")))
            .or_else(|| find(&format!("refs/heads/{c}")))
            .or_else(|| find(c))
            // an abbreviated commit: only the server knows it; not resolvable without a clone
            .or_else(|| {
                refs.iter()
                    .find(|(sha, _)| c.len() >= 7 && sha.starts_with(&c.to_ascii_lowercase()))
                    .map(|(sha, _)| sha.clone())
            })
            .ok_or_else(|| anyhow!("{url} has no branch, tag or commit {c}")),
    }
}

impl Downloader {
    /// Resolve a remote spec: the package fetched into the store, its manifest read from there.
    pub fn resolve_remote(
        &self,
        regs: &Registries,
        store: &Store,
        spec: &RemoteSpec,
    ) -> Result<Resolved> {
        let version = match spec {
            RemoteSpec::Tarball(url) => {
                let bytes = self.download(regs, url)?;
                let integrity = format!(
                    "sha512-{}",
                    base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&bytes))
                );
                if !store.has(&integrity) {
                    super::registry::extract(&bytes, &store.path_for(&integrity)?)?;
                }
                return Ok(Resolved {
                    version: url.clone(),
                    manifest: read_manifest(&store.path_for(&integrity)?)?,
                    integrity,
                });
            }
            RemoteSpec::Git {
                url,
                committish,
                hosted,
            } => {
                let sha = commit_of(url, committish.as_deref())?;
                match hosted {
                    Some((host, owner, repo)) => archive_url(host, owner, repo, &sha),
                    None => format!("git+{url}#{sha}"),
                }
            }
        };
        let integrity = commit_integrity(&version);
        self.fetch_remote(regs, store, &version, &integrity)?;
        Ok(Resolved {
            manifest: read_manifest(&store.path_for(&integrity)?)?,
            version,
            integrity,
        })
    }

    /// Fetch a remote package (a node id's version part: see [`is_remote_version`]) into the store, under `integrity`.
    /// Returns the bytes downloaded.
    pub fn fetch_remote(
        &self,
        regs: &Registries,
        store: &Store,
        version: &str,
        integrity: &str,
    ) -> Result<usize> {
        if store.has(integrity) {
            return Ok(0);
        }
        let dest = store.path_for(integrity)?;
        if !is_commit_version(version) {
            let bytes = self.download(regs, version)?;
            super::registry::verify(&bytes, integrity)?;
            super::registry::extract(&bytes, &dest)?;
            return Ok(bytes.len());
        }
        // a host's archive of the commit; a private repository (no archive without credentials) is cloned instead
        if let Some((repo, sha)) = archive_commit(version) {
            return match self.download(regs, version) {
                Ok(bytes) => {
                    super::registry::extract(&bytes, &dest)?;
                    Ok(bytes.len())
                }
                Err(e) => clone_into(&repo, &sha, &dest)
                    .map(|_| 0)
                    .map_err(|c| anyhow!("{e:#}; cloning {repo}: {c:#}")),
            };
        }
        let (url, sha) =
            git_version_parts(version).ok_or_else(|| anyhow!("{version}: not a git commit"))?;
        clone_into(&url, &sha, &dest)?;
        Ok(0)
    }

    /// GET a URL's bytes (retried as a registry's tarball is), with the .npmrc credentials for its host.
    pub(crate) fn download(&self, regs: &Registries, url: &str) -> Result<Vec<u8>> {
        let origin = url.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
        self.get_bytes(regs, &origin, url)
    }
}

/// The repository's commit `sha`, its files (not `.git`) as the store's package at `dest`.
fn clone_into(url: &str, sha: &str, dest: &Path) -> Result<()> {
    if !safe_git_url(url) || !is_sha(sha) {
        bail!("{url}#{sha}: not a git repository URL and commit bitx fetches");
    }
    // beside the entry under a short name, not `<entry>.git<id>`: the entry's 126-character name and git's own paths
    // inside (`.git/objects/info/alternates`) pass Windows' 260-character limit under a long home directory
    // (`.tmp`: an interrupted one is a leftover store pruning removes)
    let tmp = dest.with_file_name(format!(
        "git.tmp{}",
        &uuid::Uuid::new_v4().simple().to_string()[..16]
    ));
    std::fs::create_dir_all(&tmp)?;
    // (Windows: and a repository's own deep paths past it too)
    let long_paths: &[&str] = if cfg!(windows) {
        &["-c", "core.longpaths=true"]
    } else {
        &[]
    };
    let git = |args: &[&str]| -> Result<()> {
        let mut cmd = Command::new("git");
        cmd.args(long_paths)
            .args(args)
            .current_dir(&tmp)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", GIT_PROTOCOLS)
            .stdin(std::process::Stdio::null());
        let out = crate::diag::proc::output(&mut cmd).context("running git")?;
        if !out.status.success() {
            bail!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    };
    let result = (|| -> Result<()> {
        git(&["init", "-q"])?;
        git(&["remote", "add", "--", "origin", url])?;
        // the commit alone, when the server serves one by id; else the whole history
        if git(&["fetch", "-q", "--depth", "1", "origin", sha]).is_err() {
            git(&["fetch", "-q", "origin"])?;
        }
        git(&["-c", "advice.detachedHead=false", "checkout", "-q", sha])?;
        std::fs::remove_dir_all(tmp.join(".git"))?;
        std::fs::write(tmp.join(".complete"), b"")?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p)?;
    }
    if std::fs::rename(&tmp, dest).is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    Ok(())
}

fn read_manifest(dir: &PathBuf) -> Result<Value> {
    let text = std::fs::read_to_string(dir.join("package.json"))
        .with_context(|| format!("{}: no package.json", dir.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{}: reading package.json", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_urls_reach_git() {
        for ok in [
            "https://github.com/a/b.git",
            "ssh://git@host/a/b.git",
            "git://host/a.git",
            "file:///tmp/repo",
            "git@github.com:a/b.git",
        ] {
            assert!(safe_git_url(ok), "{ok}");
        }
        for bad in [
            "--upload-pack=touch /tmp/x",
            "-u",
            "ext::sh -c touch% /tmp/x",
            "fd::3",
            "https://host/a b",
            "/tmp/repo",
            "host:path",
        ] {
            assert!(!safe_git_url(bad), "{bad}");
        }
        assert!(commit_of("--upload-pack=touch /tmp/x", Some("main")).is_err());
        assert!(clone_into(
            "file:///tmp/x",
            "--upload-pack=x",
            Path::new("/nonexistent/x")
        )
        .is_err());
    }

    fn git(url: &str, c: Option<&str>, hosted: Option<(Hosted, &str, &str)>) -> RemoteSpec {
        RemoteSpec::Git {
            url: url.into(),
            committish: c.map(String::from),
            hosted: hosted.map(|(h, o, r)| (h, o.into(), r.into())),
        }
    }

    #[test]
    fn specs() {
        let gh = |c: Option<&str>| {
            git(
                "https://github.com/jonschlinkert/is-odd.git",
                c,
                Some((Hosted::GitHub, "jonschlinkert", "is-odd")),
            )
        };
        assert_eq!(
            RemoteSpec::parse("github:jonschlinkert/is-odd#3.0.1"),
            Some(gh(Some("3.0.1")))
        );
        assert_eq!(
            RemoteSpec::parse("jonschlinkert/is-odd#3.0.1"),
            Some(gh(Some("3.0.1")))
        );
        assert_eq!(RemoteSpec::parse("jonschlinkert/is-odd"), Some(gh(None)));
        assert_eq!(
            RemoteSpec::parse("https://github.com/jonschlinkert/is-odd"),
            Some(gh(None))
        );
        assert_eq!(
            RemoteSpec::parse("git+https://github.com/stevemao/left-pad.git#v1.3.0"),
            Some(git(
                "https://github.com/stevemao/left-pad.git",
                Some("v1.3.0"),
                Some((Hosted::GitHub, "stevemao", "left-pad"))
            ))
        );
        assert_eq!(
            RemoteSpec::parse("git+ssh://git@github.com/stevemao/left-pad.git"),
            Some(git(
                "ssh://git@github.com/stevemao/left-pad.git",
                None,
                Some((Hosted::GitHub, "stevemao", "left-pad"))
            ))
        );
        assert_eq!(
            RemoteSpec::parse("git+ssh://git@github.com:stevemao/left-pad.git#main"),
            Some(git(
                "git@github.com:stevemao/left-pad.git",
                Some("main"),
                Some((Hosted::GitHub, "stevemao", "left-pad"))
            ))
        );
        assert_eq!(
            RemoteSpec::parse("git+https://git.example.com/x/y.git#abc"),
            Some(git("https://git.example.com/x/y.git", Some("abc"), None))
        );
        assert_eq!(
            RemoteSpec::parse("git+file:///tmp/r.git"),
            Some(git("file:///tmp/r.git", None, None))
        );
        assert_eq!(
            RemoteSpec::parse("gitlab:o/r#v1"),
            Some(git(
                "https://gitlab.com/o/r.git",
                Some("v1"),
                Some((Hosted::GitLab, "o", "r"))
            ))
        );
        assert_eq!(
            RemoteSpec::parse("https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz"),
            Some(RemoteSpec::Tarball(
                "https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz".into()
            ))
        );
        assert_eq!(
            RemoteSpec::parse("https://github.com/o/r/archive/v1.tar.gz"),
            Some(RemoteSpec::Tarball(
                "https://github.com/o/r/archive/v1.tar.gz".into()
            ))
        );
        for not in [
            "^1.0.0",
            "latest",
            "file:../x",
            "workspace:*",
            "link:../x",
            "npm:a@1",
            "./x/y",
            "@scope/pkg",
            "catalog:",
            ">=1 <2",
        ] {
            assert_eq!(RemoteSpec::parse(not), None, "{not}");
        }
    }

    #[test]
    fn a_declared_spec_names_a_locked_package() {
        let sha = "ff8e7ba8b4122829cf66125ca8445cac7f073bce";
        let locked = format!("https://codeload.github.com/stevemao/left-pad/tar.gz/{sha}");
        assert!(names(
            "git+https://github.com/stevemao/left-pad.git#v1.3.0",
            &locked,
            &["git+https://github.com/stevemao/left-pad.git#v1.3.0"]
        ));
        assert!(!names(
            "git+https://github.com/stevemao/left-pad.git#v1.2.0",
            &locked,
            &["git+https://github.com/stevemao/left-pad.git#v1.3.0"]
        ));
        assert!(names(
            &format!("github:stevemao/left-pad#{sha}"),
            &locked,
            &[]
        ));
        assert!(!names("^1.3.0", &locked, &[]));
        let url = "https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz";
        assert!(names(url, url, &[]));
        assert!(!names(
            "https://registry.npmjs.org/is-number/-/is-number-6.0.0.tgz",
            url,
            &[]
        ));
        assert!(names(
            &format!("git+file:///tmp/r.git#{sha}"),
            &format!("git+file:///tmp/r.git#{sha}"),
            &[]
        ));
    }

    #[test]
    fn archive_urls_name_their_commit() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        for host in [Hosted::GitHub, Hosted::GitLab, Hosted::Bitbucket] {
            let url = archive_url(&host, "o", "r", sha);
            assert!(is_commit_version(&url), "{url}");
            assert_eq!(archive_commit(&url).unwrap().1, sha);
        }
        assert!(is_commit_version(&format!(
            "git+https://git.example.com/x.git#{sha}"
        )));
        assert!(!is_commit_version(
            "https://registry.npmjs.org/is-number/-/is-number-7.0.0.tgz"
        ));
        assert_eq!(
            git_version_parts(&format!("git+file:///tmp/r.git#{sha}")),
            Some(("file:///tmp/r.git".into(), sha.into()))
        );
    }
}
