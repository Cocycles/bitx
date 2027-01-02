//! `bitx ci init`: the CI setup that runs `bitx ci run --wait` at the git repository's root - a GitHub Actions workflow
//! (`.github/workflows/bit.yml`), a GitLab pipeline (`.gitlab-ci.yml`), an Azure Pipelines one (`azure-pipelines.yml`)
//! or a Bitbucket one (`bitbucket-pipelines.yml`) - then the steps only a person can do (the secrets, the token's
//! permissions, the required status).
//!
//! The provider is `--github`, `--gitlab`, `--azure` or `--bitbucket`, else detected: the file holding bitx's block,
//! else the one provider with Bit CI, else the CI file already there (an existing setup is updated, never duplicated
//! on another provider), else the origin remote's host. When neither settles it (no remote, a custom host, several
//! providers' files) it is asked on a terminal, and is an error naming the flags otherwise - never a silent guess.
//!
//! bitx writes only its managed block (`managed.rs`): GitHub's `bit.yml` is bitx's own file, one block; in a GitLab,
//! Azure or Bitbucket pipeline the block (blocks, for Bitbucket) goes into the existing file at text level, where its
//! structure says (`insert.rs`), everything else byte-identical. A new pipeline file starts with the template's
//! preamble, the pipeline's own settings. A rerun upgrades a block bitx wrote and nobody touched, and keeps one edited
//! by hand (shown as a diff; `--force` replaces it). `--dry-run` writes nothing and shows the diffs; `--check` writes
//! nothing and fails when the block is missing, outdated, or another Bit CI exports too.
//!
//! Existing Bit CI anywhere (`scan.rs`: legacy `bit-tasks` workflows, `bit ci` steps, another provider's block) would
//! export alongside: it is reported, and replaced on `--migrate` (or a yes on a terminal), kept on `--keep-existing`
//! with a warning, and an error otherwise.
//!
//! Component issues the workspace already has that would fail every run from the first (a dependency cycle, relative
//! imports between components: `CODE_ISSUES`) are listed, and added to workspace.jsonc's `ignoreIssues` on
//! `--ignore-existing-issues` or a yes on a terminal - said with what was added, never silently.
//!
//! Like `bitx ci sync --init` (bit_core::ci_sync::init) the templates are files (`templates/`, in `#@ part` sections)
//! with the repository's default branch and the workspace's directory filled in.

use std::path::{Path, PathBuf};
use bit_core::program::BIT;

use anyhow::{anyhow, bail, Result};

use super::*;

mod insert;
mod managed;
mod outline;
mod scan;

use managed::TEMPLATE_VERSION;
use scan::{Edit, Finding, Kind};

const GITHUB_TEMPLATE: &str = include_str!("templates/bit.yml");
const GITLAB_TEMPLATE: &str = include_str!("templates/gitlab-ci.yml");
const AZURE_TEMPLATE: &str = include_str!("templates/azure-pipelines.yml");
const BITBUCKET_TEMPLATE: &str = include_str!("templates/bitbucket-pipelines.yml");

/// A CI provider `bitx ci init` writes for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    GitHub,
    GitLab,
    Azure,
    Bitbucket,
}

impl Provider {
    const ALL: [Provider; 4] = [Provider::GitHub, Provider::GitLab, Provider::Azure, Provider::Bitbucket];

    fn label(self) -> &'static str {
        match self {
            Provider::GitHub => "GitHub Actions",
            Provider::GitLab => "GitLab CI",
            Provider::Azure => "Azure Pipelines",
            Provider::Bitbucket => "Bitbucket Pipelines",
        }
    }

    fn flag(self) -> &'static str {
        match self {
            Provider::GitHub => "--github",
            Provider::GitLab => "--gitlab",
            Provider::Azure => "--azure",
            Provider::Bitbucket => "--bitbucket",
        }
    }

    /// The file's path from the repository root.
    fn rel(self) -> &'static str {
        match self {
            Provider::GitHub => ".github/workflows/bit.yml",
            Provider::GitLab => ".gitlab-ci.yml",
            Provider::Azure => "azure-pipelines.yml",
            Provider::Bitbucket => "bitbucket-pipelines.yml",
        }
    }

    fn template(self) -> &'static str {
        match self {
            Provider::GitHub => GITHUB_TEMPLATE,
            Provider::GitLab => GITLAB_TEMPLATE,
            Provider::Azure => AZURE_TEMPLATE,
            Provider::Bitbucket => BITBUCKET_TEMPLATE,
        }
    }
}

pub struct InitOptions {
    /// the provider's flag (None: detected)
    pub provider: Option<Provider>,
    /// replace a block edited by hand, overwrite a `bit.yml` bitx didn't write
    pub force: bool,
    pub dry_run: bool,
    /// write nothing; fail when the Bit CI is missing, outdated or duplicated
    pub check: bool,
    /// replace existing Bit CI with bitx's block
    pub migrate: bool,
    /// add bitx's block alongside existing Bit CI
    pub keep_existing: bool,
    /// `--release-mode`: how merges release (None: as the existing block says, else on merge - the release pull request
    /// is opted into)
    pub release_mode: Option<super::ReleaseMode>,
    /// `--ignore-existing-issues`: add the components' existing issues that would fail every CI run to workspace.jsonc's
    /// `ignoreIssues` without asking
    pub ignore_existing_issues: bool,
}

/// What detection settled: the provider and why, or why it couldn't.
#[derive(Debug, PartialEq)]
enum Detection {
    Certain(Provider, String),
    Unsure(String),
}

/// The provider from the CI files already in the repository, else from the origin remote's URL.
fn detect(repo_root: &Path, origin: Option<&str>) -> Detection {
    let mut found: Vec<(Provider, String)> = Vec::new();
    let workflows = std::fs::read_dir(repo_root.join(".github/workflows")).into_iter().flatten().flatten().any(|e| e.path().extension().is_some_and(|x| x == "yml" || x == "yaml"));
    if workflows {
        found.push((Provider::GitHub, ".github/workflows/".into()));
    }
    for p in [Provider::GitLab, Provider::Azure, Provider::Bitbucket] {
        if repo_root.join(p.rel()).is_file() {
            found.push((p, p.rel().into()));
        }
    }
    match found.len() {
        1 => return Detection::Certain(found[0].0, format!("{} exists", found[0].1)),
        n if n > 1 => return Detection::Unsure(format!("the repository has CI files of several providers ({})", found.iter().map(|(_, f)| f.as_str()).collect::<Vec<_>>().join(", "))),
        _ => {}
    }
    let Some(url) = origin.filter(|u| !u.trim().is_empty()) else { return Detection::Unsure("the repository has no origin remote".into()) };
    let Some((host, repo)) = remote_host(url) else { return Detection::Unsure(format!("the origin remote {url} isn't a git host's URL")) };
    let provider = match host.as_str() {
        "github.com" => Some(Provider::GitHub),
        "gitlab.com" => Some(Provider::GitLab),
        "bitbucket.org" => Some(Provider::Bitbucket),
        "dev.azure.com" | "ssh.dev.azure.com" | "vs-ssh.visualstudio.com" => Some(Provider::Azure),
        h if h.ends_with(".visualstudio.com") => Some(Provider::Azure),
        h if h.split(['.', '-']).any(|l| l == "github") => Some(Provider::GitHub),
        h if h.split(['.', '-']).any(|l| l == "gitlab") => Some(Provider::GitLab),
        _ => None,
    };
    match provider {
        Some(p) => Detection::Certain(p, format!("origin {host}/{repo}")),
        None => Detection::Unsure(format!("the origin remote's host {host} isn't one bitx knows")),
    }
}

