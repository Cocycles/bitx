//! `bit ci sync --init` (legacy init-scaffold + agents-md): writes the two GitHub workflows at the repository root,
//! the sync config block in workspace.jsonc and the sync rules in AGENTS.md, then prints the steps that need a person.
//! Never overwrites a file and never reconciles; safe to re-run.

use std::path::{Component, Path, PathBuf};

use anyhow::Result;
use serde_json::json;

use super::git::Git;
use crate::workspace::Workspace;

const BIT_SYNC_WORKFLOW_RAW: &str = include_str!("templates/bit-sync.yml");
const BIT_RELEASE_WORKFLOW_RAW: &str = include_str!("templates/bit-release.yml");
const AGENTS_SECTION_RAW: &str = include_str!("templates/agents-sync-section.md");

const SYNC_MARKER: &str = "branches-ignore: [main, 'bit-sync/**']";
const RELEASE_MARKER: &str = "branches: [main]";
const WS_DIR_MARKER: &str = "# ws-dir: packages/my-workspace";

const SYNC_REL: &str = ".github/workflows/bit-sync.yml";
const RELEASE_REL: &str = ".github/workflows/bit-release.yml";
const AGENTS_REL: &str = "AGENTS.md";
const AGENTS_SECTION_START: &str = "<!-- bit-ci-sync:start";
const AGENTS_SECTION_END: &str = "<!-- bit-ci-sync:end -->";
const UNKNOWN_REPO: &str = "<org>/<this-repo>";

const WEBHOOK_PAYLOAD_TEMPLATE: &str = r#"{"event_type":"bit-export","client_payload":{"laneId":"{{laneId}}","componentIds":"{{componentIds}}","owner":"{{owner}}","actor":"{{username}}"}}"#;
const SETUP_GUIDE_URL: &str =
    "https://github.com/teambit/acme-modular-store#set-it-up-for-your-own-scope";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Written,
    Updated,
    Skipped,
}

struct FileOutcome {
    relative: &'static str,
    status: Status,
    note: Option<String>,
    display: String,
}

fn yaml_single_quoted(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

/// A POSIX shell word: plain names as they are, anything else single-quoted.
pub fn shell_quote(v: &str) -> String {
    if !v.is_empty()
        && v.chars()
            .all(|c| c.is_alphanumeric() || "_./@:+-".contains(c))
    {
        v.to_string()
    } else {
        format!("'{}'", v.replace('\'', "'\\''"))
    }
}

fn render_workflow(raw: &str, marker: &str, default_branch: &str, ws_dir: Option<&str>) -> String {
    let substituted = marker.replacen("main", &yaml_single_quoted(default_branch), 1);
    let out = raw.replacen(marker, &substituted, 1);
    match ws_dir.filter(|d| !d.is_empty() && *d != ".") {
        Some(d) => out.replacen(
            WS_DIR_MARKER,
            &format!("ws-dir: {}", yaml_single_quoted(d)),
            1,
        ),
        None => out,
    }
}

fn write_if_absent(
    root: &Path,
    rel: &'static str,
    content: &str,
) -> Result<(&'static str, Status)> {
    let abs = root.join(rel);
    if abs.exists() {
        return Ok((rel, Status::Skipped));
    }
    std::fs::create_dir_all(abs.parent().unwrap())?;
    std::fs::write(&abs, content)?;
    Ok((rel, Status::Written))
}

/// The remote's host (legacy remoteHost).
fn remote_host(url: &str) -> Option<String> {
    let mut u = url.trim();
    if let Some(i) = u.find("://") {
        if u[..i].chars().all(|c| c.is_ascii_alphabetic() || c == '+') {
            u = &u[i + 3..];
        }
    }
    if let Some(at) = u.find('@') {
        if !u[..at].contains('/') {
            u = &u[at + 1..];
        }
    }
    let host: String = u.chars().take_while(|c| *c != ':' && *c != '/').collect();
    (!host.is_empty()).then(|| host.to_lowercase())
}

fn github_server_host() -> String {
    std::env::var("GITHUB_SERVER_URL")
        .ok()
        .and_then(|u| remote_host(&u))
        .unwrap_or_else(|| "github.com".into())
}

fn github_hosts() -> Vec<String> {
    let s = github_server_host();
    if s == "github.com" {
        vec![s]
    } else {
        vec!["github.com".into(), s]
    }
}

struct OwnerRepo {
    owner: String,
    repo: String,
    host: String,
}

/// `owner/repo` of a GitHub remote (legacy parseGitHubRepo).
fn derive_owner_repo(url: Option<&str>) -> Option<OwnerRepo> {
    let url = url?.trim();
    let host = remote_host(url)?;
    if !github_hosts().contains(&host) {
        return None;
    }
    let has_scheme = url.find("://").is_some_and(|i| {
        url[..i]
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c == '+')
    });
    let lower = url.to_lowercase();
    let after = if has_scheme {
        let i = lower.find(&host)? + host.len();
        let rest = &url[i..];
        let rest = rest
            .strip_prefix(':')
            .map(|r| r.trim_start_matches(|c: char| c.is_ascii_digit()))
            .unwrap_or(rest);
        rest.strip_prefix('/')?
    } else {
        let i = lower.find(&host)? + host.len();
        url[i..].strip_prefix([':', '/'])?
    };
    let path = after.strip_suffix(".git").unwrap_or(after);
    let mut parts = path.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(OwnerRepo {
        owner: owner.into(),
        repo: repo.into(),
        host,
    })
}