/// A git remote URL's host and path (`https://[user@]host[:port]/path[.git]`, `ssh://…`, scp-like `git@host:path`);
/// None for a local path or a `file://` remote. Any depth of path: GitLab's subgroups, Azure's `org/project/_git/repo`.
fn remote_host(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((scheme, rest)) if matches!(scheme, "https" | "http" | "ssh" | "git" | "git+ssh" | "ssh+git") => rest.split_once('/').unwrap_or((rest, "")),
        Some(_) => return None,
        None => url.split_once(':')?,
    };
    let host = authority.rsplit('@').next()?.split(':').next()?.to_ascii_lowercase();
    if host.is_empty() || host.contains(['/', '\\']) || !host.contains('.') {
        return None;
    }
    let path = path.trim_matches('/');
    Some((host, path.strip_suffix(".git").unwrap_or(path).to_string()))
}

/// The provider asked for on a terminal: a numbered choice read from `input`.
fn ask(input: &mut dyn std::io::BufRead, why: &str) -> Result<Provider> {
    println!(" {} which CI provider? ({why})", Style::detect().yellow("?"));
    for (i, p) in Provider::ALL.iter().enumerate() {
        println!("   {}. {}", i + 1, p.label());
    }
    for _ in 0..3 {
        print!("   choose 1-{}: ", Provider::ALL.len());
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            break;
        }
        if let Some(p) = line.trim().parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|i| Provider::ALL.get(i)) {
            return Ok(*p);
        }
    }
    bail!("no CI provider chosen: pass {}", flags())
}

fn flags() -> String {
    Provider::ALL.iter().map(|p| p.flag()).collect::<Vec<_>>().join(", ")
}

/// The flag's provider, else the detected one (said so), else asked on a terminal, else an error.
fn choose(st: &Style, explicit: Option<Provider>, detection: Detection, interactive: bool, input: &mut dyn std::io::BufRead) -> Result<Provider> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    match detection {
        Detection::Certain(p, why) => {
            println!(" {} detected {} ({why})", st.cyan("◆"), p.label());
            Ok(p)
        }
        Detection::Unsure(why) if interactive => ask(input, &why),
        Detection::Unsure(why) => bail!("{BIT} ci init can't tell the CI provider: {why}.\npass one of {}", flags()),
    }
}

/// What the file is rendered from.
struct Context {
    default_branch: String,
    /// the default branch wasn't found (no remote names it): a guess
    guessed: bool,
    /// the workspace's directory from the repository root (None: the root)
    ws_dir: Option<String>,
    /// the bit.cloud token's environment variable and the secret it comes from: BIT_CLOUD_TOKEN for a new setup;
    /// the names an existing setup already uses (bitx's block, a migrated Bit CI), so its secret keeps working
    token: TokenNames,
    /// the GitHub repository (`owner/name`) of the origin remote, for `gh secret set -R`
    github_repo: Option<String>,
    /// its merges release through a release pull request (`--release-mode pr`): asked for with `ci init --release-mode
    /// pr`, or already in the CI file bitx wrote - never by default
    release_pr: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct TokenNames {
    env: String,
    secret: String,
}

impl Default for TokenNames {
    fn default() -> Self {
        Self { env: bit_core::global_config::TOKEN_ENV.into(), secret: bit_core::global_config::TOKEN_ENV.into() }
    }
}

/// The token names a CI file already uses: the first `BIT_CLOUD_TOKEN:` / `BIT_CONFIG_USER_TOKEN:` env line naming a
/// secret (`${{ secrets.X }}`, Azure's `$(X)`); None when no line does.
fn token_names_in(text: &str) -> Option<TokenNames> {
    text.lines().find_map(|l| {
        let l = l.trim();
        let (env, value) = [bit_core::global_config::TOKEN_ENV, bit_core::global_config::LEGACY_TOKEN_ENV].iter().find_map(|e| l.strip_prefix(&format!("{e}:")).map(|v| (*e, v.trim())))?;
        let rest = match value.split_once("secrets.") {
            Some((_, r)) => r,
            None => value.strip_prefix("$(")?,
        };
        let secret: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        (!secret.is_empty()).then(|| TokenNames { env: env.into(), secret })
    })
}

/// The provider of the file holding bitx's block, else of the one provider with Bit CI (legacy steps): that setup is
/// the one to update or migrate.
fn existing_setup(files: &[scan::CiFile]) -> Result<Option<Detection>> {
    let found = scan::findings(files, "")?;
    for kind in [Kind::Managed, Kind::Legacy] {
        let mut providers: Vec<(Provider, &str)> = Vec::new();
        for f in found.iter().filter(|f| f.kind == kind) {
            let p = files.iter().find(|x| x.rel == f.rel).map(|x| x.provider).unwrap_or(Provider::GitHub);
            if !providers.iter().any(|(q, _)| *q == p) {
                providers.push((p, &f.rel));
            }
        }
        if let [(p, rel)] = providers[..] {
            let why = if kind == Kind::Managed { format!("bitx's block in {rel}") } else { format!("Bit CI in {rel}") };
            return Ok(Some(Detection::Certain(p, why)));
        }
    }
    Ok(None)
}

pub fn init(opts: InitOptions) -> Result<()> {
    let st = Style::detect();
    let ws = ws()?;
    let git = bit_core::ci_sync::git::Git::new(&ws.root);
    let repo_root = git.run(&["rev-parse", "--show-toplevel"]).ok().filter(|o| o.ok).map(|o| PathBuf::from(o.stdout.trim())).filter(|p| !p.as_os_str().is_empty());
    let Some(repo_root) = repo_root else {
        bail!("{BIT} ci init writes the CI file at the git repository's root, and {} isn't in a git repository: run `git init` first", ws.root.display());
    };
    let origin = git.run(&["remote", "get-url", "origin"]).ok().filter(|o| o.ok).map(|o| o.stdout.trim().to_string());
    let interactive = std::io::IsTerminal::is_terminal(&std::io::stdin()) && !ci_mode() && !opts.dry_run && !opts.check;
    let files = scan::ci_files(&repo_root);
    let detection = match existing_setup(&files)? {
        Some(d) => d,
        None => detect(&repo_root, origin.as_deref()),
    };
    if opts.check && opts.provider.is_none() {
        if let Detection::Unsure(_) = detection {
            return check(&st, None, &scan::findings(&files, "")?);
        }
    }
    let provider = choose(&st, opts.provider, detection, interactive, &mut std::io::stdin().lock())?;
    let detected = git.detect_default_branch();
    let ctx = Context {
        guessed: detected.is_none(),
        default_branch: detected.unwrap_or_else(|| match git.current_branch().as_deref() {
            Some(b @ ("main" | "master")) => b.to_string(),
            _ => "main".into(),
        }),
        ws_dir: workspace_dir(&repo_root, &ws.root),
        // an existing setup's names (this provider's file first, then any Bit CI --migrate replaces): its secret stays
        token: std::fs::read_to_string(repo_root.join(provider.rel())).ok().and_then(|t| token_names_in(&t)).or_else(|| files.iter().filter(|f| f.provider == provider).find_map(|f| token_names_in(&f.text))).unwrap_or_default(),
        github_repo: origin.as_deref().and_then(remote_host).filter(|(h, _)| h == "github.com" || h.split(['.', '-']).any(|l| l == "github")).map(|(_, r)| r).filter(|r| r.matches('/').count() == 1),
        release_pr: false,
    };
    let rel = provider.rel();
    let path = repo_root.join(rel);
    let existing = std::fs::read_to_string(&path).ok();
    // the release pull request is opted into: `--release-mode pr`, or a CI file bitx wrote with it (kept, so `--check`
    // and a re-run don't switch it back); `--release-mode on-merge` takes it out. Default: release on merge, in every
    // workspace
    let ctx = Context {
        release_pr: match opts.release_mode {
            Some(super::ReleaseMode::Pr) if !ws.is_manifest_mode() => {
                bail!("the release pull request (--release-mode pr) needs a manifest-mode workspace (bit.lock); a .bitmap workspace releases on merge")
            }
            Some(mode) => mode == super::ReleaseMode::Pr,
            None => existing.as_deref().is_some_and(asks_release_pr),
        },
        ..ctx
    };
    let label = if opts.check { bit_core::cmds!("{BIT} ci init --check") } else { bit_core::cmds!("{BIT} ci init") };
    println!(" {} {}  {}", st.bold(label), st.dim("·"), st.dim(&format!("{} · default branch {}{}", rel, ctx.default_branch, ctx.ws_dir.as_deref().map(|d| format!(" · workspace {d}")).unwrap_or_default())));
    if ctx.guessed {
        println!(" {} no remote names the default branch: the file says \"{}\" - edit it if that's wrong", st.yellow("⚠"), ctx.default_branch);
    }
    // the scope CI names its lanes in, when workspace.jsonc doesn't set it (or its components are in several scopes)
    match ws.work_scope() {
        Ok(Some(s)) => {
            if let Some(note) = s.note() {
                println!(" {} {note}", st.yellow("⚠"));
            }
        }
        Ok(None) => {}
        Err(e) => println!(" {} {e:#}", st.yellow("⚠")),
    }
    let found = scan::findings(&files, rel)?;
    if opts.check {
        let composed = compose(provider, existing.as_deref(), &ctx, true);
        return check(&st, Some((rel, existing.as_deref(), composed.map(|c| c.text))), &found);
    }
    let migration = if found.is_empty() { None } else { second_exporters(&st, &opts, &files, &found, rel, interactive, &mut std::io::stdin().lock())? };
    let edits = migration.as_ref().map(|m| &m.edits[..]).unwrap_or_default();
    let base = match edits.iter().find(|(r, _)| r == rel) {
        Some((_, Edit::Rewrite(t))) => Some(t.as_str()),
        _ => existing.as_deref(),
    };
    let unmanaged_bit_yml = provider == Provider::GitHub && base.is_some_and(|t| !t.trim().is_empty() && !t.lines().any(managed::is_start));
    if unmanaged_bit_yml && !opts.force && !opts.dry_run {
        bail!("{rel} already exists and differs from what {BIT} ci init writes: see the changes with --dry-run, overwrite it with --force");
    }
    let composed = compose(provider, base, &ctx, opts.force || opts.dry_run)?;
    for (r, e) in edits.iter().filter(|(r, _)| r != rel) {
        if let Edit::Rewrite(t) = e {
            valid_yaml(r, t)?;
        }
    }
    valid_yaml(rel, &composed.text)?;
    for w in &composed.warnings {
        println!(" {} {w}", st.yellow("⚠"));
    }
    let changed = existing.as_deref() != Some(composed.text.as_str());
    let edited = composed.blocks.iter().any(|b| b.edited);
    // a block bitx wrote before, with the same secret: the one-time steps (the secret, the required check) were asked
    // for then - a reminder of the secret instead of its steps (whether it's set isn't something bitx can read)
    let set_up = existing.as_deref().is_some_and(|t| t.lines().any(managed::is_start) && t.contains(ctx.token.secret.as_str()));
    let release_switched = existing.as_deref().is_some_and(|t| asks_release_pr(t) != ctx.release_pr);
    // the components' issues that would fail every run from the first: listed, and added to ignoreIssues when asked
    // (not when the hand-edited block stops init below: it writes nothing then)
    let config = if edited && !opts.force && changed { None } else { offer_ignore_issues(&st, &ws, &opts, interactive, ctx.ws_dir.as_deref(), &mut std::io::stdin().lock())? };
    if !changed && edits.iter().all(|(r, _)| r == rel) {
        if edited {
            // (not compared with the template: it's the hand-edited block that's kept, not an up-to-date one)
            println!(" {} {rel}'s bitx ci block was edited by hand: kept as it is, not compared with the current template (--force replaces it)", st.cyan("ℹ"));
        } else {
            println!(" {} {rel} is up to date", st.green("✓"));
        }
        print_steps(&st, &ws, &ctx, provider, Steps { set_up, changed: false, release_switched, config });
        return Ok(());
    }
    if edited && !opts.force && changed {
        println!(" {} the bitx ci block in {rel} was edited by hand since bitx wrote it; the current template would change it:\n", st.yellow("⚠"));
        print_diff(&st, rel, existing.as_deref().unwrap_or_default(), &composed.text);
        if opts.dry_run {
            println!("\n {} dry-run: `--force` would replace it", st.yellow("◌"));
            return Ok(());
        }
        bail!("the bitx ci block in {rel} was edited by hand: kept as it is - replace it with the current template with --force");
    }
    if opts.dry_run {
        for (r, e) in edits.iter().filter(|(r, _)| r != rel) {
            match e {
                Edit::Disable => println!(" {} dry-run: {r} would be renamed to {r}.disabled", st.yellow("◌")),
                Edit::Rewrite(t) => {
                    println!(" {} dry-run: {r} would change:\n", st.yellow("◌"));
                    print_diff(&st, r, files.iter().find(|f| &f.rel == r).map(|f| f.text.as_str()).unwrap_or_default(), t);
                }
            }
        }
        match &existing {
            Some(old) if changed => {
                let what = if unmanaged_bit_yml && !opts.force { "exists, the changes `--force` would make" } else { "would change" };
                println!(" {} dry-run: {rel} {what}:\n", st.yellow("◌"));
                print_diff(&st, rel, old, &composed.text);
            }
            Some(_) => println!(" {} dry-run: {rel} would stay as it is", st.yellow("◌")),
            None => {
                println!(" {} dry-run: {rel} would be written:\n", st.yellow("◌"));
                print!("{}", composed.text);
            }
        }
        return Ok(());
    }
    for (r, e) in edits.iter().filter(|(r, _)| r != rel) {
        let p = repo_root.join(r);
        match e {
            Edit::Disable => {
                std::fs::rename(&p, repo_root.join(format!("{r}.disabled")))?;
                println!(" {} disabled {r} (renamed to {r}.disabled)", st.green("✓"));
            }
            Edit::Rewrite(t) => {
                std::fs::write(&p, t)?;
                println!(" {} migrated {r}", st.green("✓"));
            }
        }
    }
    if changed {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, &composed.text)?;
        let oldest = composed.blocks.iter().map(|b| b.version).min();
        let what = match (&existing, oldest) {
            (None, _) => format!("wrote {rel}"),
            (Some(_), None) if unmanaged_bit_yml => format!("overwrote {rel}"),
            (Some(_), None) if edits.iter().any(|(r, e)| r == rel && *e == Edit::Rewrite(String::new())) => format!("replaced the legacy Bit workflow {rel} with bitx's"),
            (Some(_), None) => format!("added bitx's block to {rel}"),
            (Some(_), Some(_)) if edited => format!("replaced the hand-edited bitx ci block in {rel}"),
            (Some(_), Some(v)) if v < TEMPLATE_VERSION => format!("upgraded the bitx ci block in {rel} (template v{v} → v{TEMPLATE_VERSION})"),
            (Some(_), Some(_)) => format!("updated the bitx ci block in {rel}"),
        };
        println!(" {} {what}", st.green("✓"));
        if let Some(old) = existing.as_deref() {
            println!();
            print_diff(&st, rel, old, &composed.text);
        }
    }
    print_steps(&st, &ws, &ctx, provider, Steps { set_up, changed, release_switched, config });
    Ok(())
}