/// The GitHub API URL for an enterprise host (legacy gitHubApiUrl), or the reason the token must not go there.
fn github_api_url(host: &str) -> std::result::Result<String, String> {
    let server = std::env::var("GITHUB_SERVER_URL").ok();
    let server_host = github_server_host();
    let Some(server) = server.filter(|_| server_host != "github.com" && host == server_host) else {
        return Ok("https://api.github.com".into());
    };
    let refuse = |reason: String| {
        Err(format!("{reason} — refusing to send the token of the GITHUB_SERVER_URL instance \"{server}\" to it"))
    };
    if !(server.starts_with("http://") || server.starts_with("https://")) {
        return refuse("GITHUB_SERVER_URL is not an http(s) URL".into());
    }
    let origin = server.trim_end_matches('/').to_string();
    match std::env::var("GITHUB_API_URL").ok() {
        None => Ok(format!("{origin}/api/v3")),
        Some(api) => {
            let api_host = remote_host(&api).unwrap_or_default();
            if api_host != server_host && api_host != format!("api.{server_host}") {
                return refuse(format!(
                    "GITHUB_API_URL \"{api}\" is not on {server_host} or api.{server_host}"
                ));
            }
            if server.starts_with("https://") && !api.starts_with("https://") {
                return refuse(format!("GITHUB_API_URL \"{api}\" is not https"));
            }
            Ok(api.trim_end_matches('/').to_string())
        }
    }
}

fn is_local_path_remote(url: &str) -> bool {
    let u = url.trim();
    let lower = u.to_lowercase();
    if lower.starts_with("file://") {
        return true;
    }
    if let Some(i) = u.find("://") {
        if u[..i]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
            && u[..i]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        {
            return false;
        }
    }
    let b = u.as_bytes();
    if b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
    {
        return true;
    }
    // scp-like `host:path`: no slash before the first colon
    match u.find(':') {
        Some(i) => u[..i].contains(['/', '\\']) || i == 0,
        None => true,
    }
}

fn redact_remote_url(url: &str) -> String {
    let u = url.trim();
    let lower = u.to_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let i = u.find("://").unwrap() + 3;
        if let Some(at) = u[i..].find('@').filter(|at| !u[i..i + at].contains('/')) {
            return format!("{}{}", &u[..i], &u[i + at + 1..]);
        }
        return u.to_string();
    }
    if let Some(i) = u.find("://") {
        let auth_end = u[i + 3..].find('/').map(|e| i + 3 + e).unwrap_or(u.len());
        let auth = &u[i + 3..auth_end];
        if let (Some(colon), Some(at)) = (auth.find(':'), auth.find('@')) {
            if colon < at {
                return format!("{}{}{}", &u[..i + 3], &auth[..colon], &u[i + 3 + at..]);
            }
        }
    }
    u.to_string()
}