/// What `print_steps` says: `set_up`, the file had bitx's block with the same secret (the one-time steps are done);
/// `changed`, the file was written (it's to commit); `release_switched`, how merges release changed; `config`,
/// workspace.jsonc's path from the repository root when init added ignoreIssues to it (it's to commit too).
#[derive(Clone)]
struct Steps {
    set_up: bool,
    changed: bool,
    release_switched: bool,
    config: Option<String>,
}

/// The file bitx's blocks make of a provider's file (None: a new file, from the template's preamble).
struct Composed {
    text: String,
    /// the blocks the file had
    blocks: Vec<managed::Block>,
    warnings: Vec<String>,
}

/// `base` with bitx's blocks planned in afresh; `replace_unmanaged`: a GitHub `bit.yml` bitx didn't write is replaced
/// whole (else an error).
fn compose(provider: Provider, base: Option<&str>, ctx: &Context, replace_unmanaged: bool) -> Result<Composed> {
    let preamble = match provider {
        Provider::GitHub => String::new(),
        p => render(part(p.template(), "preamble"), ctx),
    };
    let mut base = base.filter(|t| !t.trim().is_empty()).map(str::to_string).unwrap_or(preamble);
    let blocks = managed::blocks(&base)?;
    if provider == Provider::GitHub && blocks.is_empty() && !base.trim().is_empty() {
        if !replace_unmanaged {
            bail!("{} has no bitx ci block: it isn't bitx's file", provider.rel());
        }
        base.clear();
    }
    let nl = managed::newline(&base);
    let stripped = managed::strip(&base, &blocks);
    let plan = insert::plan(&outline::Outline::new(&stripped.text), &parts(provider, ctx)).map_err(|e| anyhow!("{}: {e}", provider.rel()))?;
    Ok(Composed { text: managed::apply(&stripped, &plan.inserts, nl), blocks, warnings: plan.warnings })
}

/// A template's `#@ <name>` section.
fn part<'a>(template: &'a str, name: &str) -> &'a str {
    let header = format!("#@ {name}");
    let Some(start) = template.lines().position(|l| l == header || l.starts_with(&format!("{header}:"))) else { return "" };
    let mut offset = 0;
    let (mut from, mut to) = (template.len(), template.len());
    for (i, l) in template.split_inclusive('\n').enumerate() {
        if i == start + 1 {
            from = offset;
        }
        if i > start && l.starts_with("#@ ") {
            to = offset;
            break;
        }
        offset += l.len();
    }
    &template[from.min(to)..to]
}

/// A provider's template parts, rendered.
fn parts(provider: Provider, ctx: &Context) -> insert::Parts {
    let t = provider.template();
    let r = |name: &str| render(part(t, name), ctx);
    let mut p = insert::Parts { provider, main: String::new(), extra: String::new(), checkout: String::new(), prepare: String::new(), steps: String::new() };
    match provider {
        Provider::GitHub => p.main = render(t, ctx),
        Provider::GitLab => p.main = r("job"),
        Provider::Azure => {
            (p.main, p.extra, p.checkout, p.prepare, p.steps) = (r("header"), r("job"), r("checkout"), r("prepare"), r("steps"));
        }
        Provider::Bitbucket => (p.main, p.extra) = (r("step"), r("cache")),
    }
    p
}

/// A file bitx is about to write must still be YAML: the edits are text-level, so this is their safety net.
fn valid_yaml(rel: &str, text: &str) -> Result<()> {
    yaml_rust2::YamlLoader::load_from_str(text).map(|_| ()).map_err(|e| anyhow!("{BIT} ci init would leave {rel} invalid YAML ({e}): nothing was written - please report it, with the file"))
}

fn print_findings(st: &Style, found: &[Finding]) {
    for f in found {
        println!("     {}  {}", st.bold(&format!("{}:{}", f.rel, f.line)), st.dim(&f.text));
    }
}

/// Existing Bit CI besides bitx's block: the migration to do, None to keep it, or an error.
fn second_exporters(st: &Style, opts: &InitOptions, files: &[scan::CiFile], found: &[Finding], rel: &str, interactive: bool, input: &mut dyn std::io::BufRead) -> Result<Option<scan::Migration>> {
    println!(" {} existing Bit CI found - it would export alongside bitx ci (duplicate snaps, tags and exports, racing each other):", st.yellow("⚠"));
    print_findings(st, found);
    if opts.keep_existing {
        println!(" {} kept (--keep-existing): both pipelines will export the same components", st.yellow("⚠"));
        return Ok(None);
    }
    let migration = scan::migrate(files, found, rel);
    if opts.migrate {
        let m = migration?;
        for a in &m.actions {
            println!(" {} migrating: {a}", st.cyan("◆"));
        }
        return Ok(Some(m));
    }
    if opts.dry_run {
        println!("   {}", st.dim("rerun with --migrate to see it replaced, or --keep-existing to keep it"));
        return Ok(None);
    }
    let plan = match &migration {
        Ok(m) => m.actions.iter().map(|a| format!("\n  - {a}")).collect::<String>(),
        Err(e) => format!(" (--migrate can't: {e})"),
    };
    if interactive {
        println!(" migrating would{plan}\n  - write bitx's `bitx ci run` block to {rel}");
        if confirm(input, "migrate to bitx ci?")? {
            return migration.map(Some);
        }
        bail!("aborted: nothing written (--keep-existing adds bitx ci alongside the existing Bit CI)");
    }
    bail!(
        "{BIT} ci init found existing Bit CI that would export alongside bitx ci (see above): two pipelines exporting the same components race each other.\n\
         pass one of\n  --migrate        replace it: --migrate would{}\n  --keep-existing  add bitx ci anyway (duplicate exports)\nsee the changes first with --dry-run --migrate",
        plan.replace("\n  - ", "\n                     - ")
    )
}

/// A yes/no question on the terminal; no by default.
fn confirm(input: &mut dyn std::io::BufRead, question: &str) -> Result<bool> {
    print!(" {} {question} [y/N] ", Style::detect().yellow("?"));
    std::io::Write::flush(&mut std::io::stdout())?;
    let mut line = String::new();
    input.read_line(&mut line)?;
    Ok(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// The component issues `ci verify` (and every snap and tag) stops on that are the code's own. A CI runner installs
/// before it checks, so what an install settles (missing packages, an env that isn't loaded) isn't offered, nor what
/// only a local workspace has (a merge's conflicts, untracked files, removed dependencies).
const CODE_ISSUES: [&str; 6] = ["CircularDependencies", "RelativeComponentsAuthored", "ImportNonMainFiles", "SelfReference", "MissingDependenciesOnFs", "UndeclaredDependencies"];

/// The components' issues of [`CODE_ISSUES`]'s kinds, each with the components that have it, in that order (an issue
/// an ignoreIssues already lifts isn't in the report).
fn code_issues(report: &bit_core::status::StatusReport) -> Vec<(&'static str, Vec<String>)> {
    let mut found: Vec<(&'static str, Vec<String>)> = CODE_ISSUES.iter().map(|t| (*t, Vec::new())).collect();
    for c in &report.components {
        for (t, _) in c.issue_list() {
            if let Some((_, ids)) = found.iter_mut().find(|(k, _)| *k == t) {
                ids.push(c.id.to_string());
            }
        }
    }
    found.retain(|(_, ids)| !ids.is_empty());
    found
}

/// Lists the components' existing issues that would fail every CI run from the first and, on
/// `--ignore-existing-issues` or a yes on a terminal, adds them to workspace.jsonc's `teambit.component/issues`
/// `ignoreIssues`, saying what it added. Nothing is ignored without one of them. Some(workspace.jsonc's path from the
/// repository root) when it was written.
fn offer_ignore_issues(st: &Style, ws: &Workspace, opts: &InitOptions, interactive: bool, ws_dir: Option<&str>, input: &mut dyn std::io::BufRead) -> Result<Option<String>> {
    let report = match bit_core::status::status(ws) {
        Ok(r) => r,
        Err(e) => {
            println!(" {} couldn't check the components for issues CI would fail on: {}", st.yellow("⚠"), format!("{e:#}").lines().next().unwrap_or_default());
            return Ok(None);
        }
    };
    let found = code_issues(&report);
    if found.is_empty() {
        return Ok(None);
    }
    println!(" {} components already have issues that fail every CI run (ci verify, snap and tag stop on them):", st.yellow("⚠"));
    for (t, ids) in &found {
        const SHOWN: usize = 5;
        let more = if ids.len() > SHOWN { format!(" and {} more", ids.len() - SHOWN) } else { String::new() };
        let count = format!("{} component{}", ids.len(), if ids.len() == 1 { "" } else { "s" });
        println!("     {}  {}", st.bold(t), st.dim(&format!("{count}: {}{more}", ids.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", "))));
    }
    let names: Vec<&str> = found.iter().map(|(t, _)| *t).collect();
    let quoted = names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", ");
    let entry = format!("\"teambit.component/issues\": {{ \"ignoreIssues\": [{quoted}] }}");
    if opts.dry_run {
        let how = if opts.ignore_existing_issues { "" } else { " with --ignore-existing-issues" };
        println!(" {} dry-run: workspace.jsonc would get{how}: {entry}", st.yellow("◌"));
        return Ok(None);
    }
    let yes = opts.ignore_existing_issues || (interactive && confirm(input, "ignore them in workspace.jsonc, so CI can pass until they're fixed?")?);
    if !yes {
        println!("   {}", st.dim(&format!("CI fails on them until they're fixed. To ignore them meanwhile: {BIT} ci init --ignore-existing-issues (adds {entry} to workspace.jsonc)")));
        return Ok(None);
    }
    let path = ws.root.join(bit_core::workspace::WORKSPACE_JSONC);
    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}\n".to_string(),
        Err(e) => return Err(e.into()),
    };
    let config = bit_core::workspace::jsonc::parse(&src)?;
    let mut list: Vec<String> = config["teambit.component/issues"]["ignoreIssues"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
    for n in &names {
        if !list.iter().any(|l| l == n) {
            list.push(n.to_string());
        }
    }
    let out = bit_core::workspace::jsonc::set_value(&src, &["teambit.component/issues", "ignoreIssues"], &serde_json::json!(list))?;
    std::fs::write(&path, out)?;
    println!(" {} added to workspace.jsonc: {entry}", st.green("✓"));
    println!("   {}", st.dim(&format!("{} no longer fail CI for any component (new ones too): remove them from ignoreIssues once they're fixed", names.join(", "))));
    Ok(Some(ws_dir.map(|d| format!("{d}/workspace.jsonc")).unwrap_or_else(|| "workspace.jsonc".into())))
}