fn escape_control_chars(v: &str) -> String {
    v.chars()
        .map(|c| {
            if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) {
                format!("\\x{:02x}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

fn suggested_server_url(url: &str) -> String {
    let u = url.trim();
    if u.starts_with("http://") || u.starts_with("https://") {
        let i = u.find("://").unwrap() + 3;
        let end = u[i..].find('/').map(|e| i + e).unwrap_or(u.len());
        let auth = &u[i..end];
        let hostport = auth.rsplit('@').next().unwrap_or(auth);
        return format!("{}{}", &u[..i], hostport.to_lowercase());
    }
    format!(
        "https://{}",
        remote_host(u).unwrap_or_else(|| "<your-server>".into())
    )
}

/// `to` relative to `from` (both absolute), `/`-joined by the platform.
fn relative(from: &Path, to: &Path) -> PathBuf {
    let f: Vec<Component> = from.components().collect();
    let t: Vec<Component> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..f.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c.as_os_str());
    }
    out
}

fn real(p: &Path) -> PathBuf {
    crate::platform::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn render_agents_section(scope: &str, repo: &str, branch: &str) -> String {
    AGENTS_SECTION_RAW
        .replace("{{scope}}", scope)
        .replace("{{repo}}", repo)
        .replace("{{branch-sh}}", &shell_quote(branch))
        .replace("{{branch}}", branch)
}

fn starts_block(line: &str) -> bool {
    let l = line.trim_start();
    let heading = l.starts_with('#') && {
        let n = l.chars().take_while(|c| *c == '#').count();
        n <= 6 && l[n..].chars().next().is_none_or(char::is_whitespace)
    };
    let bullet =
        l.starts_with(['-', '*', '+']) && l[1..].chars().next().is_none_or(char::is_whitespace);
    let numbered = {
        let n = l.chars().take_while(|c| c.is_ascii_digit()).count();
        n > 0
            && l[n..].starts_with(['.', ')'])
            && l[n + 1..].chars().next().is_none_or(char::is_whitespace)
    };
    heading
        || bullet
        || numbered
        || ["---", "```", "~~~", "<!--", "|", ">"]
            .iter()
            .any(|p| l.starts_with(p))
}

fn is_title(line: &str) -> bool {
    let spaces = line.chars().take_while(|c| *c == ' ').count();
    spaces <= 3
        && line[spaces..].starts_with('#')
        && line[spaces + 1..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace)
}

fn insert_agents_section(existing: &str, section: &str) -> String {
    let lines: Vec<&str> = existing.split('\n').collect();
    let mut at = 0;
    if lines.first().map(|l| l.trim()) == Some("---") {
        if let Some(end) = lines
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, l)| l.trim() == "---" || l.trim() == "...")
            .map(|(i, _)| i)
        {
            at = end + 1;
        }
    }
    let mut next = at;
    while next < lines.len() && lines[next].trim().is_empty() {
        next += 1;
    }
    if next < lines.len() && is_title(lines[next]) {
        next += 1;
        while next < lines.len() && lines[next].trim().is_empty() {
            next += 1;
        }
        if next < lines.len() && !starts_block(lines[next]) {
            next += 1;
            while next < lines.len() && !lines[next].trim().is_empty() && !starts_block(lines[next])
            {
                next += 1;
            }
        }
        at = next;
    }
    let before = lines[..at].join("\n").trim_end().to_string();
    let after = lines[at..].join("\n").trim().to_string();
    let mut parts: Vec<String> = vec![before, section.trim().to_string()];
    if !after.is_empty() {
        parts.push("---".into());
        parts.push(after);
    }
    format!(
        "{}\n",
        parts
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    )
}

fn scaffold_agents_md(
    ws_root: &Path,
    scope: &str,
    repo: &str,
    branch: &str,
) -> Result<(Status, Option<String>)> {
    let abs = ws_root.join(AGENTS_REL);
    let section = render_agents_section(scope, repo, branch);
    if !abs.exists() {
        std::fs::write(
            &abs,
            format!("# Agent instructions\n\n{}\n", section.trim()),
        )?;
        return Ok((Status::Written, None));
    }
    let existing = std::fs::read_to_string(&abs)?;
    if existing.contains(AGENTS_SECTION_START) {
        if repo != UNKNOWN_REPO {
            if let Some(start) = existing.find(AGENTS_SECTION_START) {
                if let Some(end) = existing[start..]
                    .find(AGENTS_SECTION_END)
                    .map(|e| start + e)
                {
                    let sec = &existing[start..end];
                    if sec.contains(UNKNOWN_REPO) {
                        let filled = format!(
                            "{}{}{}",
                            &existing[..start],
                            sec.replace(UNKNOWN_REPO, repo),
                            &existing[end..]
                        );
                        std::fs::write(&abs, filled)?;
                        return Ok((
                            Status::Updated,
                            Some("filled in the repository in the sync rules".into()),
                        ));
                    }
                }
            }
        }
        return Ok((Status::Skipped, None));
    }
    std::fs::write(&abs, insert_agents_section(&existing, &section))?;
    Ok((Status::Updated, None))
}

fn file_note(f: &FileOutcome) -> String {
    if let Some(n) = &f.note {
        return n.clone();
    }
    match f.status {
        Status::Written => match f.relative {
            SYNC_REL => "syncs lanes and branches: on export, on push, and every 30 minutes".into(),
            RELEASE_REL => "releases the scope when a pull request merges".into(),
            _ => "tells coding agents how the sync works in this repository".into(),
        },
        Status::Updated => "added the sync rules at the top".into(),
        Status::Skipped if f.relative == AGENTS_REL => {
            "already has the sync rules, left unchanged".into()
        }
        Status::Skipped => "already exists, left unchanged".into(),
    }
}

/// The run: scaffold, then the report.
pub fn init(ws: &Workspace) -> Result<String> {
    let cwd = real(&std::env::current_dir()?);
    let g = Git::new(&ws.root);
    let origin = g
        .run(&["remote", "get-url", "origin"])
        .ok()
        .filter(|o| o.ok)
        .map(|o| o.stdout.trim().to_string())
        .filter(|s| !s.is_empty());
    let detected = g.detect_default_branch();
    let current = g
        .current_branch()
        .filter(|b| super::config::validate_branch_name(b).is_none());
    let default_branch = detected
        .clone()
        .unwrap_or_else(|| match current.as_deref() {
            Some(b @ ("main" | "master")) => b.to_string(),
            _ => "main".into(),
        });
    let repo_root = g
        .run(&["rev-parse", "--show-toplevel"])
        .ok()
        .filter(|o| o.ok)
        .map(|o| PathBuf::from(o.stdout.trim()))
        .filter(|p| !p.as_os_str().is_empty());
    let scaffold_root = real(repo_root.as_deref().unwrap_or(&ws.root));
    if repo_root.is_none() {
        super::warn(&format!(
            "could not resolve the git repository root (\"git rev-parse --show-toplevel\" failed — is this a git repository?). Writing the workflow files under the workspace instead: {}. If that is not the repository root, GitHub will not discover them — move .github/workflows there by hand.",
            scaffold_root.display()
        ));
    }
    let ws_root = real(&ws.root);
    let ws_dir = relative(&scaffold_root, &ws_root)
        .to_string_lossy()
        .replace('\\', "/");
    let ws_dir = (!ws_dir.is_empty() && !ws_dir.starts_with("..")).then_some(ws_dir);
    let display = |abs: &Path| -> String {
        let r = relative(&cwd, abs);
        if r.as_os_str().is_empty() {
            abs.display().to_string()
        } else {
            // (repository paths with '/' on Windows too: as git prints them, and pasted into its commands)
            r.to_string_lossy().replace('\\', "/")
        }
    };

    let mut files: Vec<FileOutcome> = Vec::new();
    for (rel, raw, marker) in [
        (SYNC_REL, BIT_SYNC_WORKFLOW_RAW, SYNC_MARKER),
        (RELEASE_REL, BIT_RELEASE_WORKFLOW_RAW, RELEASE_MARKER),
    ] {
        let (relative, status) = write_if_absent(
            &scaffold_root,
            rel,
            &render_workflow(raw, marker, &default_branch, ws_dir.as_deref()),
        )?;
        files.push(FileOutcome {
            relative,
            status,
            note: None,
            display: display(&scaffold_root.join(rel)),
        });
    }

    // the sync block in workspace.jsonc
    let jsonc = ws_root.join("workspace.jsonc");
    let src = std::fs::read_to_string(&jsonc)?;
    let parsed = crate::workspace::jsonc::parse(&src)?;
    let config_added = parsed["teambit.git/ci"].get("sync").is_none();
    if config_added {
        std::fs::write(
            &jsonc,
            crate::workspace::jsonc::set_value_pretty(
                &src,
                &["teambit.git/ci", "sync"],
                &json!({}),
            )?,
        )?;
    }

    let owner_repo = derive_owner_repo(origin.as_deref());
    let scope = ws.default_scope()?;
    let scope_display = scope.clone().unwrap_or_else(|| "<scope>".into());
    let repo_value = owner_repo
        .as_ref()
        .map(|o| {
            if o.host == "github.com" {
                format!("{}/{}", o.owner, o.repo)
            } else {
                format!("{}/{}/{}", o.host, o.owner, o.repo)
            }
        })
        .unwrap_or_else(|| UNKNOWN_REPO.into());
    let (agents_status, agents_note) = scaffold_agents_md(
        &ws_root,
        scope.as_deref().unwrap_or("<owner>.<scope>"),
        &repo_value,
        &default_branch,
    )?;
    files.push(FileOutcome {
        relative: AGENTS_REL,
        status: agents_status,
        note: agents_note,
        display: display(&ws_root.join(AGENTS_REL)),
    });

    let repo_has_commits = g.rev("HEAD").is_some();
    let mut to_stage: Vec<String> = Vec::new();
    let mut ignored: Vec<String> = Vec::new();
    let handled: Vec<PathBuf> = vec![
        scaffold_root.join(SYNC_REL),
        scaffold_root.join(RELEASE_REL),
        jsonc.clone(),
        ws_root.join(AGENTS_REL),
    ];
    if repo_root.is_some() {
        for abs in &handled {
            let a = abs.to_string_lossy().to_string();
            let is_ignored = g
                .run(&["check-ignore", "--", &a])
                .is_ok_and(|o| !o.stdout.trim().is_empty());
            if is_ignored {
                ignored.push(display(abs));
                continue;
            }
            if !repo_has_commits {
                continue;
            }
            // changed against HEAD (git diff: content normalized, so a file core.autocrlf only re-ends isn't), or
            // never committed
            let differs = |args: &[&str]| {
                g.run(args)
                    .map(|o| !o.ok || !o.stdout.trim().is_empty())
                    .unwrap_or(true)
            };
            let changed = differs(&["diff", "--name-only", "HEAD", "--", &a])
                || differs(&["ls-files", "--others", "--", &a]);
            if changed {
                to_stage.push(display(abs));
            }
        }
    }
    let repo_root_from_cwd = {
        let r = relative(&cwd, &scaffold_root)
            .to_string_lossy()
            .replace('\\', "/");
        if r.is_empty() {
            ".".to_string()
        } else {
            r
        }
    };
    Ok(render_report(&Report {
        scope: scope_display,
        owner_repo,
        origin,
        default_branch,
        guessed: detected.is_none(),
        repo_root_from_cwd,
        repo_has_commits,
        in_git_repo: repo_root.is_some(),
        files,
        config_display: display(&jsonc),
        config_added,
        to_stage: repo_root.is_some().then_some(to_stage),
        ignored,
    }))
}

struct Report {
    scope: String,
    owner_repo: Option<OwnerRepo>,
    origin: Option<String>,
    default_branch: String,
    guessed: bool,
    repo_root_from_cwd: String,
    repo_has_commits: bool,
    in_git_repo: bool,
    files: Vec<FileOutcome>,
    config_display: String,
    config_added: bool,
    to_stage: Option<Vec<String>>,
    ignored: Vec<String>,
}

fn render_report(r: &Report) -> String {
    let scope = &r.scope;
    let db = &r.default_branch;
    let redacted = if r.owner_repo.is_none() {
        r.origin.as_deref().map(redact_remote_url)
    } else {
        None
    };
    let unrecognized = redacted.as_deref().map(escape_control_chars);
    let server_host = match (&redacted, &unrecognized) {
        (Some(red), Some(un)) if red == un && !is_local_path_remote(red) => remote_host(red),
        _ => None,
    };
    let target = match (&r.owner_repo, &unrecognized) {
        (Some(o), _) if o.host == "github.com" => format!("{}/{}", o.owner, o.repo),
        (Some(o), _) => format!("{}/{}/{}", o.host, o.owner, o.repo),
        (None, Some(u)) => format!("origin {u}"),
        (None, None) => "no GitHub remote yet".into(),
    };
    let mut header = vec![format!(
        "✔ Scaffolded bit ci sync for {scope}, mirrored to {target} (default branch: {db})"
    )];
    if r.guessed {
        let why = if r.origin.is_some() {
            "the remote didn't name its default branch"
        } else {
            "no remote names the default branch"
        };
        header.push(format!(
            "⚠ {why}, so the workflows and AGENTS.md use \"{db}\". If that's wrong,\n  edit the branch filters in both workflow files and the branch in the AGENTS.md sync section."
        ));
    }
    if let (Some(_), Some(un)) = (&server_host, &unrecognized) {
        header.push(
            "⚠ origin isn't a GitHub remote bit recognizes. For GitHub Enterprise Server, run:"
                .into(),
        );
        header.push(format!(
            "  GITHUB_SERVER_URL={} bit ci sync --init",
            shell_quote(&suggested_server_url(un))
        ));
    }

    let width = r
        .files
        .iter()
        .map(|f| f.display.len())
        .chain([r.config_display.len()])
        .max()
        .unwrap_or(0)
        + 2;
    let item = |path: &str, note: &str| format!("   • {path:<width$}{note}");
    let mut files: Vec<String> = r
        .files
        .iter()
        .map(|f| item(&f.display, &file_note(f)))
        .collect();
    files.push(item(
        &r.config_display,
        if r.config_added {
            "added \"teambit.git/ci\": { \"sync\": {} }"
        } else {
            "already configures sync, left unchanged"
        },
    ));

    let step = |n: usize, title: &str, who: &str, body: Vec<String>| {
        let mut lines = vec![format!("{n}. {title} ({who})")];
        lines.extend(body.into_iter().map(|l| format!("   {l}")));
        lines.join("\n")
    };
    let first_commit = !r.repo_has_commits;
    let to_stage: Vec<String> = if first_commit {
        Vec::new()
    } else {
        r.to_stage.clone().unwrap_or_else(|| {
            r.files
                .iter()
                .map(|f| f.display.clone())
                .chain([r.config_display.clone()])
                .collect()
        })
    };
    let quoted = |paths: &[String]| {
        paths
            .iter()
            .map(|p| shell_quote(p))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut stage: Vec<String> = Vec::new();
    if first_commit {
        stage.push(if r.repo_root_from_cwd == "." {
            "git add -A".into()
        } else {
            "git add -A :/".into()
        });
    }
    if !to_stage.is_empty() {
        stage.push(format!("git add -- {}", quoted(&to_stage)));
    }
    if !r.ignored.is_empty() {
        stage.push(format!("git add -f -- {}", quoted(&r.ignored)));
        stage.push(".gitignore matches these; -f adds them anyway".into());
    }
    let git_init = format!(
        "git init -b {}{}",
        shell_quote(db),
        if r.repo_root_from_cwd == "." {
            String::new()
        } else {
            format!(" {}", shell_quote(&r.repo_root_from_cwd))
        }
    );
    let to_commit: Vec<String> = to_stage.iter().chain(&r.ignored).cloned().collect();
    let nothing_to_commit = !first_commit && to_commit.is_empty();
    let commit_message = format!("git commit -m {}", shell_quote(&format!("Mirror {scope}")));
    let mut commit: Vec<String> = Vec::new();
    if !r.in_git_repo {
        commit.push(git_init);
    }
    commit.extend(stage);
    if nothing_to_commit {
        commit.push("nothing to commit: these files are already committed".into());
    } else if first_commit {
        commit.push(commit_message);
    } else {
        commit.push(format!("{commit_message} -- \\"));
        commit.push(format!("  {}", quoted(&to_commit)));
    }

    let mut steps: Vec<String> = Vec::new();
    match &r.owner_repo {
        None => {
            if unrecognized.is_some() {
                let mut body = commit.clone();
                body.push("git push -u origin HEAD".into());
                steps.push(step(1, "Push it", "you", body));
            } else {
                let mut body = commit.clone();
                body.push(format!(
                    "gh repo create --private --source {} --remote origin --push",
                    shell_quote(&r.repo_root_from_cwd)
                ));
                body.push("names the repository after its root folder; add OWNER/NAME after \"create\" to choose".into());
                steps.push(step(1, "Create the repository and push it", "you", body));
            }
            steps.push(step(
                2,
                "Run bit ci sync --init again",
                "you",
                vec!["Once origin is a GitHub remote bit recognizes, it prints the secret, permission and webhook".into(), "steps for your repository as commands.".into()],
            ));
        }
        Some(o) => {
            let on_com = o.host == "github.com";
            let repo = format!("{}/{}", o.owner, o.repo);
            let gh_repo = shell_quote(&if on_com {
                repo.clone()
            } else {
                format!("{}/{repo}", o.host)
            });
            let gh_api = if on_com {
                "gh api".to_string()
            } else {
                format!("gh api --hostname {}", shell_quote(&o.host))
            };
            let mut body = commit.clone();
            body.push("git push -u origin HEAD".into());
            steps.push(step(1, "Push it", "you", body));
            steps.push(step(
                2,
                "Let the workflows publish to bit.cloud and open pull requests",
                "repository admin",
                vec![
                    format!("gh secret set BIT_CONFIG_ACCESS_TOKEN -R {gh_repo}"),
                    format!("a bit.cloud access token with Write permission on {scope}. If your organization"),
                    "requires change requests, exempt the token's account: it is the one that merges lanes.".into(),
                    format!("{gh_api} -X PUT {} \\", shell_quote(&format!("repos/{repo}/actions/permissions/workflow"))),
                    "  -f default_workflow_permissions=write -F can_approve_pull_request_reviews=true".into(),
                    "turns on \"Read and write permissions\" and \"Allow GitHub Actions to create and approve pull requests\".".into(),
                    "If they are greyed out in the settings, an organization owner must allow them first.".into(),
                    format!("gh secret set BIT_SYNC_GH_TOKEN -R {gh_repo}"),
                    "optional: a GitHub token, so the pushes the sync makes start your other workflows (CI checks)".into(),
                ],
            ));
            {
                // (github.com too: the repository's dispatch API, no relay service in between)
                let api = github_api_url(&o.host);
                let dispatch = format!(
                    "{}/repos/{repo}/dispatches",
                    api.as_deref().unwrap_or("<GitHub API URL>")
                );
                let mut body = vec![
                    format!("On bit.cloud, add an \"Export succeeded\" webhook to {scope}:"),
                    format!("  URL      {dispatch}"),
                ];
                if let Err(e) = &api {
                    body.push(format!("  ({e})"));
                }
                body.extend([
                    "  Headers  Authorization: Bearer <token with access to this repository>"
                        .to_string(),
                    "           Accept: application/vnd.github+json".to_string(),
                    format!("  Payload  {WEBHOOK_PAYLOAD_TEMPLATE}"),
                    "Create it fresh: editing a bit.cloud webhook drops its custom headers."
                        .to_string(),
                ]);
                steps.push(step(3, "Make Bit -> Git instant", "optional", body));
            }
        }
    }
    let footer = if r.owner_repo.is_some() {
        format!("After step 2 the sync runs on pushes to feature branches and every 30 minutes; step 3 adds instant Bit -> Git.\nGuide: {SETUP_GUIDE_URL}")
    } else {
        format!("Guide: {SETUP_GUIDE_URL}")
    };
    [
        header.join("\n"),
        files.join("\n"),
        format!(
            "Next: {} steps to go live\n\n{}",
            steps.len(),
            steps.join("\n\n")
        ),
        footer,
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflows_and_quoting() {
        let y = render_workflow(
            BIT_SYNC_WORKFLOW_RAW,
            SYNC_MARKER,
            "trunk",
            Some("packages/app"),
        );
        assert!(y.contains("branches-ignore: ['trunk', 'bit-sync/**']"));
        assert!(y.contains("ws-dir: 'packages/app'"));
        assert!(y.contains("main-sync-branch: bit-sync/main"));
        assert_eq!(shell_quote("Mirror my-scope"), "'Mirror my-scope'");
        assert_eq!(shell_quote("a/b.yml"), "a/b.yml");
        assert!(is_local_path_remote("/tmp/origin.git"));
        assert!(!is_local_path_remote("git@github.com:acme/shop.git"));
        assert_eq!(
            redact_remote_url("https://user:tok@github.com/a/b"),
            "https://github.com/a/b"
        );
        let o = derive_owner_repo(Some("https://github.com/acme/shop.git")).unwrap();
        assert_eq!((o.owner.as_str(), o.repo.as_str()), ("acme", "shop"));
        let o = derive_owner_repo(Some("git@github.com:acme/shop.git")).unwrap();
        assert_eq!(o.repo, "shop");
    }
}