/// `--check`: the target's block (None: no provider settled, so none anywhere) against what bitx would write now,
/// and the second exporters. An error (a non-zero exit) when missing, outdated or duplicated; a hand-edited block
/// is only reported.
fn check(st: &Style, target: Option<(&str, Option<&str>, Result<String>)>, found: &[Finding]) -> Result<()> {
    let mut problems = Vec::new();
    // an older template: it works, but isn't what `ci init` writes now
    let mut outdated = false;
    // a hand-edited block: what it runs isn't compared with the template
    let mut edited = false;
    match target {
        None => problems.push(bit_core::cmds!("missing: no CI file has a bitx ci block - run `{BIT} ci init`").to_string()),
        Some((rel, existing, expected)) => {
            let blocks = existing.map(managed::blocks).transpose()?.unwrap_or_default();
            match blocks.iter().map(|b| b.version).min() {
                None => problems.push(format!("missing: {rel} has no bitx ci block - run `{BIT} ci init`")),
                Some(v) => {
                    // an older template keeps working (its token secret, its steps): reported, not a failure - a CI
                    // that runs --check doesn't fail for a bitx upgrade
                    if v < TEMPLATE_VERSION {
                        outdated = true;
                        println!(" {} outdated: {rel}'s block is template v{v}, bitx writes v{TEMPLATE_VERSION} - it keeps working; `{BIT} ci init` upgrades it", st.yellow("⚠"));
                    }
                    if blocks.iter().any(|b| b.edited) {
                        edited = true;
                        println!(" {} {rel}'s block was edited by hand since bitx wrote it: `{BIT} ci init` keeps it (--force replaces it)", st.cyan("ℹ"));
                    } else if v == TEMPLATE_VERSION {
                        match expected {
                            Ok(text) if Some(text.as_str()) != existing => problems.push(format!("outdated: {rel} differs from what {BIT} ci init writes now (the default branch or the workspace's directory changed?) - run `{BIT} ci init`")),
                            Ok(_) => {}
                            Err(e) => problems.push(e.to_string()),
                        }
                    }
                }
            }
        }
    }
    if !found.is_empty() {
        problems.push(bit_core::cmds!("duplicated: another Bit CI exports too - `{BIT} ci init --migrate` replaces it:").into());
    }
    for p in &problems {
        println!(" {} {p}", st.red("✗"));
    }
    print_findings(st, found);
    if problems.is_empty() {
        if edited {
            println!(" {} the Bit CI is set up: its hand-edited block isn't compared with the template", st.green("✓"));
        } else if outdated {
            println!(" {} the Bit CI works (an older template: `{BIT} ci init` upgrades it)", st.green("✓"));
        } else {
            println!(" {} the Bit CI is up to date", st.green("✓"));
        }
        return Ok(());
    }
    bail!("{BIT} ci init --check: {} problem{}", problems.len(), if problems.len() == 1 { "" } else { "s" })
}

/// The workspace's directory relative to the repository root, `/`-separated; None at the root.
fn workspace_dir(repo_root: &Path, ws_root: &Path) -> Option<String> {
    let real = |p: &Path| bit_core::platform::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let rel = real(ws_root).strip_prefix(real(repo_root)).ok()?.to_string_lossy().replace('\\', "/");
    (!rel.is_empty()).then_some(rel)
}

/// Whether a CI file's `bitx ci run` step releases through the release pull request (`--release-mode pr`).
fn asks_release_pr(text: &str) -> bool {
    text.lines().any(|l| l.contains("bitx ci run") && l.split_whitespace().collect::<Vec<_>>().windows(2).any(|w| w == ["--release-mode", "pr"]))
}

/// The template with the default branch and the workspace's directory filled in.
fn render(template: &str, ctx: &Context) -> String {
    let (dir, prefix) = match &ctx.ws_dir {
        Some(d) => (yaml_quoted(d), format!("{}/", d.replace('\'', "''"))),
        None => (".".to_string(), String::new()),
    };
    // (LF whatever the checkout: a Windows clone's templates have CRLF, and the CI file bitx writes is the same everywhere)
    template
        .replace("\r\n", "\n")
        .replace("{{default-branch}}", &ctx.default_branch)
        .replace("{{working-directory}}", &dir)
        .replace("{{workspace-prefix}}", &prefix)
        .replace("{{token-env}}", &ctx.token.env)
        .replace("{{token-secret}}", &ctx.token.secret)
        .replace("{{release-flags}}", if ctx.release_pr { " --release-mode pr" } else { "" })
}

/// A YAML scalar: plain when it's a simple path, else single-quoted.
fn yaml_quoted(v: &str) -> String {
    if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || "_./-".contains(c)) && !v.starts_with(['-', '.']) {
        v.to_string()
    } else {
        format!("'{}'", v.replace('\'', "''"))
    }
}

fn print_diff(st: &Style, rel: &str, old: &str, new: &str) {
    println!("   {}", st.dim(&format!("--- {rel} (existing)")));
    println!("   {}", st.dim(&format!("+++ {rel} ({BIT} ci init)")));
    for (kind, line) in bit_core::diff::line_diff(old, new) {
        match kind {
            '-' => println!("   {}", st.red(&format!("-{line}"))),
            '+' => println!("   {}", st.green(&format!("+{line}"))),
            _ => println!("   {}", st.dim(&format!(" {line}"))),
        }
    }
}

/// What only a person can do: the bit.cloud token as a secret, the host token's permissions, the required status. A
/// block bitx wrote before (`set_up`) had them done: only the commit, when the file changed.
fn print_steps(st: &Style, ws: &Workspace, ctx: &Context, provider: Provider, how: Steps) {
    let scope = ws.work_scope().ok().flatten().map(|s| s.scope().to_string()).unwrap_or_else(|| "<your scope>".into());
    let db = &ctx.default_branch;
    let rel = provider.rel();
    // the files to commit: the CI file, and workspace.jsonc when init added ignoreIssues to it
    let add = match &how.config {
        Some(c) if how.set_up && !how.changed => c.clone(),
        Some(c) => format!("{rel} {c}"),
        None => rel.to_string(),
    };
    let secret = &ctx.token.secret;
    let scopes = super::token::bit_cloud_scopes(ws, &[]);
    let scopes = if scopes.is_empty() { vec![scope.clone()] } else { scopes };
    // the token to create: what it needs, and where bit.cloud makes it
    let token = format!("a bit.cloud access token with write access to {} (create it {})", scopes.join(", "), super::token::token_page(&scopes));
    section(st, "Next steps");
    let steps: Vec<String> = match provider {
        Provider::GitLab => vec![
            format!("Add the masked CI/CD variable {secret} (Settings → CI/CD → Variables) with {token}."),
            format!("Add the CI/CD variable BITX_GITLAB_TOKEN (masked): a project access token (Settings → Access tokens) with the api scope and the Developer role, for the \"{p}\" comment and commit status (CI_JOB_TOKEN can't write them).", p = super::PRODUCT),
            format!("Add the CI/CD variable BIT_CI_PUSH_TOKEN (masked): a project access token with write_repository, for the .bitmap commit to {db} (Maintainer if {db} is protected)."),
            format!("Make the \"{p}\" status count: Settings → Merge requests → \"Pipelines must succeed\".", p = super::PRODUCT),
            format!("The token's bit.cloud user must be an owner or admin of {scope} to close change requests of merged merge requests."),
            format!("Commit and push it: git add {add} && git commit -m 'ci: Bit' && git push"),
        ],
        Provider::Azure => vec![
            format!("Create the pipeline from {rel}: Pipelines → New pipeline → your repository → Existing Azure Pipelines YAML file."),
            format!("Add the secret pipeline variable {secret} (the pipeline → Edit → Variables, keep this value secret) with {token}."),
            "Let the job's token post and push: Project settings → Repositories → your repository → Security → \"<project> Build Service (<organization>)\" → allow Contribute, Contribute to pull requests, and Bypass policies when pushing (the .bitmap commit).".into(),
            "The YAML maps System.AccessToken into the step (a classic pipeline: enable \"Allow scripts to access the OAuth token\" on the agent job).".into(),
            format!("Run it for pull requests: Project settings → Repositories → Policies → branch {db} → Build validation → this pipeline; then Status checks → add \"bitx-ci/{p}\" as required (it shows up after the first pull request's run).", p = super::PRODUCT),
            format!("The token's bit.cloud user must be an owner or admin of {scope} to close change requests of merged pull requests."),
            format!("Commit and push it: git add {add} && git commit -m 'ci: Bit' && git push"),
        ],
        Provider::Bitbucket => vec![
            "Enable Pipelines: Repository settings → Pipelines → Settings → Enable Pipelines.".into(),
            format!("Add the secured repository variable {secret} (Repository settings → Pipelines → Repository variables) with {token}."),
            format!("Add the secured repository variable BITX_BITBUCKET_TOKEN: a repository access token (Repository settings → Security → Access tokens) with Pull requests: Write and Repositories: Read, for the \"{p}\" comment and build status.", p = super::PRODUCT),
            format!("Pipelines push the .bitmap commit to {db} with the clone's own credentials: let them through any branch restriction on {db}."),
            format!("Make the \"{p}\" build required: Repository settings → Branch restrictions → {db} → Merge checks → minimum successful builds.", p = super::PRODUCT),
            format!("The token's bit.cloud user must be an owner or admin of {scope} to close change requests of merged pull requests."),
            format!("Commit and push it: git add {add} && git commit -m 'ci: Bit' && git push"),
        ],
        Provider::GitHub => vec![
            match &ctx.github_repo {
                Some(repo) => format!("gh secret set {secret} -R {repo}\n      its value: {token}\n      (or add the secret in Settings → Secrets and variables → Actions)"),
                None => format!("Add the repository secret {secret} (Settings → Secrets and variables → Actions, or `gh secret set {secret}`) with {token}."),
            },
            format!("Make the \"{p}\" check required: Settings → Branches → branch protection of {db} → Require status checks → \"{p}\" (it shows up after the first pull request's run).", p = super::PRODUCT),
            format!("The token's bit.cloud user must be an owner or admin of {scope} to close change requests of merged and closed pull requests."),
            format!("Commit and push it: git add {add} && git commit -m 'ci: Bit' && git push"),
        ],
    };
    // how merges release: on merge unless asked otherwise (the release pull request is opt-in)
    let release = if ctx.release_pr {
        let noun = if provider == Provider::GitLab { "merge request" } else { "pull request" };
        let allow = if provider == Provider::GitHub { " Let Actions open it: Settings → Actions → General → \"Allow GitHub Actions to create and approve pull requests\"." } else { "" };
        format!("Merges to {db} release through the release {noun} (--release-mode pr): CI keeps it on bitx/release with the next versions, and merging it tags and exports. The run that pushes it posts its \"{p}\" status, as the host starts no pipeline for a push made with the job's token.{allow}", p = super::PRODUCT)
    } else if ws.is_manifest_mode() {
        format!("Merges to {db} tag, export and commit bit.lock back. To release through a release pull request instead (the next versions in one pull request; merging it releases): {}", bit_core::cmds!("{BIT} ci init --release-mode pr"))
    } else {
        String::new()
    };
    // set up before: the commit when the file changed, and how merges release when that changed
    if how.set_up {
        let mut left: Vec<String> = Vec::new();
        if how.release_switched && !release.is_empty() {
            left.push(release);
        }
        if how.changed || how.config.is_some() {
            left.push(format!("Commit and push it: git add {add} && git commit -m 'ci: Bit' && git push"));
        }
        // (under the one "Next steps" heading above, with the secret's reminder below)
        for (i, s) in left.iter().enumerate() {
            println!("   {}. {s}", i + 1);
        }
        // (not checked: bitx can't read the repository's secrets without a host tool of its own - a reminder, not a
        // claim it's set)
        println!("   {}", st.dim(&format!("(the block bitx wrote before already uses the secret {secret}: make sure it's set in the repository; the other one-time settings are unchanged)")));
        return;
    }
    let mut steps = steps;
    if !release.is_empty() {
        let at = steps.len().saturating_sub(1);
        steps.insert(at, release);
    }
    for (i, s) in steps.iter().enumerate() {
        println!("   {}. {s}", i + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_lf_from_a_crlf_checkout() {
        let crlf = GITHUB_TEMPLATE.replace("\r\n", "\n").replace('\n', "\r\n");
        let out = render(&crlf, &Context { default_branch: "main".into(), guessed: false, ws_dir: None, token: TokenNames::default(), github_repo: None, release_pr: false });
        assert!(!out.contains('\r') && out.contains("working-directory: .\n"));
    }

    #[test]
    fn renders_the_branch_and_the_workspace_directory() {
        let at_root = render(GITHUB_TEMPLATE, &Context { default_branch: "trunk".into(), guessed: false, ws_dir: None, token: TokenNames::default(), github_repo: None, release_pr: false });
        assert!(at_root.contains("working-directory: .\n") && at_root.contains("hashFiles('bit.lock')") && at_root.contains("pushed to trunk"), "{at_root}");
        assert!(!at_root.contains("{{d") && !at_root.contains("{{w"), "{at_root}");
        let nested = render(GITHUB_TEMPLATE, &Context { default_branch: "main".into(), guessed: false, ws_dir: Some("packages/my ws".into()), token: TokenNames::default(), github_repo: None, release_pr: false });
        assert!(nested.contains("working-directory: 'packages/my ws'\n") && nested.contains("hashFiles('packages/my ws/bit.lock')"), "{nested}");
        let ctx = Context { default_branch: "main".into(), guessed: false, ws_dir: Some("apps/web".into()), token: TokenNames::default(), github_repo: None, release_pr: false };
        let gitlab = parts(Provider::GitLab, &ctx).main;
        assert!(gitlab.contains("    WORKSPACE_DIR: apps/web\n") && gitlab.contains("files: ['apps/web/bit.lock']") && !gitlab.contains("{{") && !gitlab.contains("#@"), "{gitlab}");
        for p in [Provider::Azure, Provider::Bitbucket] {
            let t = compose(p, None, &ctx, false).unwrap().text;
            assert!(t.contains("apps/web/bit.lock") && t.contains("bitx ci run --wait") && !t.contains("{{") && !t.contains("#@"), "{t}");
        }
    }

    /// Every provider's new file, and the file a rerun makes of it, is the same valid YAML.
    #[test]
    fn new_files_are_valid_yaml_and_stable() {
        let ctx = Context { default_branch: "main".into(), guessed: false, ws_dir: None, token: TokenNames::default(), github_repo: None, release_pr: false };
        for p in Provider::ALL {
            let first = compose(p, None, &ctx, false).unwrap();
            valid_yaml(p.rel(), &first.text).unwrap();
            let blocks = managed::blocks(&first.text).unwrap();
            assert!(!blocks.is_empty() && blocks.iter().all(|b| !b.edited && b.version == TEMPLATE_VERSION), "{p:?}: {}", first.text);
            let again = compose(p, Some(&first.text), &ctx, false).unwrap();
            assert_eq!(again.text, first.text, "{p:?}");
        }
    }

    /// A block bitx wrote from an older template (its hash matches its content) is upgraded; edited, it is kept as
    /// an edit (the caller asks for --force).
    #[test]
    fn an_old_untouched_block_is_upgraded() {
        let ctx = Context { default_branch: "main".into(), guessed: false, ws_dir: None, token: TokenNames::default(), github_repo: None, release_pr: false };
        let old_job = "bit:\n  script: [bitx ci run]\n";
        let old = format!("test:\n  script: [make]\n{}", managed::render(old_job, 0, "\n").replace(&format!("template v{TEMPLATE_VERSION})"), "template v0)"));
        let blocks = managed::blocks(&old).unwrap();
        assert!(blocks[0].version == 0 && !blocks[0].edited, "{old}");
        let up = compose(Provider::GitLab, Some(&old), &ctx, false).unwrap();
        assert!(up.text.starts_with("test:\n  script: [make]\n# >>> bitx ci (managed, template v8) sha1:") && up.text.contains("bitx ci run --wait"), "{}", up.text);
        let edited = old.replace("[bitx ci run]", "[bitx ci run --verbose]");
        assert!(compose(Provider::GitLab, Some(&edited), &ctx, false).unwrap().blocks[0].edited);
    }

    #[test]
    fn template_parts() {
        let t = "#@ a: first\nx: 1\n#@ b\ny: 2\nz: 3\n";
        assert_eq!(part(t, "a"), "x: 1\n");
        assert_eq!(part(t, "b"), "y: 2\nz: 3\n");
        assert_eq!(part(t, "c"), "");
    }

    fn tmp_repo(files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bitx-ci-init-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        for f in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_the_provider_from_ci_files_then_the_origin() {
        let certain = |d: Detection| match d {
            Detection::Certain(p, _) => Some(p),
            Detection::Unsure(_) => None,
        };
        let empty = tmp_repo(&[]);
        for (url, p) in [
            ("git@github.com:acme/shop.git", Some(Provider::GitHub)),
            ("https://github.acme.com/acme/shop.git", Some(Provider::GitHub)),
            ("https://gitlab.com/acme/web/shop.git", Some(Provider::GitLab)),
            ("git@gitlab.acme.io:acme/shop.git", Some(Provider::GitLab)),
            ("https://acme@dev.azure.com/acme/Shop/_git/web", Some(Provider::Azure)),
            ("git@ssh.dev.azure.com:v3/acme/Shop/web", Some(Provider::Azure)),
            ("https://acme.visualstudio.com/Shop/_git/web", Some(Provider::Azure)),
            ("git@bitbucket.org:acme/shop.git", Some(Provider::Bitbucket)),
            ("https://git.acme.com/acme/shop.git", None),
            ("/tmp/origin.git", None),
        ] {
            assert_eq!(certain(detect(&empty, Some(url))), p, "{url}");
        }
        assert_eq!(detect(&empty, Some("git@github.com:acme/shop.git")), Detection::Certain(Provider::GitHub, "origin github.com/acme/shop".into()));
        assert!(matches!(detect(&empty, None), Detection::Unsure(w) if w.contains("no origin")));
        // an existing CI file wins over the remote: its setup is updated, not duplicated elsewhere
        let gitlab = tmp_repo(&[".gitlab-ci.yml"]);
        assert_eq!(detect(&gitlab, Some("git@github.com:acme/shop.git")), Detection::Certain(Provider::GitLab, ".gitlab-ci.yml exists".into()));
        assert_eq!(certain(detect(&tmp_repo(&[".github/workflows/ci.yaml"]), None)), Some(Provider::GitHub));
        assert_eq!(certain(detect(&tmp_repo(&["bitbucket-pipelines.yml"]), None)), Some(Provider::Bitbucket));
        assert!(matches!(detect(&tmp_repo(&["azure-pipelines.yml", ".gitlab-ci.yml"]), Some("git@github.com:a/b.git")), Detection::Unsure(w) if w.contains("several")));
    }

    #[test]
    fn unsure_asks_on_a_terminal_and_fails_otherwise() {
        let st = Style::detect();
        let unsure = || Detection::Unsure("no origin".into());
        let mut input: &[u8] = b"x\n3\n";
        assert_eq!(choose(&st, None, unsure(), true, &mut input).unwrap(), Provider::Azure);
        let mut eof: &[u8] = b"";
        assert!(choose(&st, None, unsure(), true, &mut eof).is_err());
        let e = choose(&st, None, unsure(), false, &mut eof).unwrap_err().to_string();
        assert!(e.contains("can't tell the CI provider: no origin") && e.contains("--github, --gitlab, --azure, --bitbucket"), "{e}");
        // a flag always wins
        assert_eq!(choose(&st, Some(Provider::Bitbucket), Detection::Certain(Provider::GitHub, "x".into()), false, &mut eof).unwrap(), Provider::Bitbucket);
    }
}
