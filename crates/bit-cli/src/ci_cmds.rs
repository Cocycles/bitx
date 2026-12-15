//! `bitx ci`: legacy's CI commands (teambit.git/ci) on bitx's own operations, in process.
//!
//! - `verify`: status (snap/tag blockers fail it), then each component built and tested on its own.
//! - `pr`: the git branch's lane - status, snap onto a temporary lane, replace the remote lane with it, export, and
//!   back to where the workspace was. `--keep-lane` reuses the remote lane instead.
//! - `merge`: after a pull request lands - main's head checked out, everything tagged and exported, `.bitmap` and the
//!   lockfiles committed and pushed, and the pull request's lane archived.
//! - `run`: the CI event read and the matching step run - lane updates, change requests, merge, lane removal (`run.rs`).
//!   A pull request's run reports to it - a comment and check run with the impact and the build, waited for with
//!   `--wait` (`report.rs`; `ci pr --wait` too).
//! - `init`: the CI workflow that runs `ci run` (`init.rs`, its templates in `templates/`).
//!
//! Git runs as the `git` binary. Without `--build`, like legacy, Ripple CI builds what's exported. With `--build` (or
//! the `force_local_build` config) `pr`, `merge` and `run` run the build pipeline in the CI job on what they snapped or
//! tagged - the env's whole build pipeline, then the snap/tag pipeline (`--skip-tests`, `--skip-tasks`, `--loose`) -
//! before the export, which then carries the
//! artifacts and built versions; a failed build fails the run and rolls it back (`--ignore-build-errors`: exported
//! anyway, the failed components unbuilt). The pull request's comment and check report that build (`report.rs`).

use anyhow::{anyhow, bail, Context, Result};
use bit_core::git_context::{Event as GitEvent, GitContext};
use bit_core::heads::LaneId;
use bit_core::program::BIT;
use bit_core::remote::Remote;
use bit_core::workspace::Workspace;
use serde_json::Value;
use std::process::Command;
use std::time::Instant;

use crate::pretty::Style;

mod annotate;
mod hosts;
mod init;
mod release;
mod report;
mod ripple_errors;
mod run;
mod token;
pub use init::{init, InitOptions, Provider as CiProvider};
pub use release::{parse_release_mode, ReleaseMode};
pub use report::{parse_duration, parse_fail_on, FailOn, ReportOptions};
pub use run::{run, RunOptions};

/// The product's name where a pull request shows it: the comment's heading, the check run (and other hosts'
/// status), the footer. One place, so a rename is one line.
pub(crate) const PRODUCT: &str = "bitx";

/// legacy's markers for the conflicts a concurrent CI run on the same lane causes
const LANE_HASH_MISMATCH: &str = "a lane with the same id already exists with a different hash";
const COMPONENT_DIVERGENCE: &str = "merge error occurred when exporting";
/// the same conflicts as a scope directory (`file://`) remote words them
const FILE_LANE_HASH_MISMATCH: &str = "already has a different lane named";
const FILE_COMPONENT_DIVERGENCE: &str = "this export doesn't build on";

#[cfg(not(test))]
fn ws() -> Result<Workspace> {
    Workspace::find(&std::env::current_dir()?)
}

/// Unit tests: an empty workspace of their own in the temp directory (or the one a sample asks for, BITX_SAMPLE_WS) -
/// they run from inside this repository, itself a workspace, and found it walking up: a report's tag preview wrote a
/// local scope at the repository's root.
#[cfg(test)]
fn ws() -> Result<Workspace> {
    if std::env::var("BITX_SAMPLE_WS").is_ok_and(|v| !v.is_empty()) {
        return Workspace::find(&std::env::current_dir()?);
    }
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let d = std::env::temp_dir().join(format!("bitx-cli-test-ws-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(
            d.join("workspace.jsonc"),
            r#"{ "teambit.workspace/workspace": { "name": "test", "defaultScope": "acme.shop" } }"#,
        );
        let _ = std::fs::write(d.join(".bitmap"), "{}");
        // its local scope made here, once: `Workspace::find` creates a missing one, and tests running in parallel
        // racing to - one seeing the scope's directory before its objects were in it - read no scope (a report's tag
        // preview then fell back to its plain bumps)
        let _ = Workspace::find(&d);
        d
    });
    Workspace::find(dir)
}

/// A phase of the run: in CI a collapsible group (a header with its time in plain output), else a bold header.
fn section(st: &Style, title: &str) {
    if bit_core::ci_format::format().is_some() {
        bit_core::ci_format::group(title);
        return;
    }
    println!("\n {}", st.bold(title));
}

fn note(st: &Style, text: &str) {
    println!("   {}", st.dim(text));
}

/// CI mode: the `CI` variable every CI provider sets. The hints meant for a developer's terminal are left out.
fn ci_mode() -> bool {
    std::env::var("CI").is_ok_and(|v| !v.is_empty() && v != "false" && v != "0")
}

fn switch_options(lane: &str, fetch: bool, skip_fetch: bool) -> bit_core::switch::SwitchOptions {
    bit_core::switch::SwitchOptions {
        lane: lane.into(),
        skip_fetch,
        fetch,
        strategy: bit_core::checkout::Strategy::ForceOurs,
        workspace_only: true,
        pattern: None,
        alias: None,
        scopes: None,
    }
}

/// legacy's CI switch (forceOurs, the workspace's components only). In CI mode one line and the conflicts, without
/// a terminal's hints (the background remote check, components unavailable on the target).
fn ci_switch(st: &Style, lane: &str, fetch: bool) -> Result<()> {
    let opts = switch_options(lane, fetch, false);
    if !ci_mode() {
        return crate::remote_cmds::switch(&opts, false, true);
    }
    let t = Instant::now();
    let r = bit_core::switch::switch(&ws()?, &Remote::new(), &opts)?;
    if let Some(e) = &r.checkout.fetch_error {
        println!(
            " {} couldn't reach the remote, switched to what the local scope has  {}",
            st.yellow("!"),
            st.dim(e.lines().next().unwrap_or(""))
        );
    }
    let target = r
        .lane
        .as_ref()
        .map(|l| format!("lane {l}"))
        .unwrap_or_else(|| "main".into());
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!("switched to {target}")),
        st.dim(&crate::progress_view::duration(t.elapsed()))
    );
    for x in r
        .checkout
        .checked
        .iter()
        .filter(|x| !x.conflicts.is_empty())
    {
        println!("   {} {}  {}", st.yellow("!"), x.id, x.conflicts.join(", "));
    }
    Ok(())
}

/// The lane the workspace is on (None: main).
fn current_lane() -> Result<Option<LaneId>> {
    Ok(ws()?.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l)))
}

// ------------------------------------------------------------------------------------------------------------------
// the run's summary

/// Where a pull request branched from `base`: the merge-base of HEAD and the base branch (its remote branch, else a
/// local one). None when the base's history isn't in the checkout - never fetched here.
fn pull_request_base(root: &std::path::Path, base: &str) -> Option<String> {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    [format!("origin/{base}"), base.to_string()]
        .iter()
        .find_map(|b| git(&["merge-base", "HEAD", b]))
        .filter(|c| !c.is_empty())
}

/// An error's gist for a report: its first line, without the secrets of the environment, at most 160 characters.
fn short_reason(e: &str) -> String {
    let first = e
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("unknown error");
    let first = report::redact(first);
    if first.chars().count() > 160 {
        format!("{}…", first.chars().take(159).collect::<String>())
    } else {
        first
    }
}

/// An API bump's mark in markdown: breaking, to review, a feature, compatible.
fn api_icon(bump: &str) -> &'static str {
    match bump {
        "major" => "⚠️",
        "review" => "🔍",
        "minor" => "✨",
        _ => "✔️",
    }
}

/// A snapped or tagged component: the version is its tag, else the snap's short hash.
struct Released {
    id: String,
    version: String,
    hash: String,
    /// the version records the component's deletion (its directory is gone from the repo)
    removed: bool,
}

impl Released {
    fn new(id: &bit_core::models::ComponentId, tag: Option<&str>, hash: &str) -> Self {
        Released {
            id: id.to_string(),
            version: tag
                .map(String::from)
                .unwrap_or_else(|| hash[..7.min(hash.len())].to_string()),
            hash: hash.to_string(),
            removed: false,
        }
    }

    fn label(&self) -> String {
        format!(
            "{}@{}{}",
            self.id,
            self.version,
            if self.removed { " (deleted)" } else { "" }
        )
    }
}

/// What a `ci pr` / `ci merge` run did: its closing summary, its `--json` result and `$GITHUB_STEP_SUMMARY`.
struct Summary {
    command: &'static str,
    /// success, no-changes, dry-run or failed
    status: &'static str,
    error: Option<String>,
    /// the lane id, or "main" for merge
    lane: Option<String>,
    /// snapped (pr) or tagged (merge), and the workspace dependents that came along
    components: Vec<Released>,
    dependents: Vec<Released>,
    /// (remote scope, where it is: a scope directory, a scope server or bit.cloud)
    exported: Vec<(String, String)>,
    lane_url: Option<String>,
    ripple_urls: Vec<String>,
    /// the export's Ripple CI job slugs (the last one is the latest)
    ripple_jobs: Vec<String>,
    /// bit.cloud answered the export, listing every Ripple CI job it started (`ripple_jobs`: empty when none)
    ripple_answered: bool,
    git: Option<GitContext>,
    /// HEAD's sha and branch when there's no git context (not GitHub)
    sha: Option<String>,
    branch: Option<String>,
    phases: Vec<(&'static str, std::time::Duration)>,
    current: Option<(&'static str, Instant)>,
    started: Instant,
    /// how the failed run's workspace was put back
    rollback: Option<String>,
    /// `ci run`: the CI event, the action it took, and what happened to the lane's change request
    event: Option<String>,
    action: Option<&'static str>,
    change_request: Option<CrOutcome>,
    /// the pull request the run reports to (a pull request's `ci run`, `ci pr --wait`), and the Ripple CI build
    pull: Option<report::PullTarget>,
    build: Option<report::Build>,
    /// `--build`: the build pipeline this run ran in the CI job
    local_build: Option<report::LocalBuild>,
    /// `--skip-tasks` and the commit message's `[skip-tasks: …]`: tasks the build leaves out
    skip_tasks: Vec<String>,
    /// the API change of each component snapped or tagged with changes of its own: (bump, one line), by id
    api: std::collections::BTreeMap<String, (&'static str, String)>,
    /// what the API was compared with: the pull request's base (`main @ abc1234`), else the components' last versions
    api_base: Option<String>,
    /// the impact of the run's changes, as the pull request's report shows it: their API changes, the consumer
    /// repositories named (`--impact-repo`) and, logged in to bit.cloud, Bit Cloud's dependents
    impact: Option<bit_core::impact::Impact>,
    /// whether `impact` looked up the dependents (not when its API changes are the components' last versions')
    impact_dependents: bool,
    /// why the impact is missing or compared with the last versions instead of the pull request's base
    impact_note: Option<String>,
    /// `--impact-repo`: repositories that use the workspace's packages, checked for what the changes break
    impact_repos: Vec<String>,
    /// the API changes that can break, on their lines in the head commit (the check run's annotations)
    api_sites: Vec<annotate::ApiSite>,
    /// `--fail-on`: the API change that fails the check run
    fail_on: FailOn,
    /// `ci run`: how the branch's lane was brought in step with the branch (created, on top, reset, ...)
    lane_sync: Option<LaneSync>,
    /// a pull request's run: what merging it releases, as the merge will see it - the report's bumps say only that
    merge_preview: Option<MergePreview>,
    /// a pull request's run in the release pull request's mode: what its branch doesn't change since it forked
    branch_scope: Option<BranchScope>,
}

/// The release pull request's mode: main's bit.lock lags its releases until the release pull request merges, so a
/// branch's bit.lock can be behind main's released versions (forked before a release merged) or carry main's
/// unreleased changes (main merged into it). Its lane gets only what the branch itself changes since it forked from
/// its base: the components whose files and bit.lock entry are as they were there are main's - at main's released
/// versions on the lane, snapped only as dependents of what the branch changes.
#[derive(Clone, Default)]
struct BranchScope {
    unchanged: std::collections::HashSet<bit_core::models::ComponentId>,
    /// the branch changed a file outside every component that may change their dependencies or build (any but docs
    /// and the like - may_change_dependencies): nothing is left out
    dependencies_changed: bool,
}

impl BranchScope {
    /// What the branch changes since `base` (a commit), by git: each component whose directory and bit.lock entry
    /// are as they were at `base` is unchanged. None when git can't tell.
    fn read(ws: &Workspace, base: &str) -> Option<BranchScope> {
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&ws.root)
                .args(args)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        };
        // every path the branch changed, from the repository's root (a lockfile above a workspace in a subdirectory
        // counts too): NUL-separated, never quoted, and a move is its two paths (a file moved out of a component
        // changes it)
        let prefix = git(&["rev-parse", "--show-prefix"])?.trim().to_string();
        let changed = git(&[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            base,
            "HEAD",
            "--",
        ])?;
        let repo_paths: Vec<&str> = changed.split('\0').filter(|p| !p.is_empty()).collect();
        // (the ones in the workspace, relative to it)
        let paths: Vec<String> = repo_paths
            .iter()
            .filter_map(|p| p.strip_prefix(prefix.as_str()))
            .map(String::from)
            .collect();
        let lock_at = |rev: &str| {
            bit_core::workspace::manifest::parse_lock_components(
                &git(&[
                    "show",
                    &format!("{rev}:./{}", bit_core::workspace::manifest::LOCK),
                ])
                .unwrap_or_default(),
            )
        };
        let (before, now) = (lock_at(base), lock_at("HEAD"));
        let bitmap = ws.bitmap().ok()?;
        let dirs: Vec<String> = bitmap
            .entries
            .iter()
            .map(|e| e.root_dir().to_string())
            .filter(|d| !d.is_empty() && d != ".")
            .collect();
        let under = |p: &str, d: &str| p.strip_prefix(d).is_some_and(|r| r.starts_with('/'));
        let in_a_component = |p: &str| {
            p.strip_prefix(prefix.as_str())
                .is_some_and(|w| dirs.iter().any(|d| under(w, d)))
        };
        let dependencies_changed = repo_paths
            .iter()
            .filter(|p| !in_a_component(p))
            .any(|p| may_change_dependencies(p));
        let unchanged = bitmap
            .entries
            .iter()
            .filter(|e| !e.root_dir().is_empty() && e.root_dir() != ".")
            // (a deletion or a recovery is the branch's when its bit.lock entry changed since the base: compared below -
            // main's pending recovery merged into the branch isn't)
            .filter(|e| !paths.iter().any(|p| under(p, e.root_dir())))
            .filter(|e| {
                before.contains_key(e.root_dir())
                    && before.get(e.root_dir()) == now.get(e.root_dir())
            })
            .map(|e| e.id())
            .collect();
        Some(BranchScope {
            unchanged,
            dependencies_changed,
        })
    }
}

/// Whether a changed file outside every component's directory may change components' dependencies or build - any
/// file but the few that can't (docs, CI config, licenses, git's own files, images; bit.lock and .bitmap, whose
/// entries are compared one by one). Fail-safe: a manifest or lockfile of any toolchain (pom.xml, pyproject.toml,
/// go.mod, ...) counts without being listed.
fn may_change_dependencies(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    let dirs = [
        ".github/",
        ".gitlab/",
        ".circleci/",
        ".vscode/",
        ".idea/",
        ".devcontainer/",
        "docs/",
        "doc/",
    ];
    if dirs
        .iter()
        .any(|d| path.starts_with(d) || path.contains(&format!("/{d}")))
    {
        return false;
    }
    let files = [
        "bit.lock",
        ".bitmap",
        ".gitignore",
        ".gitattributes",
        ".gitmodules",
        ".mailmap",
        ".editorconfig",
        "codeowners",
        ".gitlab-ci.yml",
        ".travis.yml",
        "azure-pipelines.yml",
        "bitbucket-pipelines.yml",
    ];
    if files.contains(&lower.as_str()) {
        return false;
    }
    let prefixes = [
        "license",
        "licence",
        "notice",
        "changelog",
        "authors",
        "contributing",
        "code_of_conduct",
        "security",
    ];
    if prefixes.iter().any(|p| lower.starts_with(p)) {
        return false;
    }
    let extensions = [
        ".md",
        ".mdx",
        ".markdown",
        ".rst",
        ".adoc",
        ".png",
        ".jpg",
        ".jpeg",
        ".gif",
        ".svg",
        ".ico",
        ".webp",
    ];
    !extensions.iter().any(|x| lower.ends_with(x))
}

/// What merging a pull request releases, read from its checkout before its lane changes anything: the components a
/// tag on the default branch would find changed or deleted, and the bump the branch's commit messages ask for.
#[derive(Default)]
struct MergePreview {
    /// new or modified: tagged by the merge
    changed: std::collections::BTreeSet<String>,
    /// deleted: the merge's tag records the deletion
    deleted: std::collections::BTreeSet<String>,
    /// the bump a BIT-BUMP keyword (or conventional commit) asks for, and where it is: every changed component's
    /// bump (on merge; the release pull request bumps by API change)
    keyword: Option<Keyword>,
    /// the default branch releases through the release pull request: the bumps are that pull request's
    release_pr: bool,
    /// deleted on the remote, with files here: the merge tags nothing for them until they're recovered
    remote_deleted: std::collections::BTreeSet<String>,
    /// deleted on the remote and recovered (`bitx recover`): the merge releases them again, bumped from their last
    /// version (the deletion's)
    recovered: std::collections::BTreeSet<String>,
    /// main's recoveries merged into the branch (not the branch's own, left out of `recovered` and `changed`) - listed
    /// again when the lane snaps one anyway (its files differ from main's version)
    mains_recovered: std::collections::BTreeSet<String>,
}

/// A bump keyword the merge may read, and where it is. The merge reads its merged commit's message (first-parent
/// history): a merge commit's carries the pull request's title (`Merge pull request #N …` and the title), a squash's
/// the title and the branch's commit messages, a rebase lands the branch's commits themselves - so a keyword in the
/// title applies with merge commits and squashes, one only in a branch commit with squashes and rebases.
#[derive(Clone)]
struct Keyword {
    bump: &'static str,
    /// the pull request's title has it (else the commit `sha`)
    in_title: bool,
    sha: String,
}

impl Keyword {
    /// The report's footnote: where the keyword is, and with which merges the merge reads it.
    fn note(&self) -> String {
        if self.in_title {
            format!("the pull request's title asks for a {b} bump: the components it changes bumped {b} (a merge commit's or a squash's message carries the title)", b = self.bump)
        } else {
            format!("commit `{}` asks for a {b} bump: the components the pull request changes bumped {b} with a squash or rebase merge (a merge commit's message carries only the pull request's title)", self.sha, b = self.bump)
        }
    }
}

impl MergePreview {
    /// From the pull request's checkout (on the default branch's versions) and its status: the changed and deleted
    /// components, and the keyword of its title and of the branch's commits since `base` (the title's when both
    /// ask, unless a commit asks for more).
    fn read(
        ws: &Workspace,
        st: &bit_core::status::StatusReport,
        base: Option<&str>,
        title: Option<&str>,
        release_pr: bool,
    ) -> Self {
        let changed = st
            .components
            .iter()
            .filter(|c| (c.is_new && !c.is_invalid()) || (c.is_modified() && !c.pending_delete))
            .map(|c| c.id.to_string())
            .collect();
        let deleted = st
            .components
            .iter()
            .filter(|c| c.pending_delete)
            .map(|c| c.id.to_string())
            .collect();
        let keyword = if release_pr {
            None
        } else {
            let cfg = ci_config(ws);
            let mut best: Option<Keyword> =
                title
                    .and_then(|t| bump_in_message(&cfg, t))
                    .map(|(bump, _)| Keyword {
                        bump,
                        in_title: true,
                        sha: String::new(),
                    });
            let log = base
                .and_then(|b| git(&["log", "--format=%H%x1f%B%x1e", &format!("{b}..HEAD")]).ok())
                .unwrap_or_default();
            for rec in log.split('\u{1e}') {
                let Some((sha, message)) = rec.trim_start_matches('\n').split_once('\u{1f}') else {
                    continue;
                };
                if let Some((bump, _)) = bump_in_message(&cfg, message) {
                    if best
                        .as_ref()
                        .is_none_or(|b| bump_rank(bump) > bump_rank(b.bump))
                    {
                        best = Some(Keyword {
                            bump,
                            in_title: false,
                            sha: sha.trim().chars().take(7).collect(),
                        });
                    }
                }
            }
            best
        };
        let remote_deleted = st
            .components
            .iter()
            .filter(|c| c.remotely_removed && !c.pending_delete && !c.locally_removed)
            .map(|c| c.id.to_string())
            .collect();
        let recovered = st
            .components
            .iter()
            .filter(|c| c.recovered && !c.pending_delete)
            .map(|c| c.id.to_string())
            .collect();
        MergePreview {
            changed,
            deleted,
            keyword,
            release_pr,
            remote_deleted,
            recovered,
            mains_recovered: Default::default(),
        }
    }
}

/// How a `ci run` brought the branch's lane in step with the branch, for its summary and the pull request's report.
struct LaneSync {
    /// created, recreated, fast-forward, already-mirrors, reset-rewritten, reset-base-moved, emptied
    mode: &'static str,
    /// what happened, as a sentence's predicate ("reset to match the force-pushed branch ...")
    text: String,
    /// the branch commit the lane mirrors now, and the one it mirrored before
    mirrors: Option<String>,
    previous: Option<String>,
}

impl LaneSync {
    fn to_json(&self) -> Value {
        serde_json::json!({ "mode": self.mode, "text": self.text, "mirrors": self.mirrors, "previous": self.previous })
    }
}

/// What a `ci run` did to the lane's bit.cloud change request.
#[derive(Default)]
struct CrOutcome {
    /// created, updated, unchanged, reopened, closed, closed-as-merged, none, skipped, ...
    result: String,
    number: Option<u64>,
    url: Option<String>,
    note: Option<String>,
}

impl CrOutcome {
    fn new(result: &str) -> Self {
        CrOutcome {
            result: result.into(),
            ..Default::default()
        }
    }

    fn line(&self) -> String {
        let mut s = self.result.clone();
        if let Some(n) = self.number {
            s.push_str(&format!(" #{n}"));
        }
        if let Some(n) = &self.note {
            s.push_str(&format!(" ({n})"));
        }
        s
    }
}

impl Summary {
    fn new(command: &'static str) -> Self {
        Summary {
            command,
            status: "success",
            error: None,
            lane: None,
            components: Vec::new(),
            dependents: Vec::new(),
            exported: Vec::new(),
            lane_url: None,
            ripple_urls: Vec::new(),
            ripple_jobs: Vec::new(),
            ripple_answered: false,
            git: None,
            sha: None,
            branch: None,
            phases: Vec::new(),
            current: None,
            started: Instant::now(),
            rollback: None,
            event: None,
            action: None,
            change_request: None,
            pull: None,
            build: None,
            local_build: None,
            skip_tasks: Vec::new(),
            api: Default::default(),
            api_base: None,
            impact: None,
            impact_dependents: false,
            impact_note: None,
            impact_repos: Vec::new(),
            api_sites: Vec::new(),
            fail_on: FailOn::default(),
            lane_sync: None,
            merge_preview: None,
            branch_scope: None,
        }
    }

    /// The API changes of what's about to be snapped or tagged, read while there's still a version to compare
    /// with (TypeScript judging the type changes when the workspace has it), and the impact the pull request's
    /// report shows. `tagging`: a manifest-mode package's first tag is compared with its release's git tag.
    /// A failure to measure the impact is never the run's: the report says it's unavailable.
    fn record_api(&mut self, ws: &bit_core::workspace::Workspace, tagging: bool) {
        // a pull request: what it changes compared with where it branched from its base (what reviewers merge into).
        // Not a tag (`ci merge`): it bumps each component from its last version, so that's what it compares with -
        // after the merge, the base's merge-base is the merged commit itself, and nothing would read as changed
        if let Some(base) = self
            .git
            .as_ref()
            .and_then(|g| g.base_branch.clone())
            .filter(|_| !tagging)
        {
            match pull_request_base(&ws.root, &base) {
                Some(commit) => {
                    // Bit Cloud's dependents when logged in (never with BITX_BIT_CLOUD=off), else the workspace's
                    let offline = bit_core::remote::bit_cloud_off()
                        || bit_core::remote::GlobalConfig::load().token().is_none();
                    match bit_core::impact::impact_base(ws, &commit, None, offline) {
                        Ok(mut impact) => {
                            // only what merging releases: a component the merge doesn't tag (moved, or changed back) has
                            // no API change to report, and a deleted one is reported as its deletion
                            if let Some(p) = &self.merge_preview {
                                impact.api_changes.retain(|id, _| p.changed.contains(id));
                                // a component recovered after its deletion on the remote re-adds its API: its files
                                // aren't in the base, so everything reads as added - a feature, as `bitx impact` says
                                // and the release bumps it (at least a minor). A breaking change since its last version
                                // is what's reported instead, as the release bumps that
                                if !p.recovered.is_empty() {
                                    let since_last = bit_core::api::changed_components(ws, true);
                                    for id in &p.recovered {
                                        if let Some((_, c)) = since_last
                                            .iter()
                                            .find(|(c, _)| c.to_string() == *id)
                                            .filter(|(_, c)| bit_core::api::bump(c) == "major")
                                        {
                                            impact.api_changes.insert(id.clone(), c.clone());
                                        }
                                    }
                                }
                            }
                            self.api = impact
                                .api_changes
                                .iter()
                                .filter(|(_, c)| !bit_core::api::only_internal(c))
                                .filter_map(|(id, c)| {
                                    bit_core::api::summary_line(c)
                                        .map(|l| (id.clone(), (bit_core::api::bump(c), l)))
                                })
                                .collect();
                            self.api_base =
                                Some(format!("{base} @ {}", &commit[..commit.len().min(7)]));
                            impact.base = self.api_base.clone();
                            self.check_consumers(ws, &mut impact);
                            self.api_sites =
                                annotate::api_sites(ws, Some(&commit), &impact.api_changes);
                            self.impact = Some(impact);
                            self.impact_dependents = true;
                            return;
                        }
                        Err(e) => {
                            println!(" ⚠ {}", format!("API changes against {base}: {e:#} - comparing with the last versions"));
                            self.impact_note = Some(format!(
                                "couldn't compare with `{base}` ({})",
                                short_reason(&format!("{e:#}"))
                            ));
                        }
                    }
                }
                None => {
                    println!(" ⚠ {}", format!("{base}'s commit isn't in this checkout (actions/checkout: fetch-depth: 0) - API changes compared with the last versions"));
                    self.impact_note = Some(format!(
                        "`{base}` isn't in this checkout (check out with `fetch-depth: 0`)"
                    ));
                }
            }
        }
        let (mut api, types) = bit_core::api::changed_components_with_pass(ws, true);
        // said, never read as "no API change": the report says the API wasn't checked
        if let Some(why) = &types.api_error {
            println!(" ⚠ API not checked: {why}");
        }
        // manifest mode: first tags compared with their releases' git tags
        if tagging && types.api_error.is_none() {
            match bit_core::impact::add_first_tags(ws, &mut api) {
                Ok(no_release) => {
                    for (id, v, why) in no_release.iter().filter(|(_, _, w)| w.is_some()) {
                        println!(" ⚠ {id} ({v}): first tag, comparing with its release failed - {} - bumped as a patch", why.as_deref().unwrap_or_default());
                    }
                }
                Err(e) => println!(" ⚠ first tags not compared with their releases: {e:#}"),
            }
        }
        // (a component whose only changes are internal API isn't one whose API changed)
        self.api = api
            .iter()
            .filter(|(_, c)| !bit_core::api::only_internal(c))
            .filter_map(|(id, c)| {
                bit_core::api::summary_line(c)
                    .map(|l| (id.to_string(), (bit_core::api::bump(c), l)))
            })
            .collect();
        let api_changes: std::collections::BTreeMap<String, Vec<bit_core::api::ApiChange>> = api
            .into_iter()
            .filter(|(_, c)| !c.is_empty() && !bit_core::api::only_internal(c))
            .map(|(id, c)| (id.to_string(), c))
            .collect();
        let mut impact = bit_core::impact::Impact {
            seeds: api_changes.keys().cloned().collect(),
            api_changes,
            types: Some(types),
            ..Default::default()
        };
        self.check_consumers(ws, &mut impact);
        self.api_sites = annotate::api_sites(ws, None, &impact.api_changes);
        self.impact = Some(impact);
        self.impact_dependents = false;
    }

    /// `--impact-repo`: what the API changes do to each repository named (read, never installed or built there).
    fn check_consumers(
        &self,
        ws: &bit_core::workspace::Workspace,
        impact: &mut bit_core::impact::Impact,
    ) {
        if self.impact_repos.is_empty() {
            return;
        }
        let targets = bit_core::consumers::targets(ws, &impact.api_changes);
        impact.consumers = self
            .impact_repos
            .iter()
            .map(|spec| {
                let c = bit_core::consumers::check_repo(spec, &targets);
                let breaks = c.uses.iter().filter(|u| u.verdict == "breaks").count();
                println!(
                    " ◆ {spec}: {}{}",
                    c.verdict(),
                    if breaks > 0 {
                        format!(" ({breaks} uses)")
                    } else {
                        String::new()
                    }
                );
                c
            })
            .collect();
    }

    /// The next phase starts (the current one ends).
    fn phase(&mut self, name: &'static str) {
        self.end_phase();
        self.current = Some((name, Instant::now()));
    }

    fn end_phase(&mut self) {
        if let Some((name, t)) = self.current.take() {
            self.phases.push((name, t.elapsed()));
        }
    }

    fn set_git(&mut self, ctx: Option<GitContext>) {
        if ctx.is_none() {
            self.sha = git(&["rev-parse", "HEAD"]).ok();
            self.branch = git(&["branch", "--show-current"])
                .ok()
                .filter(|b| !b.is_empty());
        }
        self.git = ctx;
    }

    /// What a snap or tag made: the components asked for, and the dependents auto-snapped with them.
    fn record_released(&mut self, released: &[bit_core::snap::Snapped]) {
        for s in released {
            let mut r = Released::new(&s.id, s.tag.as_deref(), &s.hash);
            r.removed = s.removed;
            if s.auto {
                self.dependents.push(r);
            } else {
                self.components.push(r);
            }
        }
    }

    /// Where the export went, and the lane's bit.cloud page when bit.cloud has it.
    fn record_export(&mut self, ws: &Workspace, r: &bit_core::export::ExportReport) {
        let mut hub = false;
        for scope in r.by_scope.keys() {
            let at = match bit_core::export::resolve_target(ws, scope) {
                Ok(bit_core::export::Target::File(p)) => format!("file://{}", p.display()),
                Ok(bit_core::export::Target::Direct(url)) => url,
                Ok(bit_core::export::Target::Hub) => {
                    hub = true;
                    "bit.cloud".into()
                }
                Err(_) => "unknown".into(),
            };
            self.exported.push((scope.clone(), at));
        }
        if let (Some(l), true) = (&r.lane, hub) {
            let (org, name) = l.scope.split_once('.').unwrap_or((&l.scope, &l.scope));
            self.lane_url = Some(format!("https://bit.cloud/{org}/{name}/~lane/{}", l.name));
        }
        self.ripple_urls = r
            .ripple_jobs
            .iter()
            .map(|j| bit_core::export::ripple_job_url(r.lane.as_ref(), j))
            .collect();
        self.ripple_jobs = r.ripple_jobs.clone();
        self.ripple_answered = r.ripple_answered;
    }

    /// The lane is on bit.cloud already (a run with nothing new to export still links it): its page.
    fn note_hub_lane(&mut self, lane: &LaneId) {
        if self.lane_url.is_some() {
            return;
        }
        let Ok(ws) = ws() else { return };
        if let Ok(bit_core::export::Target::Hub) =
            bit_core::export::resolve_target(&ws, &lane.scope)
        {
            let (org, name) = lane
                .scope
                .split_once('.')
                .unwrap_or((&lane.scope, &lane.scope));
            self.lane_url = Some(format!(
                "https://bit.cloud/{org}/{name}/~lane/{}",
                lane.name
            ));
        }
    }

    /// The snaps were rebased onto a concurrent run's lane: their versions are the lane's heads now.
    fn rebased(&mut self, lane: &LaneId) -> Result<()> {
        let repo = bit_core::repo::Repository::open(&ws()?.scope_path)?;
        let Some(l) = bit_core::heads::Lane::load(&repo, lane)? else {
            return Ok(());
        };
        for r in self.components.iter_mut().chain(self.dependents.iter_mut()) {
            if let Some((id, head)) = l.components.iter().find(|(id, _)| id.to_string() == r.id) {
                let removed = r.removed;
                *r = Released::new(id, None, head);
                r.removed = removed;
            }
        }
        Ok(())
    }

    fn finish(&mut self, r: &Result<()>) {
        self.end_phase();
        if let Err(e) = r {
            self.status = "failed";
            self.error = Some(format!("{e:#}"));
        }
    }

    /// Whether the run snaps or tags (`ci run`'s close, delete and no-action don't): its snapped / exported rows.
    fn releases(&self) -> bool {
        self.action
            .is_none_or(|a| a.starts_with("lane") || a == "merge")
    }

    fn verb(&self) -> &'static str {
        if self.command == "merge" || self.action == Some("merge") {
            "tagged"
        } else {
            "snapped"
        }
    }

    /// `PR #123 · branch · sha7`
    fn git_line(&self) -> Option<String> {
        let (pr, branch, sha) = match &self.git {
            Some(g) => (g.pr_number, Some(g.branch.clone()), Some(g.sha.clone())),
            None => (None, self.branch.clone(), self.sha.clone()),
        };
        let parts: Vec<String> = [
            pr.map(|n| format!("PR #{n}")),
            branch,
            sha.map(|s| s[..7.min(s.len())].to_string()),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    fn timings_line(&self) -> String {
        let mut parts: Vec<String> = self
            .phases
            .iter()
            .map(|(n, d)| format!("{n} {}", crate::progress_view::duration(*d)))
            .collect();
        parts.push(format!(
            "total {}",
            crate::progress_view::duration(self.started.elapsed())
        ));
        parts.join(" · ")
    }

    fn print(&self, st: &Style) {
        // (the summary is the run's verdict: never folded away)
        bit_core::ci_format::finish(&format!("ci {}", self.command));
        println!(
            "\n {}",
            st.bold(&format!("📋 {BIT} ci {} summary", self.command))
        );
        let row = |k: &str, v: &str| println!("   {} {v}", st.dim(&format!("{k:<11}")));
        let status = match self.status {
            "failed" => st.red("failed"),
            "success" => st.green("success"),
            s => st.yellow(s),
        };
        row("status", &status);
        if let Some(e) = &self.error {
            row("error", e.lines().next().unwrap_or(""));
        }
        if let Some(r) = &self.rollback {
            row("rolled back", r);
        }
        if let Some(e) = &self.event {
            row("event", e);
        }
        if let Some(a) = self.action {
            row("action", a);
        }
        if let Some(l) = &self.lane {
            row("lane", l);
        }
        if let Some(l) = &self.lane_sync {
            row("lane sync", &l.text);
        }
        let list = |k: &str, items: &[Released]| {
            for (i, r) in items.iter().enumerate() {
                row(if i == 0 { k } else { "" }, &r.label());
            }
        };
        if self.releases() && self.components.is_empty() {
            row(self.verb(), "nothing");
        } else {
            list(self.verb(), &self.components);
        }
        list("dependents", &self.dependents);
        if self.exported.is_empty() && self.releases() {
            row("exported", "nothing");
        }
        for (i, (scope, at)) in self.exported.iter().enumerate() {
            row(
                if i == 0 { "exported" } else { "" },
                &format!("{scope} → {at}"),
            );
        }
        if let Some(u) = &self.lane_url {
            row("lane url", &st.cyan(u));
        }
        for u in &self.ripple_urls {
            row("ripple ci", &st.cyan(u));
        }
        if let Some(l) = &self.local_build {
            row("built in ci", &l.line());
            for t in &l.report.tasks {
                row(
                    "",
                    &format!(
                        "{} {}",
                        report::LocalBuild::task_label(t),
                        st.dim(&l.task_result(t))
                    ),
                );
            }
        }
        if let Some(b) = &self.build {
            // (not waited for when the build ran in the job: no Ripple CI row)
            if self.local_build.is_none() || b.build.job.is_some() {
                row("build", &b.line());
            }
            if let Some(u) = b
                .build
                .url
                .as_ref()
                .filter(|u| !self.ripple_urls.contains(u))
            {
                row("", &st.cyan(u));
            }
            if let Some(c) = &b.comment {
                row("pr comment", c);
            }
            if let Some(c) = &b.check {
                row("pr check", c);
            }
        }
        if let Some(c) = &self.change_request {
            row("change req", &c.line());
            if let Some(u) = &c.url {
                row("", &st.cyan(u));
            }
        }
        if let Some(g) = self.git_line() {
            row("git", &g);
        }
        row("timings", &self.timings_line());
    }

    fn to_json(&self) -> Value {
        let released = |v: &[Released]| {
            v.iter()
                .map(|r| {
                    let mut j =
                        serde_json::json!({ "id": r.id, "version": r.version, "hash": r.hash });
                    if r.removed {
                        j["removed"] = true.into();
                    }
                    j
                })
                .collect::<Vec<_>>()
        };
        let mut timings = serde_json::Map::new();
        for (n, d) in &self.phases {
            timings.insert((*n).into(), (d.as_millis() as u64).into());
        }
        timings.insert(
            "total".into(),
            (self.started.elapsed().as_millis() as u64).into(),
        );
        let git = match &self.git {
            Some(g) => serde_json::to_value(g).unwrap_or(Value::Null),
            None => serde_json::json!({ "branch": self.branch, "sha": self.sha }),
        };
        serde_json::json!({
            "command": format!("ci {}", self.command),
            "status": self.status,
            "error": self.error,
            "lane": self.lane,
            "components": released(&self.components),
            "dependents": released(&self.dependents),
            "exported": self.exported.iter().map(|(s, at)| serde_json::json!({ "scope": s, "remote": at })).collect::<Vec<_>>(),
            "laneUrl": self.lane_url,
            "rippleJobUrls": self.ripple_urls,
            "git": git,
            "timingsMs": timings,
            "rolledBack": self.rollback,
            "event": self.event,
            "action": self.action,
            "changeRequest": self.change_request.as_ref().map(|c| serde_json::json!({ "result": c.result, "number": c.number, "url": c.url, "note": c.note })),
            "ripple": self.build.as_ref().map(report::Build::to_json),
            "localBuild": self.local_build.as_ref().map(report::LocalBuild::to_json),
            "api": self.api.iter().map(|(id, (bump, line))| serde_json::json!({ "id": id, "bump": bump, "summary": line })).collect::<Vec<_>>(),
            "apiBase": self.api_base,
            "impact": self.impact,
            "impactNote": self.impact_note,
            "laneSync": self.lane_sync.as_ref().map(LaneSync::to_json),
        })
    }

    /// The run's summary table; `details`: with the build's results and failures (the pull request's report has
    /// them already when it comes first).
    fn markdown(&self, details: bool) -> String {
        let icon = match self.status {
            "failed" => "❌",
            "success" => "✅",
            _ => "➖",
        };
        let code = |v: &[Released]| {
            v.iter()
                .map(|r| format!("`{}`", r.label()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut rows: Vec<(String, String)> = Vec::new();
        if let Some(l) = &self.lane {
            rows.push((
                "Lane".into(),
                match &self.lane_url {
                    Some(u) => format!("[`{l}`]({u})"),
                    None => format!("`{l}`"),
                },
            ));
        }
        if let Some(e) = &self.event {
            rows.push((
                "Event".into(),
                format!("`{e}` → {}", self.action.unwrap_or("nothing")),
            ));
        }
        if let Some(l) = &self.lane_sync {
            rows.push(("Lane sync".into(), l.text.clone()));
        }
        let verb = if self.verb() == "tagged" {
            "Tagged"
        } else {
            "Snapped"
        };
        if self.releases() {
            rows.push((
                verb.into(),
                if self.components.is_empty() {
                    "nothing".into()
                } else {
                    code(&self.components)
                },
            ));
        }
        if !self.dependents.is_empty() {
            rows.push(("Dependents".into(), code(&self.dependents)));
        }
        // what the changes mean for consumers
        if !self.api.is_empty() {
            rows.push((
                match &self.api_base {
                    Some(b) => format!("API (vs {b})"),
                    None => "API".into(),
                },
                self.api
                    .iter()
                    .map(|(id, (bump, line))| {
                        format!("{} `{id}` {}", api_icon(bump), line.replace('|', "\\|"))
                    })
                    .collect::<Vec<_>>()
                    .join("<br>"),
            ));
        }
        if self.releases() || !self.exported.is_empty() {
            rows.push((
                "Exported to".into(),
                if self.exported.is_empty() {
                    "nothing".into()
                } else {
                    self.exported
                        .iter()
                        .map(|(s, at)| format!("`{s}` ({at})"))
                        .collect::<Vec<_>>()
                        .join(", ")
                },
            ));
        }
        for u in &self.ripple_urls {
            rows.push(("Ripple CI".into(), format!("[{u}]({u})")));
        }
        if let Some(l) = &self.local_build {
            rows.push(("Built in CI".into(), l.line()));
        }
        if let Some(b) = self
            .build
            .as_ref()
            .filter(|b| self.local_build.is_none() || b.build.job.is_some())
        {
            rows.push((
                "Ripple build".into(),
                match &b.build.url {
                    Some(u) => format!("[{}]({u})", b.line()),
                    None => b.line(),
                },
            ));
        }
        if let Some(c) = &self.change_request {
            rows.push((
                "Change request".into(),
                match &c.url {
                    Some(u) => format!("[{}]({u})", c.line()),
                    None => c.line(),
                },
            ));
        }
        if let Some(g) = self.git_line() {
            rows.push(("Git".into(), g));
        }
        if let Some(r) = &self.rollback {
            rows.push(("Rolled back".into(), r.clone()));
        }
        rows.push(("Timings".into(), self.timings_line()));
        let mut md = format!(
            "### bitx ci {} · {icon} {}\n\n| | |\n|---|---|\n",
            self.command, self.status
        );
        for (k, v) in rows {
            md.push_str(&format!(
                "| {k} | {} |\n",
                v.replace('|', "\\|").replace('\n', " ")
            ));
        }
        if let Some(e) = self.error.as_ref().filter(|_| details) {
            md.push_str(&format!("\n```\n{}\n```\n", e.replace("```", "'''")));
        }
        if !details {
            md.push('\n');
            return md;
        }
        if let Some(l) = &self.local_build {
            // the build's results per env, its failed components with their first error (workspace-relative)
            let notes = ws()
                .map(|w| bit_core::ci_format::build_annotations(&w, &l.report.tasks, l.loose))
                .unwrap_or_default();
            md.push_str(&format!(
                "\n#### Build\n\n{}",
                bit_core::ci_format::build_markdown(&l.report.tasks, &notes, l.loose)
            ));
            md.push_str(&l.failure_details(None));
        }
        if let Some(b) = &self.build {
            md.push_str(&report::failure_details(b));
        }
        md.push('\n');
        md
    }

    /// The CI's job summary (GitHub's `$GITHUB_STEP_SUMMARY`, Azure's uploaded summary, a Buildkite annotation): a
    /// pull request's run starts with the report its comment has, whether or not it could be posted.
    fn write_step_summary(&self) {
        let mut md = String::new();
        // a comment or check run that couldn't be posted (after its retries): said first, the job stays green
        for f in report::post_failures() {
            md.push_str(&format!("> ⚠️ {}\n\n", f.replace('\n', " ")));
        }
        if self.pull.is_some() {
            let none = report::Build {
                build: report::Job::none(report::BuildState::NoJob, "no Ripple CI build"),
                simulation: None,
                comment: None,
                check: None,
            };
            let b = self.build.as_ref().unwrap_or(&none);
            md.push_str(
                report::markdown(self, b, self.error.as_deref())
                    .replacen(report::MARKER, "", 1)
                    .trim_start(),
            );
            md.push('\n');
        }
        md.push_str(&self.markdown(self.pull.is_none()));
        bit_core::ci_format::summary(&report::redact(&md));
    }
}

/// `--json`: stdout carries only the result document, so the run's human output goes to stderr meanwhile (stdout
/// pointed at stderr, put back when dropped): on Unix the descriptor (`dup2`), on Windows the process's standard
/// handle, which Rust's stdout and spawned children look up on each use.
struct StdoutToStderr(
    #[cfg(unix)] libc::c_int,
    #[cfg(windows)] *mut std::ffi::c_void,
);

#[cfg(windows)]
mod std_handles {
    pub const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    pub const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
        pub fn SetStdHandle(which: u32, handle: *mut std::ffi::c_void) -> i32;
    }
}

impl StdoutToStderr {
    fn start() -> Option<Self> {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        #[cfg(unix)]
        {
            let saved = unsafe { libc::dup(1) };
            if saved < 0 || unsafe { libc::dup2(2, 1) } < 0 {
                return None;
            }
            Some(StdoutToStderr(saved))
        }
        #[cfg(windows)]
        unsafe {
            use std_handles::*;
            let saved = GetStdHandle(STD_OUTPUT_HANDLE);
            let err = GetStdHandle(STD_ERROR_HANDLE);
            if err.is_null() || err as isize == -1 || SetStdHandle(STD_OUTPUT_HANDLE, err) == 0 {
                return None;
            }
            Some(StdoutToStderr(saved))
        }
        #[cfg(not(any(unix, windows)))]
        None
    }
}

impl Drop for StdoutToStderr {
    fn drop(&mut self) {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        #[cfg(unix)]
        unsafe {
            libc::dup2(self.0, 1);
            libc::close(self.0);
        }
        #[cfg(windows)]
        unsafe {
            std_handles::SetStdHandle(std_handles::STD_OUTPUT_HANDLE, self.0);
        }
    }
}

// ------------------------------------------------------------------------------------------------------------------
// rollback

/// The workspace as a ci run found it, captured before the run changes it. On a failure the run's snaps are reset,
/// the lanes it made removed, the original lane checked out and the files written back byte for byte: a rerun
/// behaves like the first run. Once the export succeeded nothing is rolled back - the remote has the versions.
struct Rollback {
    lane: Option<LaneId>,
    /// the local lanes before the run
    lanes: std::collections::HashSet<String>,
    /// `.bitmap`, `bit.lock` (and manifest mode's lane state): their bytes, None when missing
    files: Vec<(std::path::PathBuf, Option<Vec<u8>>)>,
    /// the workspace components' package.json in node_modules: snap and switch write their versions there
    packages: Vec<(std::path::PathBuf, Vec<u8>)>,
    /// the component files, captured before a step that checks files out: (rootDir, nested rootDirs, files)
    sources: Option<Vec<ComponentSources>>,
    /// what the run snapped or tagged
    snapped: Vec<bit_core::models::ComponentId>,
    exported: bool,
    /// the remote lane the run deleted before its export (a remote change that can't be undone)
    remote_lane_deleted: Option<LaneId>,
}

struct ComponentSources {
    root_dir: String,
    nested: Vec<String>,
    files: Vec<(std::path::PathBuf, Vec<u8>)>,
}

impl Rollback {
    fn capture(ws: &Workspace) -> Result<Self> {
        let bitmap = ws.bitmap()?;
        let mut paths = vec![
            ws.root.join(bit_core::workspace::BITMAP),
            ws.root.join(bit_core::workspace::manifest::LOCK),
        ];
        for (p, _) in ws.bitmap_files(&bitmap)? {
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
        let files = paths
            .into_iter()
            .map(|p| (p.clone(), std::fs::read(&p).ok()))
            .collect();
        let packages = bitmap
            .entries
            .iter()
            .filter_map(|e| {
                let p = ws
                    .root
                    .join("node_modules")
                    .join(bit_core::deps::detect::component_package_name(&e.id()))
                    .join("package.json");
                std::fs::read(&p).ok().map(|b| (p, b))
            })
            .collect();
        let lanes = bit_core::lanes::list(ws, false)?
            .0
            .into_iter()
            .filter_map(|l| l.id)
            .map(|l| l.to_string())
            .collect();
        Ok(Rollback {
            lane: bitmap.lane_id().and_then(|l| LaneId::parse(&l)),
            lanes,
            files,
            packages,
            sources: None,
            snapped: Vec::new(),
            exported: false,
            remote_lane_deleted: None,
        })
    }

    /// The component files too, before a step that checks files out (a switch to a remote lane, checkout head).
    fn capture_sources(&mut self, ws: &Workspace) -> Result<()> {
        let ignore = bit_core::workspace::files::WorkspaceIgnore::new(&ws.root, false)?;
        let dirs: Vec<String> = ws
            .bitmap()?
            .entries
            .iter()
            .map(|e| e.root_dir().to_string())
            .collect();
        let mut out = Vec::new();
        for d in dirs
            .iter()
            .filter(|d| d.as_str() != bit_core::workspace::files::WORKSPACE_ROOT_DIR)
        {
            let prefix = format!("{d}/");
            let nested: Vec<String> = dirs
                .iter()
                .filter(|x| x.starts_with(&prefix))
                .cloned()
                .collect();
            let mut files = Vec::new();
            for f in
                bit_core::workspace::files::component_files(&ignore, d, &nested).unwrap_or_default()
            {
                files.push((f.abs.clone(), std::fs::read(&f.abs)?));
            }
            out.push(ComponentSources {
                root_dir: d.clone(),
                nested,
                files,
            });
        }
        self.sources = Some(out);
        Ok(())
    }

    /// Put the workspace back; a description of what was done, for the summary.
    fn roll_back(&self, st: &Style) -> String {
        section(st, "↩️  Rolling Back");
        if self.exported {
            note(
                st,
                "the export succeeded: nothing to roll back (the remote has the new versions)",
            );
            return "no - the export had succeeded".into();
        }
        let mut failed: Vec<&str> = Vec::new();
        let mut step = |what: &'static str, r: Result<()>| {
            if let Err(e) = r {
                println!(" {} rolling back {what} failed: {e:#}", st.yellow("⚠"));
                failed.push(what);
            }
        };
        step("the snaps", self.reset_snaps(st));
        step("the lane", self.switch_back(st));
        step("the run's lanes", self.remove_new_lanes(st));
        step("the workspace files", self.restore_files());
        if self.sources.is_some() {
            step("the component files", self.restore_sources());
        }
        if let Some(l) = &self.remote_lane_deleted {
            note(st, &format!("the remote lane {l} was deleted before the failed export: the next run exports it again"));
        }
        if failed.is_empty() {
            println!(
                " {} workspace restored: nothing exported, local snaps reset, back on {}",
                st.green("✓"),
                self.lane
                    .as_ref()
                    .map(|l| format!("lane {l}"))
                    .unwrap_or_else(|| "main".into())
            );
            "yes - the workspace is as before the run".into()
        } else {
            format!("partially - {} failed", failed.join(", "))
        }
    }

    /// The run's snaps and tags undone (`bitx reset`), on the lane they were made on.
    fn reset_snaps(&self, st: &Style) -> Result<()> {
        if self.snapped.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = self.snapped.iter().map(|c| c.to_string()).collect();
        match bit_core::reset::reset_with(&ws()?, &ids, false, true, true) {
            Ok(r) => note(
                st,
                &format!(
                    "reset {} local snap{}",
                    r.reset.len(),
                    if r.reset.len() == 1 { "" } else { "s" }
                ),
            ),
            Err(e) if format!("{e:#}").contains("nothing to reset") => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }

    fn switch_back(&self, st: &Style) -> Result<()> {
        if current_lane()? == self.lane {
            return Ok(());
        }
        let target = self
            .lane
            .as_ref()
            .map(|l| l.to_string())
            .unwrap_or_else(|| "main".into());
        bit_core::switch::switch(
            &ws()?,
            &Remote::new(),
            &switch_options(&target, false, true),
        )?;
        note(st, &format!("switched back to {target}"));
        Ok(())
    }

    /// The temporary lane (or what it was renamed to), a lane `--keep-lane` created or fetched.
    fn remove_new_lanes(&self, st: &Style) -> Result<()> {
        let w = ws()?;
        let (lanes, current) = bit_core::lanes::list(&w, false)?;
        let new: Vec<String> = lanes
            .into_iter()
            .filter_map(|l| l.id)
            .filter(|l| Some(l) != current.as_ref())
            .map(|l| l.to_string())
            .filter(|l| !self.lanes.contains(l))
            .collect();
        if !new.is_empty() {
            bit_core::lanes::remove(&w, &new, true)?;
            note(
                st,
                &format!(
                    "removed local lane{} {}",
                    if new.len() == 1 { "" } else { "s" },
                    new.join(", ")
                ),
            );
        }
        Ok(())
    }

    fn restore_files(&self) -> Result<()> {
        for (p, bytes) in &self.files {
            match bytes {
                Some(b) if std::fs::read(p).ok().as_ref() != Some(b) => {
                    std::fs::write(p, b).with_context(|| format!("writing {}", p.display()))?
                }
                None if p.exists() => {
                    std::fs::remove_file(p).with_context(|| format!("removing {}", p.display()))?
                }
                _ => {}
            }
        }
        for (p, b) in &self.packages {
            if std::fs::read(p).ok().as_ref() != Some(b) {
                if let Some(dir) = p.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(p, b).with_context(|| format!("writing {}", p.display()))?;
            }
        }
        Ok(())
    }

    /// Each component's files as captured: changed ones written back, ones the run added removed.
    fn restore_sources(&self) -> Result<()> {
        let w = ws()?;
        let ignore = bit_core::workspace::files::WorkspaceIgnore::new(&w.root, false)?;
        for c in self.sources.iter().flatten() {
            for f in bit_core::workspace::files::component_files(&ignore, &c.root_dir, &c.nested)
                .unwrap_or_default()
            {
                if !c.files.iter().any(|(p, _)| *p == f.abs) {
                    std::fs::remove_file(&f.abs)
                        .with_context(|| format!("removing {}", f.abs.display()))?;
                }
            }
            for (p, b) in &c.files {
                if std::fs::read(p).ok().as_ref() != Some(b) {
                    if let Some(dir) = p.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    std::fs::write(p, b).with_context(|| format!("writing {}", p.display()))?;
                }
            }
        }
        Ok(())
    }
}

/// `git <args>` in the current directory: its trimmed stdout, or its stderr as the error.
fn git(args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        // (some failures say why on stdout only)
        let (stderr, stdout) = (
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout),
        );
        let why = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        bail!("git {} failed: {why}", args.join(" "));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `refs/pull/N`-style checkouts (CircleCI's `pull/123`): not a branch name a lane can come from.
fn is_pull_request_ref(branch: &str) -> bool {
    let rest = branch.strip_prefix("pull/");
    rest.is_some_and(|r| {
        let (n, tail) = r.split_once('/').unwrap_or((r, ""));
        !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
            && matches!(tail, "" | "head" | "merge")
    })
}

/// The pull request's branch: GitHub Actions' GITHUB_HEAD_REF, else git's current branch, else CircleCI's.
fn branch_name() -> Result<String> {
    if let Ok(b) = std::env::var("GITHUB_HEAD_REF") {
        if !b.is_empty() {
            return Ok(b);
        }
    }
    let current = git(&["branch", "--show-current"]).unwrap_or_default();
    if !current.is_empty() && !is_pull_request_ref(&current) {
        return Ok(current);
    }
    if let Ok(b) = std::env::var("CIRCLE_BRANCH") {
        if !b.is_empty() && !is_pull_request_ref(&b) {
            return Ok(b);
        }
    }
    if current.is_empty() {
        bail!("Failed to get branch name: git is on no branch (a detached HEAD) - pass the lane with --lane");
    }
    Ok(current)
}

/// legacy's lane id for a branch: `<defaultScope>/<branch>`, `/` and `.` as `-`, lower case.
fn lane_for_branch(ws: &Workspace, branch: &str) -> Result<String> {
    let scope = ws.default_scope()?.ok_or_else(|| {
        anyhow!("the workspace has no defaultScope (workspace.jsonc) to name the lane in")
    })?;
    Ok(format!(
        "{scope}/{}",
        branch.replace(['/', '.'], "-").to_lowercase()
    ))
}

/// The last commit's message: subject, and the body after a blank line.
fn commit_message(rev: &str) -> Option<String> {
    let subject = git(&["log", "-1", "--format=%s", rev])
        .ok()
        .filter(|s| !s.is_empty())?;
    let body = git(&["log", "-1", "--format=%b", rev]).unwrap_or_default();
    Some(if body.is_empty() {
        subject
    } else {
        format!("{subject}\n\n{body}")
    })
}

/// A `[skip-tasks: A,B]` token in the message: the task names, and the message without it (legacy).
fn extract_skip_tasks(message: &str) -> (Vec<String>, String) {
    let lower = message.to_lowercase();
    let Some(start) = lower.find("[skip-tasks:") else {
        return (Vec::new(), message.to_string());
    };
    let Some(len) = message[start..].find(']') else {
        return (Vec::new(), message.to_string());
    };
    let token = &message[start..start + len + 1];
    let tasks = token["[skip-tasks:".len()..token.len() - 1]
        .split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let cleaned = message.replacen(token, "", 1);
    let mut out = String::new();
    for c in cleaned.chars() {
        if (c == ' ' || c == '\t') && out.ends_with([' ', '\t']) {
            continue;
        }
        out.push(c);
    }
    (tasks, out.trim().to_string())
}

/// A branch name git takes as a branch (never an option, a revision expression or a path trick).
fn valid_branch(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && !name.contains(['~', '^', ':', '?', '*', '[', '\\', ' '])
        && !name.ends_with('/')
        && !name.ends_with(".lock")
}

/// The repository's default branch: origin/HEAD, else what origin says, else `main`/`master` among its branches.
fn default_branch(st: &Style) -> String {
    if let Ok(r) = git(&["symbolic-ref", "refs/remotes/origin/HEAD"]) {
        if let Some(b) = r
            .strip_prefix("refs/remotes/origin/")
            .filter(|b| valid_branch(b))
        {
            return b.to_string();
        }
    }
    if let Ok(r) = git(&["ls-remote", "--symref", "origin", "HEAD"]) {
        if let Some(b) = r
            .lines()
            .find_map(|l| l.strip_prefix("ref: refs/heads/"))
            .and_then(|l| l.split('\t').next())
            .filter(|b| valid_branch(b))
        {
            return b.to_string();
        }
    }
    if let Ok(r) = git(&["branch", "-r"]) {
        let names: Vec<&str> = r.lines().map(str::trim).collect();
        if names.contains(&"origin/main") {
            return "main".into();
        }
        if names.contains(&"origin/master") {
            return "master".into();
        }
    }
    println!(
        "   {}",
        st.yellow("Unable to detect default branch, using 'master'")
    );
    "master".into()
}

/// `bitx ci run` installs the workspace's dependencies before its first status (unless `--skip-install`)
/// `bitx ci run` fetches the objects of the versions .bitmap names before its first status (a fresh runner has none)
pub(crate) static IMPORT_FIRST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(crate) static INSTALL_FIRST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// A dry run writes nothing, bit.lock included: the status blocks don't settle bit.lock's released soft tags first.
pub(crate) static DRY_RUN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The soft tags this run found already released (`id@version`): the release of this commit, made by an earlier
/// attempt of the run (a rerun) - what a rerun's Ripple CI check matches a job against.
pub(crate) static SETTLED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn record_settled(settled: &[(bit_core::models::ComponentId, String)]) {
    if let Ok(mut s) = SETTLED.lock() {
        for (id, v) in settled {
            let x = format!("{id}@{v}");
            if !s.contains(&x) {
                s.push(x);
            }
        }
    }
}

/// The exported components whose .bitmap version the local scope doesn't have, as `id@version`.
pub(crate) fn missing_bitmap_objects() -> Result<Vec<String>> {
    let ws = ws()?;
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let mut out = Vec::new();
    for e in ws
        .bitmap()?
        .entries
        .iter()
        .filter(|e| !e.is_new() && !e.scope().is_empty())
    {
        let v = e.version().to_string();
        if v.is_empty() {
            continue;
        }
        let id = e.id().to_string();
        let cid = bit_core::models::ComponentId::parse(&id).0;
        let have = bit_core::models::ModelComponent::load(&repo, &cid)
            .ok()
            .flatten()
            .and_then(|m| m.resolve(&v))
            .is_some_and(|h| repo.has(&h));
        if !have {
            out.push(format!("{id}@{v}"));
        }
    }
    Ok(out)
}

/// How a failed verification's error starts (its issues follow, a line each).
pub(crate) const VERIFY_FAILED: &str = "Workspace status verification failed";

/// At most this many components' issues in a failed verification's error (the pull request's comment shows it).
const MAX_VERIFY_ISSUES: usize = 20;

/// What fails a verification, one component a line (`acme.shop/cart: main file removed`), at most
/// [`MAX_VERIFY_ISSUES`] then how many more: its snap/tag blockers (`strict`: its warnings too). Empty: it passes.
fn verify_issues(report: &bit_core::status::StatusReport, strict: bool) -> Vec<String> {
    let mut lines: Vec<String> = report
        .components
        .iter()
        .filter_map(|s| {
            let mut what: Vec<String> = s
                .issue_list()
                .iter()
                .map(|(t, d)| {
                    if d.is_empty() {
                        crate::pretty::issue_name(t).to_string()
                    } else {
                        format!("{}: {}", crate::pretty::issue_name(t), d.join(", "))
                    }
                })
                .collect();
            if strict {
                what.extend(
                    s.warnings
                        .iter()
                        .map(|w| crate::pretty::issue_name(w).to_string()),
                );
            }
            (!what.is_empty()).then(|| format!("{}: {}", s.id, what.join(" · ")))
        })
        .collect();
    if lines.len() > MAX_VERIFY_ISSUES {
        let more = lines.len() - MAX_VERIFY_ISSUES;
        lines.truncate(MAX_VERIFY_ISSUES);
        lines.push(format!(
            "… and {more} more component{}",
            if more == 1 { "" } else { "s" }
        ));
    }
    lines
}

/// The workspace status, printed; an error when it has snap/tag blockers (`strict`: any issue or warning). In a
/// `bitx ci run`, the dependencies are installed first (once).
fn verify_status(st: &Style, strict: bool) -> Result<bit_core::status::StatusReport> {
    // manifest mode: bit.lock's soft tags a release pull request's merge released (it isn't committed back) settled
    // first - else the status below reads the released versions as changes, "behind" and soft-tagged; and before
    // the import, which would list the versions bit.lock had before the release as the current ones (the settle fetches
    // the released versions' objects itself)
    if ws()?.is_manifest_mode() && !DRY_RUN.load(std::sync::atomic::Ordering::Relaxed) {
        let settled = bit_core::snap::settle_soft_tags(&ws()?, Some(&Remote::new()))?;
        if !settled.is_empty() {
            record_settled(&settled);
            note(
                st,
                &format!(
                    "{} soft tag(s) already released: {}",
                    settled.len(),
                    settled
                        .iter()
                        .map(|(id, v)| format!("{id}@{v}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
    }
    if IMPORT_FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) {
        // a fresh runner's scope lacks the objects of the versions .bitmap names (exported by an earlier run): status
        // would report them as pending import. Fetched first, as legacy's install imports what .bitmap is ahead of
        let missing = missing_bitmap_objects()?;
        if !missing.is_empty() {
            section(st, "📥 Importing the workspace's exported versions");
            crate::remote_cmds::import_with(missing, None, true, false, false, true, false)?;
        }
    }
    if INSTALL_FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) {
        section(st, "📦 Installing dependencies");
        crate::remote_cmds::install_prefetching(false, false, false, false, false, false, &[])?;
    }
    section(st, "📊 Workspace Status");
    let ws = ws()?;
    let started = Instant::now();
    let report = bit_core::status::status(&ws)?;
    let name = ws
        .root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let opts = crate::pretty::Options {
        verbose: false,
        all: false,
        warnings: strict,
    };
    print!(
        "{}",
        crate::pretty::render(&report, &name, started.elapsed(), &opts, st)
    );
    let issues = verify_issues(&report, strict);
    if !issues.is_empty() {
        bail!("{VERIFY_FAILED}\n{}", issues.join("\n"));
    }
    println!(" {} {}", st.green("✓"), "workspace status is correct");
    Ok(report)
}

// ------------------------------------------------------------------------------------------------------------------
// verify

pub fn verify() -> Result<()> {
    let st = Style::detect();
    let started = Instant::now();
    verify_status(&st, false)?;
    // legacy's build pipeline: each component built on its own, and its tests
    section(&st, "🔨 Build Process");
    // (its tests run in the next section, every component's)
    // (each component built on its own, as CI and Ripple build it: crates, Python projects and Java modules laid out
    // together in one isolated workspace reusing what the repository compiled; JS components in their capsules)
    crate::remote_cmds::build(&[], None, true, None, None, true, false)?;
    section(&st, "🧪 Tests");
    // every component's tests, like legacy's pipeline (not only the changed ones)
    if !crate::remote_cmds::run_tests(&[], true, None, &Default::default())? {
        // what failed, for the pull request's comment and the job summary (they don't show the tests' output)
        bail!(
            "{}",
            crate::remote_cmds::last_test_failure()
                .unwrap_or_else(|| "tests failed: their output is in the log above".into())
        );
    }
    println!(
        "\n {} {}  {}",
        st.green("✓"),
        st.bold("verified"),
        st.dim(&crate::progress_view::duration(started.elapsed()))
    );
    Ok(())
}

// ------------------------------------------------------------------------------------------------------------------
// --build: the build pipeline in the CI job

/// `--build` and legacy's build-pipeline flags of a ci run.
#[derive(Clone, Copy, Debug, Default)]
pub struct CiBuild {
    pub build: bool,
    /// no tester task
    pub skip_tests: bool,
    /// test failures don't fail the build
    pub loose: bool,
    /// a failed build doesn't stop the export (its failed components go unbuilt)
    pub ignore_build_errors: bool,
}

impl CiBuild {
    /// What the run builds: `--build`, or the `force_local_build` config (as `tag`); a skipped tester task
    /// (`--skip-tasks JestTest`, `teambit.defender/tester`, …) is `--skip-tests`.
    fn resolve(self, skip_tasks: &[String]) -> Self {
        let skips_tester = skip_tasks.iter().any(|t| {
            t.starts_with("teambit.defender/tester")
                || ["JestTest", "MochaTest", "VitestTest", "TestComponents"].contains(&t.as_str())
        });
        CiBuild {
            build: self.build || crate::remote_cmds::force_local_build(),
            skip_tests: self.skip_tests || skips_tester,
            ..self
        }
    }
}

/// `--build`: legacy's whole pipeline on the versions the run just snapped or tagged, before the export - the env's
/// build pipeline, then the snap (`ci pr`) or tag (`ci merge`) pipeline - their artifacts stored in the versions,
/// marked built. A failure fails the run (its rollback undoes the snaps: nothing exported), unless
/// `--ignore-build-errors`.
fn build_in_ci(
    st: &Style,
    sum: &mut Summary,
    versions: &[(bit_core::models::ComponentId, String)],
    b: CiBuild,
    deploy: bit_core::build_pipeline::Deploy,
) -> Result<()> {
    // (a deletion has nothing to build)
    let versions: Vec<(bit_core::models::ComponentId, String)> = versions
        .iter()
        .filter(|(id, _)| {
            !sum.components
                .iter()
                .any(|r| r.removed && r.id == id.to_string())
        })
        .cloned()
        .collect();
    let versions = &versions[..];
    if !b.build || versions.is_empty() {
        return Ok(());
    }
    sum.phase("build");
    section(st, "🔨 Building in this CI job (--build)");
    let pipeline = bit_core::build_pipeline::PipelineOptions {
        deploy: Some(deploy),
        skip_tests: b.skip_tests,
        skip_tasks: sum.skip_tasks.clone(),
        tasks: Vec::new(),
        loose: b.loose,
    };
    let opts = bit_core::local_build::BuildOptions {
        pipeline: Some(pipeline),
        env_compiler: false,
        env_tasks: Default::default(),
    };
    let r =
        crate::remote_cmds::run_local_build(&ws()?, st, versions, &opts, !b.ignore_build_errors)?;
    let failed = r.failed.len();
    let msg = r.error_message(b.loose).unwrap_or_else(|| {
        r.failed
            .iter()
            .map(|(id, why)| format!("{id}: {why}"))
            .collect::<Vec<_>>()
            .join("\n")
    });
    let msg = bit_core::ci_format::workspace_paths(&ws()?, &r.tasks, &msg);
    sum.local_build = Some(report::LocalBuild {
        report: r,
        loose: b.loose,
        tests: opts.tests(),
    });
    if failed == 0 {
        return Ok(());
    }
    if b.ignore_build_errors {
        println!(" {} {}", st.yellow("⚠"), st.dim(&format!("--ignore-build-errors: exporting anyway, {failed} component(s) without their build artifacts")));
        return Ok(());
    }
    bail!(
        "{}\n\n{}",
        bit_core::local_build::condense_for_terminal(&msg),
        bit_core::build_pipeline::show_output_log()
    )
}

// ------------------------------------------------------------------------------------------------------------------
// pr

#[derive(Default)]
pub struct PrOptions {
    pub message: Option<String>,
    pub lane: Option<String>,
    /// the build pipeline in this job (`--build`, `--skip-tests`, `--loose`, `--ignore-build-errors`)
    pub build: CiBuild,
    pub strict: bool,
    pub dry_run: bool,
    pub keep_lane: bool,
    pub skip_cleanup: bool,
    pub skip_tasks: Option<String>,
    /// the result as JSON on stdout (the run's output on stderr)
    pub json: bool,
    /// then open (or update) the lane's bit.cloud change request
    pub change_request: bool,
    /// then wait for the Ripple CI build and report it on the pull request (its comment and check run)
    pub wait: bool,
    pub wait_timeout: std::time::Duration,
    pub wait_interval: std::time::Duration,
    pub simulate: bool,
    /// `--fail-on`: the API change that fails the pull request's check run
    pub fail_on: FailOn,
    /// `--impact-repo`: repositories that use the workspace's packages, in the pull request's impact
    pub impact_repos: Vec<String>,
    /// `ci run`: the lane mirrors the branch at this commit - created, snapped on top, or reset to the branch as it
    /// is, by what the lane mirrored last (bit_core::lane_mirror); the commit is marked on the lane
    pub mirror: Option<bit_core::lane_mirror::Mirrored>,
    /// a lane not on the remote is re-created under this hash: its change request's (bit.cloud binds a change
    /// request to its lane's hash), so a reopened pull request's change request gets its lane back
    pub recreate_hash: Option<String>,
    /// `ci run --release-mode`: how the default branch releases, for the report's bumps (None: the workspace's)
    pub release_mode: Option<ReleaseMode>,
    /// the pull request's title (`ci run` of a pull request event): a bump keyword in it is the merge commit's
    pub pull_title: Option<String>,
}

/// `ci pr`: the run, then - on a failure after it started changing the workspace - its rollback, and the summary.
pub fn pr(opts: PrOptions) -> Result<()> {
    let redirect = if opts.json {
        StdoutToStderr::start()
    } else {
        None
    };
    let st = Style::detect();
    let mut sum = Summary::new("pr");
    sum.fail_on = opts.fail_on;
    sum.impact_repos = opts.impact_repos.clone();
    let mut guard = None;
    let mut r = run_pr(&st, &opts, &mut sum, &mut guard);
    if r.is_ok() && opts.change_request {
        sum.phase("change request");
        r = run::change_request_for_pr(&st, &mut sum, opts.dry_run);
    }
    let ran = r.is_ok();
    if opts.wait {
        sum.pull = Some(pull_target(&sum));
        let report_opts = ReportOptions {
            wait: true,
            timeout: opts.wait_timeout,
            interval: opts.wait_interval,
            simulate: opts.simulate,
            dry_run: opts.dry_run,
            no_export: false,
        };
        r = report::report(&st, r, &mut sum, &report_opts);
    }
    // a failed Ripple CI build fails the run after the export: nothing to roll back
    finish_run(
        &st,
        r,
        &mut sum,
        guard.as_ref().filter(|_| !ran),
        redirect,
        opts.json,
    )
}

/// `ci pr --wait`'s pull request: the git context's (a pull request event's), else the CI event's (a provider whose
/// context is behind its switch), else the checkout's commit.
fn pull_target(sum: &Summary) -> report::PullTarget {
    let env = |k: &str| std::env::var(k).ok();
    match (
        &sum.git,
        bit_core::ci_event::detect(&env)
            .filter(|d| d.provider != "github")
            .map(|d| d.event),
    ) {
        (Some(g), _) => report::PullTarget {
            number: g.pr_number,
            head_sha: Some(g.sha.clone()),
        },
        (None, Some(bit_core::ci_event::Event::PullRequest { pull, .. }))
            if pull.number.is_some() =>
        {
            report::PullTarget {
                number: pull.number,
                head_sha: pull.head_sha.or_else(|| sum.sha.clone()),
            }
        }
        (None, _) => report::PullTarget {
            number: None,
            head_sha: sum.sha.clone().or_else(|| git(&["rev-parse", "HEAD"]).ok()),
        },
    }
}

/// The run's error printed and rolled back, then its summary; the run's result.
fn finish_run(
    st: &Style,
    r: Result<()>,
    sum: &mut Summary,
    guard: Option<&Rollback>,
    redirect: Option<StdoutToStderr>,
    json_out: bool,
) -> Result<()> {
    if let Err(e) = &r {
        // (outside any collapsed CI group)
        bit_core::ci_format::end_group();
        println!(" {} {e:#}", st.red("✖"));
        match guard {
            // (a merge's tags queued: bit.cloud completes the export with these very versions - undoing them would leave
            // this workspace without what bit.cloud ends up with. A pull request's lane is rolled back as after any
            // failure - the workspace back where it was; its lane comes from bit.cloud once it completed the export)
            Some(_) if is_export_queued(e) && sum.lane.as_deref() == Some("main") => sum.rollback = Some("no - bit.cloud queued the export: its versions are kept, bit.cloud completes it".into()),
            Some(g) => {
                sum.phase("rollback");
                let done = g.roll_back(st);
                sum.rollback = Some(if is_export_queued(e) { format!("{done} (bit.cloud completes the queued export of the lane)") } else { done });
            }
            None => {}
        }
    }
    sum.finish(&r);
    sum.print(st);
    sum.write_step_summary();
    drop(redirect);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&sum.to_json())?);
    }
    // printed above, and in the summary: main doesn't print it again
    r.map_err(|e| anyhow::Error::new(AlreadyPrinted(format!("{e:#}"))))
}

/// A failed command's error it printed itself: the process exits 1 without printing it again.
#[derive(Debug)]
pub struct AlreadyPrinted(pub String);

impl std::fmt::Display for AlreadyPrinted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AlreadyPrinted {}

fn run_pr(
    st: &Style,
    opts: &PrOptions,
    sum: &mut Summary,
    guard: &mut Option<Rollback>,
) -> Result<()> {
    DRY_RUN.store(opts.dry_run, std::sync::atomic::Ordering::Relaxed);
    // (`ci pr --dry-run` is legacy's: everything but the export - its snaps stay local. `ci run --dry-run` writes
    // nothing: it turns read-only mode on for the whole run)
    let started = Instant::now();
    let ws0 = ws()?;
    let lane_str = match &opts.lane {
        Some(l) => l.clone(),
        None => lane_for_branch(&ws0, &branch_name()?)?,
    };
    let lane = LaneId::parse(&lane_str)
        .filter(|l| !l.scope.is_empty())
        .ok_or_else(|| anyhow!("\"{lane_str}\" isn't a lane id (scope/name)"))?;
    // an export to bit.cloud without a token fails now, before any install or work (a dry run exports nothing)
    if !opts.dry_run {
        token::require(&ws0, &[&lane.scope])?;
    }
    let message = match &opts.message {
        Some(m) => m.clone(),
        None => commit_message("HEAD")
            .ok_or_else(|| anyhow!("Failed to get commit message - pass one with --message"))?,
    };
    // the build's tasks to skip: the flag's and the message's (legacy); without `--build` they're Ripple CI's, which
    // bitx doesn't pass on, so they only go into the log
    let (msg_skip, message) = extract_skip_tasks(&message);
    let mut skip: Vec<String> = opts
        .skip_tasks
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    for t in &msg_skip {
        if !skip.contains(t) {
            skip.push(t.clone());
        }
    }
    println!(
        " {} {}  {}",
        st.bold(bit_core::cmds!("{BIT} ci pr")),
        st.dim("·"),
        st.dim(&format!("lane {lane}"))
    );
    if !msg_skip.is_empty() {
        note(
            st,
            &format!(
                "Skipping tasks from commit message: {}",
                msg_skip.join(", ")
            ),
        );
    }
    let build = opts.build.resolve(&skip);
    if !skip.is_empty() && !build.build {
        note(
            st,
            &format!(
                "skip tasks: {} (Ripple CI's build tasks - bitx runs none locally)",
                skip.join(", ")
            ),
        );
    }
    sum.skip_tasks = skip;
    let original = ws0.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l));
    sum.lane = Some(lane.to_string());
    let git = git_context(st, GitEvent::Pr, false);
    sum.set_git(git.clone());
    sum.phase("status");
    let verified = verify_status(st, opts.strict)?;
    // the components' latest objects (nothing written)
    sum.phase("import");
    section(st, "📥 Importing");
    import_current_objects()?;
    // whether the status above may be out of date: soft tags settled, released packages imported, objects it lacked
    let mut stale = verified.components.iter().any(|c| c.import_pending);
    // manifest mode: soft tags a release pull request's merge released (bit.lock isn't committed back) are the
    // current versions - else the branch's lane would snap every released component again, and its deletions
    if !opts.dry_run && ws()?.is_manifest_mode() {
        // packages released before that bit.lock doesn't track (one added back after its deletion, a fresh repo of
        // released packages): their scope's versions, as the merge reads them - so the lane snaps what it will tag
        stale |= !bit_core::impact::import_untagged_releases(&ws()?, &Remote::new()).is_empty();
        let settled = bit_core::snap::settle_soft_tags(&ws()?, Some(&Remote::new()))?;
        stale |= !settled.is_empty();
        if !settled.is_empty() {
            record_settled(&settled);
            note(
                st,
                &format!(
                    "{} soft tag(s) already released: {}",
                    settled.len(),
                    settled
                        .iter()
                        .map(|(id, v)| format!("{id}@{v}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
    }
    // what merging the pull request releases, read before the lane changes the workspace (a pull request only: a
    // `ci pr` outside one has no merge to preview)
    if let Some(base) = git.as_ref().and_then(|g| g.base_branch.clone()) {
        let w = ws()?;
        let release_pr = release::mode(&w, opts.release_mode).ok() == Some(ReleaseMode::Pr);
        // (the status verify read, unless the import or the settle changed what it would say)
        let fresh;
        let report = if stale {
            fresh = bit_core::status::status(&w);
            fresh.as_ref().ok()
        } else {
            Some(&verified)
        };
        let base_commit = pull_request_base(&w.root, &base);
        // (the release pull request's mode: main's bit.lock lags its releases - only what the branch changes since
        // it forked goes on its lane)
        if release_pr && w.is_manifest_mode() {
            sum.branch_scope = base_commit
                .as_deref()
                .and_then(|b| BranchScope::read(&w, b));
        }
        match report {
            Some(r) => {
                let mut preview = MergePreview::read(&w, r, base_commit.as_deref(), opts.pull_title.as_deref(), release_pr);
                // (one whose files are main's released head's: main's change, released - else it's snapped, and listed)
                if let Some(sc) = sum.branch_scope.as_ref().filter(|sc| !sc.dependencies_changed) {
                    let repo = bit_core::repo::Repository::open(&w.scope_path).ok();
                    let bitmap = w.bitmap().ok();
                    let at_released = |id: &bit_core::models::ComponentId| -> bool {
                        let (Some(repo), Some(bitmap)) = (repo.as_ref(), bitmap.as_ref()) else { return false };
                        let Some(e) = bitmap.entries.iter().find(|e| e.id() == *id) else { return false };
                        let Some(head) = bit_core::models::ModelComponent::load(repo, id).ok().flatten().and_then(|m| m.head().or_else(|| m.latest_tag().map(|(_, h)| h))) else { return false };
                        bit_core::import::deleted_state(repo, &head) == Some(false) && bit_core::snap::files_match_version(&w.root, e.root_dir(), repo, &head)
                    };
                    preview.changed.retain(|id| !sc.unchanged.iter().any(|u| u.to_string() == *id && at_released(u)));
                }
                // a recovery the branch didn't make (main's, pending its release, merged in) isn't the branch's
                if let Some(sc) = sum.branch_scope.as_ref() {
                    let mains: Vec<String> = preview.recovered.iter().filter(|id| sc.unchanged.iter().any(|u| u.to_string() == **id)).cloned().collect();
                    preview.recovered.retain(|id| !mains.contains(id));
                    preview.changed.retain(|id| !mains.contains(id));
                    preview.mains_recovered.extend(mains);
                }
                sum.merge_preview = Some(preview);
            }
            None => println!(" {} what merging releases couldn't be read: the report's bumps are each component's API change", st.yellow("⚠")),
        }
    }
    // from here the run changes the workspace: a failure puts it back
    let guard = guard.insert(Rollback::capture(&ws()?)?);
    sum.phase("lane");
    section(st, "🔄 Lane Management");
    let opts = &PrOptions {
        build,
        skip_tasks: None,
        message: None,
        lane: None,
        impact_repos: Vec::new(),
        mirror: opts.mirror.clone(),
        recreate_hash: opts.recreate_hash.clone(),
        release_mode: opts.release_mode,
        pull_title: opts.pull_title.clone(),
        ..*opts
    };
    if let Some(target) = &opts.mirror {
        pr_mirroring_lane(
            st,
            &lane,
            target,
            &message,
            opts,
            original.as_ref(),
            git.as_ref(),
            sum,
            guard,
        )?;
    } else if opts.keep_lane {
        pr_reusing_lane(
            st,
            &lane,
            &message,
            opts,
            original.as_ref(),
            git.as_ref(),
            sum,
            guard,
        )?;
    } else {
        pr_with_temp_lane(
            st,
            &lane,
            &message,
            opts,
            original.as_ref(),
            git.as_ref(),
            sum,
            guard,
        )?;
    }
    println!(
        "\n {} {}  {}",
        st.green("✓"),
        st.bold("PR command executed successfully"),
        st.dim(&crate::progress_view::duration(started.elapsed()))
    );
    Ok(())
}

/// legacy's `importCurrentObjects`: the objects of the workspace's exported components (nothing written) - a fresh
/// clone's local scope has none of them, and status and snap compare against them.
fn import_current_objects() -> Result<()> {
    let ids: Vec<String> = ws()?
        .bitmap()?
        .entries
        .iter()
        .filter(|e| !e.is_new() && !e.scope().is_empty())
        .map(|e| e.id().to_string())
        .collect();
    if ids.is_empty() {
        println!(
            " {} nothing to import: the workspace has no exported components",
            "·"
        );
        return Ok(());
    }
    crate::remote_cmds::import_with(ids, None, true, false, false, true, false)
}

/// Snap every new and modified component: the snapped (component, Version hash); None when there was nothing to snap.
/// The snaps go into the summary, and into the rollback's reset list.
fn snap_all(
    st: &Style,
    message: &str,
    sum: &mut Summary,
    guard: &mut Rollback,
) -> Result<Option<Vec<(bit_core::models::ComponentId, String)>>> {
    section(st, "📦 Snapping Components");
    let ws = ws()?;
    let t = Instant::now();
    let scope = sum.branch_scope.clone();
    if let Some(sc) = &scope {
        at_main_released_versions(st, &ws, sc)?;
    }
    sum.record_api(&ws, false);
    let prog = crate::progress_view::Progress::start("snap");
    let r = match &scope {
        Some(sc) => {
            bit_core::snap::snap_leaving_out(&ws, message, &sc.unchanged, sc.dependencies_changed)
        }
        None => bit_core::snap::snap(&ws, message, &[]).map(|r| (r, Vec::new())),
    };
    prog.finish();
    let (r, left_out) = r?;
    // main's recovery snapped on the lane anyway (its files aren't main's version): the report says what the lane has
    if let Some(p) = sum.merge_preview.as_mut() {
        for s in r.snapped.iter().filter(|s| !s.auto) {
            let id = s.id.to_string();
            if p.mains_recovered.remove(&id) {
                p.recovered.insert(id.clone());
                p.changed.insert(id);
            }
        }
    }
    if !left_out.is_empty() {
        let ids: Vec<String> = left_out.iter().map(|i| i.to_string()).collect();
        let shown = if ids.len() > 10 {
            format!("{} and {} more", ids[..10].join(", "), ids.len() - 10)
        } else {
            ids.join(", ")
        };
        note(st, &format!("{} component(s) the branch doesn't change since it forked aren't snapped (main's changes, which main's release pull request releases): {shown}", ids.len()));
    }
    guard.snapped.extend(r.snapped.iter().map(|s| s.id.clone()));
    sum.record_released(&r.snapped);
    for (id, why) in &r.skipped {
        println!(" {} {}  {}", st.yellow("⚠"), id, st.dim(why));
    }
    if r.snapped.is_empty() {
        println!(" {} no changes to snap", st.dim("·"));
        return Ok(None);
    }
    let auto = r.snapped.iter().filter(|s| s.auto).count();
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!(
            "snapped {} component{}",
            r.snapped.len(),
            if r.snapped.len() == 1 { "" } else { "s" }
        )),
        st.dim(&format!(
            "{}{}",
            if auto > 0 {
                format!("{auto} dependents · ")
            } else {
                String::new()
            },
            crate::progress_view::duration(t.elapsed())
        ))
    );
    for s in r.snapped.iter().filter(|s| !s.auto).take(12) {
        println!(
            "   {} {}  {}{}",
            st.cyan("◆"),
            s.id,
            st.dim(&s.hash[..7.min(s.hash.len())]),
            if s.removed {
                st.dim(" (deleted)")
            } else {
                String::new()
            }
        );
    }
    Ok(Some(
        r.snapped
            .iter()
            .map(|s| (s.id.clone(), s.hash.clone()))
            .collect(),
    ))
}

/// Export what's staged, with the checkout's git context; `Ok(Err(msg))` for a concurrent-CI conflict (`retryable`),
/// the caller decides. A successful export goes into the summary, and ends what a failure can roll back.
fn export_once(
    st: &Style,
    git: Option<&GitContext>,
    sum: &mut Summary,
    guard: &mut Rollback,
) -> Result<Result<usize, String>> {
    let ws = ws()?;
    let t = Instant::now();
    let prog = crate::progress_view::Progress::start("export");
    let r = bit_core::export::export_with(
        &ws,
        &Remote::new(),
        &bit_core::export::ExportOptions {
            git: git.cloned(),
            busy_wait: Some(busy_wait()),
            ..Default::default()
        },
    );
    prog.finish();
    match r {
        Ok(r) => {
            guard.exported = true;
            sum.record_export(&ws, &r);
            let n: usize = r.by_scope.values().map(|v| v.len()).sum();
            println!(
                " {} {}  {}",
                st.green("✓"),
                st.bold(&format!(
                    "exported {n} component{}",
                    if n == 1 { "" } else { "s" }
                )),
                st.dim(&crate::progress_view::duration(t.elapsed()))
            );
            Ok(Ok(n))
        }
        Err(e) => {
            let msg = format!("{e:#}");
            if is_lane_hash_mismatch(&msg) || is_component_divergence(&msg) {
                return Ok(Err(msg));
            }
            Err(e)
        }
    }
}

/// How long a CI export queued behind another export of its scope is waited out (sent again): 5 minutes, else
/// `BITX_CI_EXPORT_BUSY_WAIT` (seconds).
fn busy_wait() -> std::time::Duration {
    std::time::Duration::from_secs(
        std::env::var("BITX_CI_EXPORT_BUSY_WAIT")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(300),
    )
}

/// Whether a run's error is an export bit.cloud queued behind another of the scope: its objects are pending there,
/// and bit.cloud completes it once the scope is free.
pub(super) fn is_export_queued(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.downcast_ref::<bit_core::remote::ExportQueued>().is_some())
}

/// Whether the checkout changed the workspace's version records (`.bitmap`, `bit.lock`) from what git has.
fn workspace_versions_moved() -> bool {
    git(&["status", "--porcelain", "--", ".bitmap", "bit.lock"]).is_ok_and(|s| !s.trim().is_empty())
}

/// Whether the remote has the lane (asked by name, not every lane).
fn remote_has_lane(lane: &LaneId) -> Result<bool> {
    match Remote::new().list_lanes(&lane.scope, &[lane.to_string()]) {
        Ok(l) => Ok(l.iter().any(|(id, _)| id.name == lane.name)),
        Err(e) if format!("{e:#}").contains("was not found") => Ok(false),
        Err(e) => Err(e.context(format!("Failed to check lane {lane}"))),
    }
}

/// Delete the lane on its remote (legacy's archiveLane); `Ok(false)` when the remote doesn't have it.
fn archive_lane(st: &Style, lane: &LaneId) -> Result<bool> {
    note(st, &format!("archiving lane {lane}"));
    let removed = Remote::new()
        .delete_lanes(std::slice::from_ref(lane), true)
        .with_context(|| format!("Failed to delete remote lane '{lane}'"))?;
    Ok(removed.iter().any(|r| *r == lane.to_string()))
}

/// Back to the lane (or main) the workspace was on, unless `--skip-cleanup`. Whether it switched.
fn restore(st: &Style, original: Option<&LaneId>, skip_cleanup: bool) -> bool {
    section(st, "🔄 Cleanup");
    if skip_cleanup {
        note(
            st,
            "skipping workspace restore (--skip-cleanup): leaving the workspace on the PR lane",
        );
        return false;
    }
    // already there (nothing was snapped, the run went back itself): nothing to switch
    if current_lane().ok().as_ref() == Some(&original.cloned()) {
        return true;
    }
    let target = original
        .map(|l| l.to_string())
        .unwrap_or_else(|| "main".into());
    match ci_switch(st, &target, false) {
        Ok(()) => true,
        Err(e) => {
            println!(" {} cleanup after PR snap failed: {e:#}", st.yellow("⚠"));
            false
        }
    }
}

/// The default flow: snap onto `<lane>-<random>`, then replace the remote lane with it (delete, rename, export). A
/// failure returns at once: the caller's rollback resets the snaps and removes the lane.
#[allow(clippy::too_many_arguments)]
fn pr_with_temp_lane(
    st: &Style,
    lane: &LaneId,
    message: &str,
    opts: &PrOptions,
    original: Option<&LaneId>,
    git: Option<&GitContext>,
    sum: &mut Summary,
    guard: &mut Rollback,
) -> Result<()> {
    let temp = format!("{}-{}", lane.name, random_suffix());
    let temp_id = LaneId {
        scope: lane.scope.clone(),
        name: temp.clone(),
    };
    start_from_an_earlier_runs_lane(st, lane, guard)?;
    let c = bit_core::lane::create(&ws()?, &temp, Some(&lane.scope))?;
    note(
        st,
        &format!("created temporary lane {} (hash: {})", c.id, c.hash),
    );
    sum.phase("snap");
    let Some(snapped) = snap_all(st, message, sum, guard)? else {
        // manifest mode: the remote lane deletes a package this branch has again (deleted in an earlier commit,
        // restored since). Left as it is, merging the lane would delete it: its recovery is snapped on that lane
        // (legacy `bit recover`). Looking for it never fails the run: a problem is said, and the run goes on as before
        if !opts.dry_run && ws()?.is_manifest_mode() {
            match lane_with_restored_packages(st, lane, &temp_id, guard) {
                Ok(None) => {}
                Ok(Some(restored)) => {
                    if restored {
                        note(st, &format!("lane {lane} deletes a package this branch has again: snapping its recovery"));
                        if let Some(snapped) = snap_all(st, message, sum, guard)? {
                            build_in_ci(
                                st,
                                sum,
                                &snapped,
                                opts.build,
                                bit_core::build_pipeline::Deploy::Snap,
                            )?;
                            sum.phase("export");
                            export_with_adopt_on_conflict(
                                st, lane, &snapped, git, None, sum, guard,
                            )?;
                            sum.phase("cleanup");
                            restore(st, original, opts.skip_cleanup);
                            return Ok(());
                        }
                    }
                    sum.status = "no-changes";
                    note(st, "no changes detected");
                    sum.phase("cleanup");
                    restore(st, original, opts.skip_cleanup);
                    return Ok(());
                }
                Err(e) => {
                    println!(" {} couldn't check lane {lane} for deleted packages this branch restored: {}", st.yellow("⚠"), short_reason(&format!("{e:#}")));
                    // back where the run started, the temporary lane gone, whichever step it stopped at
                    sum.status = "no-changes";
                    sum.phase("cleanup");
                    restore(st, original, opts.skip_cleanup);
                    if let Ok(w) = ws() {
                        let _ = bit_core::lanes::remove(&w, &[temp_id.to_string()], true);
                    }
                    return Ok(());
                }
            }
        }
        sum.status = "no-changes";
        note(st, "no changes detected, removing the temporary lane");
        sum.phase("cleanup");
        ci_switch(
            st,
            &original
                .map(|l| l.to_string())
                .unwrap_or_else(|| "main".into()),
            false,
        )?;
        bit_core::lanes::remove(&ws()?, &[temp_id.to_string()], true)?;
        return Ok(());
    };
    build_in_ci(
        st,
        sum,
        &snapped,
        opts.build,
        bit_core::build_pipeline::Deploy::Snap,
    )?;
    if opts.dry_run {
        sum.status = "dry-run";
        println!(
            " {} dry-run: skipping export, lane deletion and rename",
            st.yellow("◌")
        );
        note(st, &format!("temporary lane {temp_id} kept for debugging - remove it with: {BIT} lane remove {temp_id} --silent"));
        sum.phase("cleanup");
        restore(st, original, opts.skip_cleanup);
        return Ok(());
    }
    sum.phase("export");
    section(st, "🔄 Finalizing Lane");
    if remote_has_lane(lane)? {
        note(st, &format!("deleting the existing remote lane {lane}"));
        if !archive_lane(st, lane)? && remote_has_lane(lane)? {
            bail!("unable to delete remote lane {lane}: the remote reports it as \"not found\" when deleting but still lists it. maybe a remote issue on bit.cloud - delete it on bit.cloud before re-running CI");
        }
        guard.remote_lane_deleted = Some(lane.clone());
    }
    // this workspace's copy of the lane from an earlier run is replaced too (a fresh CI clone has none)
    if bit_core::lanes::get(&ws()?, Some(&lane.to_string())).is_ok() {
        bit_core::lanes::remove(&ws()?, &[lane.to_string()], true)?;
    }
    note(st, &format!("renaming lane {temp} to {}", lane.name));
    bit_core::lane::rename(&ws()?, &lane.name, Some(&temp))?;
    // a concurrent CI run pushed the same lane meanwhile: the remote one goes, ours is exported again
    for attempt in 1..=3 {
        match export_once(st, git, sum, guard)? {
            Ok(_) => break,
            Err(msg) if attempt < 3 && is_lane_hash_mismatch(&msg) => {
                println!(" {} export attempt {attempt}/3 hit a lane hash mismatch on {lane} (likely a concurrent CI push): deleting the remote lane and retrying", st.yellow("⚠"));
                archive_lane(st, lane)?;
            }
            Err(msg) => bail!("{msg}"),
        }
    }
    sum.phase("cleanup");
    restore(st, original, opts.skip_cleanup);
    Ok(())
}

/// Manifest mode, nothing new to snap: whether the branch's remote lane deletes a package the branch has again. None:
/// there's no remote lane (nothing changed); else the run is on that lane now (the temporary lane removed).
fn lane_with_restored_packages(
    st: &Style,
    lane: &LaneId,
    temp_id: &LaneId,
    guard: &mut Rollback,
) -> Result<Option<bool>> {
    if !remote_has_lane(lane)? {
        return Ok(None);
    }
    guard.capture_sources(&ws()?)?;
    ci_switch(st, &lane.to_string(), true)
        .with_context(|| format!("Failed to switch to remote lane {lane}"))?;
    bit_core::lanes::remove(&ws()?, &[temp_id.to_string()], true)?;
    let w = ws()?;
    let restored = w.bitmap()?.entries.iter().any(|e| {
        w.root.join(e.root_dir()).is_dir()
            && e.config()
                .and_then(|c| c.get("teambit.component/remove"))
                .is_some_and(|r| r["removed"] == false)
    });
    Ok(Some(restored))
}

/// A local rerun after an earlier run exported components new on main: back on main, `.bitmap` has them at that
/// lane's snaps, unavailable on main, and a temporary lane forked from main fails to snap them ("not part of current
/// lane history"). The temporary lane forks from the earlier run's lane instead (still local), so this run's snaps
/// build on it - and nothing changed is nothing to snap. Plain `switch` keeps that state (legacy).
fn start_from_an_earlier_runs_lane(st: &Style, lane: &LaneId, guard: &mut Rollback) -> Result<()> {
    let w = ws()?;
    let bitmap = w.bitmap()?;
    let stale = bitmap.lane_id().is_none()
        && bitmap
            .entries
            .iter()
            .any(|e| !e.is_available_on_current_lane());
    if !stale || bit_core::lanes::get(&w, Some(&lane.to_string())).is_err() {
        return Ok(());
    }
    note(st, &format!("components an earlier run snapped on lane {lane} aren't on main: starting from that lane"));
    guard.capture_sources(&w)?;
    bit_core::switch::switch(
        &w,
        &Remote::new(),
        &switch_options(&lane.to_string(), false, true),
    )?;
    Ok(())
}

/// `--keep-lane`: the remote lane (created on the first run) gets this commit's snaps; its history survives.
#[allow(clippy::too_many_arguments)]
fn pr_reusing_lane(
    st: &Style,
    lane: &LaneId,
    message: &str,
    opts: &PrOptions,
    original: Option<&LaneId>,
    git: Option<&GitContext>,
    sum: &mut Summary,
    guard: &mut Rollback,
) -> Result<()> {
    if remote_has_lane(lane)? {
        note(st, &format!("lane {lane} exists on the remote, reusing it"));
        // the switch checks the lane's files out: a failure puts the workspace's back
        guard.capture_sources(&ws()?)?;
        // the branch's versions of the components, before the switch moves the ones off the lane to main's heads
        let branch_versions: std::collections::HashMap<bit_core::models::ComponentId, String> =
            ws()?
                .bitmap()?
                .entries
                .iter()
                .filter(|e| !e.is_new())
                .map(|e| (e.id(), e.version().to_string()))
                .collect();
        ci_switch(st, &lane.to_string(), true)
            .with_context(|| format!("Failed to switch to remote lane {lane}"))?;
        adopt_new_components_of_lane(st, lane)?;
        keep_branch_versions_off_lane(st, lane, &branch_versions, sum.branch_scope.as_ref())?;
        // config tagged on main since the lane forked comes onto the lane - unless the PR branch hasn't merged
        // main in git yet (its sources are still the older fork point's)
        if branch_behind_default(st) {
            // (said only when main has config the lane's components lack: a stale branch alone is no news)
            let pending = bit_core::merge::config_from_main(&ws()?, &Remote::new(), false)
                .unwrap_or_default();
            let ids: Vec<String> = pending
                .iter()
                .filter(|s| s.skipped.is_none())
                .map(|s| s.id.to_string())
                .collect();
            if !ids.is_empty() {
                note(st, &format!("PR branch is behind the default branch: main's newer config of {} isn't synced onto the lane (merging or rebasing the default branch picks it up)", ids.join(", ")));
            }
        } else {
            sync_config_from_main(st, lane)?;
        }
    } else {
        let c = bit_core::lane::create(&ws()?, &lane.name, Some(&lane.scope))?;
        note(st, &format!("created lane {} (hash: {})", c.id, c.hash));
    }
    let current = current_lane()?;
    if current.as_ref().map(|l| l.name.as_str()) != Some(lane.name.as_str()) {
        bail!(
            "Expected to be on lane {}, but the current lane is {}",
            lane.name,
            current.map(|l| l.name).unwrap_or_else(|| "main".into())
        );
    }
    sum.phase("snap");
    let Some(snapped) = snap_all(st, message, sum, guard)? else {
        sum.status = "no-changes";
        // (a lane brought forward to this commit: nothing of it went on top - the lane has its changes already)
        if let Some(l) = sum.lane_sync.as_mut().filter(|l| l.mode == "fast-forward") {
            l.mode = "already-mirrors";
            l.text = match l.mirrors.as_deref() {
                Some(c) => format!(
                    "unchanged: has this commit's changes already, nothing new to snap (`{}`)",
                    &c[..7.min(c.len())]
                ),
                None => "unchanged: has this commit's changes already, nothing new to snap".into(),
            };
        }
        sum.phase("cleanup");
        restore(st, original, opts.skip_cleanup);
        return Ok(());
    };
    build_in_ci(
        st,
        sum,
        &snapped,
        opts.build,
        bit_core::build_pipeline::Deploy::Snap,
    )?;
    if opts.dry_run {
        sum.status = "dry-run";
        println!(" {} dry-run: skipping export", st.yellow("◌"));
    } else {
        if let Some(m) = &opts.mirror {
            mark_mirrored(st, lane, m)?;
        }
        sum.phase("export");
        export_with_adopt_on_conflict(st, lane, &snapped, git, opts.mirror.as_ref(), sum, guard)?;
    }
    sum.phase("cleanup");
    restore(st, original, opts.skip_cleanup);
    Ok(())
}

/// `ci run`'s lane: the branch's mirror. What the remote lane mirrored last (the mark on its LaneHistory,
/// bit_core::lane_mirror) decides: no lane yet - one created from main; the same commit - nothing to snap; the
/// branch moved forward - this commit's snaps on top (`--keep-lane`, the lane's history kept); a force-push, a
/// rebase, or a base that moved under the branch - the lane reset to the branch as it is.
#[allow(clippy::too_many_arguments)]
fn pr_mirroring_lane(
    st: &Style,
    lane: &LaneId,
    target: &bit_core::lane_mirror::Mirrored,
    message: &str,
    opts: &PrOptions,
    original: Option<&LaneId>,
    git: Option<&GitContext>,
    sum: &mut Summary,
    guard: &mut Rollback,
) -> Result<()> {
    use bit_core::lane_mirror::{Decision, ResetReason};
    let short = |c: &str| c[..7.min(c.len())].to_string();
    let now = short(&target.commit);
    let sync = |mode: &'static str, text: String, previous: Option<&str>| LaneSync {
        mode,
        text,
        mirrors: Some(target.commit.clone()),
        previous: previous.map(String::from),
    };
    let remote = if remote_has_lane(lane)? {
        bit_core::lane_mirror::read_remote(&Remote::new(), lane)
            .with_context(|| format!("Failed to read lane {lane} from the remote"))?
    } else {
        None
    };
    let Some(remote) = remote else {
        let (mode, text) = match &opts.recreate_hash {
            Some(_) => (
                "recreated",
                format!("re-created as the lane its change request is on (mirrors `{now}`)"),
            ),
            None => (
                "created",
                format!("created for the branch (mirrors `{now}`)"),
            ),
        };
        sum.lane_sync = Some(sync(mode, text, None));
        return pr_resetting_lane(
            st,
            lane,
            target,
            message,
            opts,
            original,
            git,
            sum,
            guard,
            opts.recreate_hash.as_deref(),
        );
    };
    sum.note_hub_lane(lane);
    let decision = bit_core::lane_mirror::decide(
        remote.mirrored.as_ref(),
        target,
        &git_is_ancestor,
        &bitmap_changed_between,
    );
    let previous = remote.mirrored.as_ref().map(|m| m.commit.as_str());
    match decision {
        Decision::AlreadyMirrors => {
            note(
                st,
                &format!("lane {lane} already mirrors {now}: nothing to snap"),
            );
            sum.lane_sync = Some(sync(
                "already-mirrors",
                format!("already mirrors `{now}`: nothing new to snap"),
                previous,
            ));
            sum.status = "no-changes";
            // the pull request's report keeps its impact: the branch's changes against its base, as the run that
            // exported them measured it
            sum.record_api(&ws()?, false);
            Ok(())
        }
        Decision::FastForward { unmarked } => {
            let text = match (unmarked, previous) {
                (true, _) => format!("updated: mirrors `{now}`"),
                (false, Some(p)) => format!(
                    "updated: this commit's snaps on top (mirrors `{now}`, was `{}`)",
                    short(p)
                ),
                (false, None) => format!("updated: this commit's snaps on top (mirrors `{now}`)"),
            };
            sum.lane_sync = Some(sync("fast-forward", text, previous));
            pr_reusing_lane(st, lane, message, opts, original, git, sum, guard)
        }
        Decision::Reset(reason) => {
            let (mode, text) = match &reason {
                ResetReason::Rewritten { previous } => ("reset-rewritten", format!("reset to match the force-pushed branch: `{}` isn't in its history any more (mirrors `{now}`)", short(previous))),
                ResetReason::BaseMoved { from, to } => ("reset-base-moved", format!("reset onto its base's newer versions: the branch forks from `{}` now, was `{}` (mirrors `{now}`)", short(to), short(from))),
            };
            println!(" {} lane {lane} {text}", st.yellow("↺"));
            sum.lane_sync = Some(sync(mode, text, previous));
            pr_resetting_lane(
                st,
                lane,
                target,
                message,
                opts,
                original,
                git,
                sum,
                guard,
                Some(&remote.hash),
            )
        }
    }
}

/// Why a pull request's branch got no lane, as what merging it does: a branch recovering a component deleted on the
/// remote (or with other changes no snap holds) does change what merging releases - only nothing goes on a lane.
fn no_lane_text(preview: Option<&MergePreview>) -> String {
    let ids = |s: &std::collections::BTreeSet<String>| {
        s.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
    };
    match preview {
        Some(p) if !p.recovered.is_empty() => format!("not created: the branch recovers {} (deleted on bit.cloud), which merging releases - a recovery has nothing to snap on a lane", ids(&p.recovered)),
        Some(p) if !p.changed.is_empty() || !p.deleted.is_empty() => "not created: nothing to snap on a lane - merging releases the branch's changes".into(),
        _ => "not created: the branch changes no component".into(),
    }
}

/// The lane made anew from main with the branch's changes, under `hash` (the remote lane's, so its change request
/// stays on it; a random one for a lane that never was): the snaps' parents are the versions the branch's `.bitmap`
/// has - main's - and only what the branch changes is on it. Then, legacy's way to replace a lane on its remote
/// (`bit ci pr` without `--keep-lane` does it on every commit): the remote lane archived and this one exported -
/// a scope merges an exported lane into its own one (components it doesn't send stay, heads that don't build on its
/// own are refused) and nothing forces it, but an archived lane's object is gone (legacy moves it to the trash), so
/// the export starts the lane over. Retried when a concurrent run exported the lane in between.
#[allow(clippy::too_many_arguments)]
fn pr_resetting_lane(
    st: &Style,
    lane: &LaneId,
    target: &bit_core::lane_mirror::Mirrored,
    message: &str,
    opts: &PrOptions,
    original: Option<&LaneId>,
    git: Option<&GitContext>,
    sum: &mut Summary,
    guard: &mut Rollback,
    hash: Option<&str>,
) -> Result<()> {
    // the lane object is replaced: not checked out while it is (back to main, as legacy before re-creating a lane)
    if current_lane()?.as_ref() == Some(lane) {
        guard.capture_sources(&ws()?)?;
        ci_switch(st, "main", false)?;
    }
    // this workspace's copy of the lane from an earlier run goes (a fresh CI clone has none)
    if bit_core::lanes::get(&ws()?, Some(&lane.to_string())).is_ok() {
        bit_core::lanes::remove(&ws()?, &[lane.to_string()], true)?;
    }
    let c = bit_core::lane::create_with_hash(&ws()?, &lane.name, Some(&lane.scope), hash)?;
    let back = original
        .filter(|o| *o != lane)
        .map(|l| l.to_string())
        .unwrap_or_else(|| "main".into());
    sum.phase("snap");
    let snapped = snap_all(st, message, sum, guard)?;
    // (said once there's something on it: a branch changing no component gets no lane)
    if snapped.is_some() {
        note(
            st,
            &format!("created lane {} from main (hash: {})", c.id, c.hash),
        );
    }
    let Some(snapped) = snapped else {
        sum.status = "no-changes";
        sum.phase("cleanup");
        ci_switch(st, &back, false)?;
        bit_core::lanes::remove(&ws()?, &[lane.to_string()], true)?;
        // the branch changes no component: its mirror is no lane at all
        let previous = sum.lane_sync.as_ref().and_then(|l| l.previous.clone());
        sum.lane_sync = Some(LaneSync {
            mode: "none",
            text: no_lane_text(sum.merge_preview.as_ref()),
            mirrors: Some(target.commit.clone()),
            previous: previous.clone(),
        });
        if !opts.dry_run && remote_has_lane(lane)? {
            section(st, "🧹 Lane Cleanup");
            if !archive_lane(st, lane)? && remote_has_lane(lane)? {
                bail!("unable to delete remote lane {lane}: the remote still lists it");
            }
            println!(
                " {} lane '{lane}' archived: the branch no longer changes any component",
                st.green("✓")
            );
            sum.lane_sync = Some(LaneSync {
                mode: "emptied",
                text: "archived: the branch no longer changes any component".into(),
                mirrors: Some(target.commit.clone()),
                previous,
            });
        }
        return Ok(());
    };
    build_in_ci(
        st,
        sum,
        &snapped,
        opts.build,
        bit_core::build_pipeline::Deploy::Snap,
    )?;
    if opts.dry_run {
        sum.status = "dry-run";
        println!(
            " {} dry-run: skipping the remote lane's replacement and the export",
            st.yellow("◌")
        );
        sum.phase("cleanup");
        restore(st, original, opts.skip_cleanup);
        return Ok(());
    }
    mark_mirrored(st, lane, target)?;
    sum.phase("export");
    section(st, "🔄 Finalizing Lane");
    for attempt in 1..=3 {
        if remote_has_lane(lane)? {
            note(
                st,
                &format!("archiving the remote lane {lane} to replace it"),
            );
            if !archive_lane(st, lane)? && remote_has_lane(lane)? {
                bail!("unable to delete remote lane {lane}: the remote reports it as \"not found\" when deleting but still lists it. maybe a remote issue on bit.cloud - delete it on bit.cloud before re-running CI");
            }
            guard.remote_lane_deleted = Some(lane.clone());
        }
        match export_once(st, git, sum, guard)? {
            Ok(_) => break,
            // a concurrent run exported the lane between the archive and the export: the branch's state wins
            Err(_) if attempt < 3 => println!(" {} export attempt {attempt}/3 conflicted with the remote lane {lane} (likely a concurrent CI push): archiving it again and retrying", st.yellow("⚠")),
            Err(msg) => bail!("{msg}"),
        }
    }
    sum.phase("cleanup");
    restore(st, original, opts.skip_cleanup);
    Ok(())
}

/// The lane's newest history entry (this run's snap) marked as mirroring `m`: what the next run reads back.
fn mark_mirrored(st: &Style, lane: &LaneId, m: &bit_core::lane_mirror::Mirrored) -> Result<()> {
    let repo = bit_core::repo::Repository::open(&ws()?.scope_path)?;
    if !bit_core::lane_mirror::mark(&repo, lane, m)? {
        note(
            st,
            &format!(
                "lane {lane} has no history entry to mark: the next run can't tell what it mirrors"
            ),
        );
    }
    Ok(())
}

/// Whether commit `a` is in `b`'s history (`git merge-base --is-ancestor`); None when git can't tell (a commit the
/// checkout doesn't have - a force-push's old head usually isn't fetched).
fn git_is_ancestor(a: &str, b: &str) -> Option<bool> {
    let out = Command::new("git")
        .args(["merge-base", "--is-ancestor", a, b])
        .output()
        .ok()?;
    match out.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Whether the workspace's `.bitmap` (manifest mode: `bit.lock`) differs between two commits: a base branch's new
/// versions (a lane's snaps take their parents from it); None when git can't tell.
fn bitmap_changed_between(a: &str, b: &str) -> Option<bool> {
    let w = ws().ok()?;
    let bitmap = w.root.join(if w.is_manifest_mode() {
        bit_core::workspace::manifest::LOCK
    } else {
        bit_core::workspace::BITMAP
    });
    let out = Command::new("git")
        .args(["diff", "--quiet", a, b, "--"])
        .arg(&bitmap)
        .output()
        .ok()?;
    match out.status.code() {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => None,
    }
}

/// A fresh CI checkout of the branch has the components an earlier run created on the lane as new (`ci pr` doesn't
/// commit `.bitmap`): each one the lane has is tracked at the lane's head instead, its files kept, so this run's
/// snaps build on the lane's history rather than starting an unrelated one the export rejects.
fn adopt_new_components_of_lane(st: &Style, lane: &LaneId) -> Result<()> {
    let w = ws()?;
    let Some(l) =
        bit_core::heads::Lane::load(&bit_core::repo::Repository::open(&w.scope_path)?, lane)?
    else {
        return Ok(());
    };
    let mut bitmap = w.bitmap()?;
    let mut adopted = 0;
    for e in bitmap.entries.iter_mut().filter(|e| e.is_new()) {
        let id = e.id();
        let Some(head) = l.components.get(&id) else {
            continue;
        };
        let Some(o) = e.value.as_object_mut() else {
            continue;
        };
        o.insert("scope".into(), id.scope.into());
        o.insert("version".into(), head.clone().into());
        o.shift_remove("defaultScope");
        adopted += 1;
    }
    if adopted > 0 {
        w.write_bitmap(&bitmap)?;
        note(
            st,
            &format!("{adopted} new component(s) are on lane {lane} already: tracked at its heads"),
        );
    }
    Ok(())
}

/// The switch to the lane checks out main's head of each component the lane doesn't have, keeping the branch's
/// files (forceOurs). On a branch behind main those files are an older version than main's head: snapped, they'd
/// revert what main released since the branch forked. Each such component stays at the version the branch's
/// `.bitmap` has - unchanged by the branch, nothing to snap - as on a lane created from the branch's `.bitmap`.
fn keep_branch_versions_off_lane(
    st: &Style,
    lane: &LaneId,
    branch: &std::collections::HashMap<bit_core::models::ComponentId, String>,
    scope: Option<&BranchScope>,
) -> Result<()> {
    let w = ws()?;
    let on_lane: std::collections::HashSet<bit_core::models::ComponentId> =
        match bit_core::heads::Lane::load(&bit_core::repo::Repository::open(&w.scope_path)?, lane)?
        {
            Some(l) => l.components.into_keys().collect(),
            None => return Ok(()),
        };
    let mut bitmap = w.bitmap()?;
    let mut kept = Vec::new();
    for e in bitmap.entries.iter_mut() {
        let id = e.id();
        if on_lane.contains(&id) || e.is_new() {
            continue;
        }
        // a deletion or a recovery (`bitx recover`: on the head that records the deletion) is the branch's change,
        // not a version main moved; a component the branch doesn't change at all stays at main's released version
        // (the release pull request's mode: BranchScope)
        if e.config()
            .and_then(|c| c.get("teambit.component/remove"))
            .is_some()
            || scope.is_some_and(|sc| sc.unchanged.contains(&id))
        {
            continue;
        }
        let Some(version) = branch
            .get(&id)
            .filter(|v| !v.is_empty() && v.as_str() != e.version())
        else {
            continue;
        };
        let Some(o) = e.value.as_object_mut() else {
            continue;
        };
        o.insert("version".into(), version.clone().into());
        kept.push(id.to_string());
    }
    if !kept.is_empty() {
        w.write_bitmap(&bitmap)?;
        let shown = if kept.len() > 10 {
            format!("{} and {} more", kept[..10].join(", "), kept.len() - 10)
        } else {
            kept.join(", ")
        };
        note(st, &format!("{} component(s) main moved since the branch forked stay at the branch's versions (the branch doesn't change them): {shown}", kept.len()));
    }
    Ok(())
}

/// The release pull request's mode: each component the branch doesn't change (BranchScope) and the lane doesn't have
/// goes to main's released version - its head on main, when that isn't a deletion - so what the branch's lane snaps
/// depends on main's released versions, not on the older ones a lagging bit.lock names.
fn at_main_released_versions(st: &Style, w: &Workspace, sc: &BranchScope) -> Result<()> {
    let repo = bit_core::repo::Repository::open(&w.scope_path)?;
    let mut bitmap = w.bitmap()?;
    let on_lane: std::collections::HashSet<bit_core::models::ComponentId> =
        match bitmap.lane_id().and_then(|l| LaneId::parse(&l)) {
            Some(l) => bit_core::heads::Lane::load(&repo, &l)?
                .map(|l| l.components.into_keys().collect())
                .unwrap_or_default(),
            None => Default::default(),
        };
    let mut moved = Vec::new();
    for e in bitmap
        .entries
        .iter_mut()
        .filter(|e| sc.unchanged.contains(&e.id()) && !e.is_new() && !on_lane.contains(&e.id()))
    {
        let id = e.id();
        let Some(model) = bit_core::models::ModelComponent::load(&repo, &id)? else {
            continue;
        };
        let Some(head) = model.head().or_else(|| model.latest_tag().map(|(_, h)| h)) else {
            continue;
        };
        if model.resolve(e.version()).as_deref() == Some(head.as_str())
            || bit_core::import::deleted_state(&repo, &head) != Some(false)
        {
            continue;
        }
        let Some(o) = e.value.as_object_mut() else {
            continue;
        };
        o.insert("version".into(), model.display_version(&head).into());
        moved.push(format!("{id}@{}", model.display_version(&head)));
    }
    if !moved.is_empty() {
        w.write_bitmap(&bitmap)?;
        let shown = if moved.len() > 10 {
            format!("{} and {} more", moved[..10].join(", "), moved.len() - 10)
        } else {
            moved.join(", ")
        };
        note(st, &format!("{} component(s) the branch doesn't change are at main's released versions: {shown}", moved.len()));
    }
    Ok(())
}

/// Whether the default branch has commits HEAD doesn't (legacy isBranchBehindDefaultBranch): against the
/// `origin/<default>` ref the checkout already has - no fetch. Anything unresolvable counts as up to date.
fn branch_behind_default(st: &Style) -> bool {
    let default = default_branch(st);
    let r = (|| -> Result<bool> {
        let default_sha = git(&["rev-parse", &format!("refs/remotes/origin/{default}")])?;
        let head = git(&["rev-parse", "HEAD"])?;
        if default_sha == head {
            return Ok(false);
        }
        Ok(git(&["merge-base", &default_sha, &head])? != default_sha)
    })();
    r.unwrap_or_else(|e| {
        println!(" {} Could not determine whether the PR branch is up to date with the default branch (proceeding as if up to date): {e:#}", st.yellow("⚠"));
        false
    })
}

/// Main's config merged into the lane's components (bit_core::merge::sync_config_from_main), reported.
fn sync_config_from_main(st: &Style, lane: &LaneId) -> Result<()> {
    note(st, &format!("syncing config changes from main into {lane}"));
    let synced = bit_core::merge::sync_config_from_main(&ws()?, &Remote::new())?;
    let mut applied = 0;
    for s in &synced {
        match &s.skipped {
            Some(why) => println!(
                "   {} {}: skipping config sync from main ({why})",
                st.yellow("⚠"),
                s.id
            ),
            None => {
                applied += 1;
                note(
                    st,
                    &format!(
                        "  {}: applying main's config ({})",
                        s.id,
                        s.aspects.join(", ")
                    ),
                );
            }
        }
    }
    if applied == 0 {
        note(st, "no config changes from main to sync");
    } else {
        println!(
            " {} synced config from main for {applied} component(s)",
            st.green("✓")
        );
    }
    Ok(())
}

/// legacy's `exportWithAdoptOnConflict`: a concurrent CI run exported the lane first (a lane hash mismatch, or a
/// component it snapped too): the remote lane is adopted, our snaps rebased onto its heads, and exported again.
#[allow(clippy::too_many_arguments)]
fn export_with_adopt_on_conflict(
    st: &Style,
    lane: &LaneId,
    snapped: &[(bit_core::models::ComponentId, String)],
    git: Option<&GitContext>,
    mirror: Option<&bit_core::lane_mirror::Mirrored>,
    sum: &mut Summary,
    guard: &mut Rollback,
) -> Result<()> {
    let msg = match export_once(st, git, sum, guard)? {
        Ok(_) => return Ok(()),
        Err(msg) => msg,
    };
    let cause = if is_lane_hash_mismatch(&msg) {
        "Lane hash mismatch"
    } else {
        "Per-component divergence"
    };
    println!(" {} {cause} on \"{lane}\" — likely a concurrent CI push. Adopting the remote lane and rebasing local snaps onto its heads.", st.yellow("⚠"));
    note(st, &format!("({msg})"));
    for line in bit_core::lane::adopt_remote_lane(&ws()?, &Remote::new(), lane, snapped)? {
        note(st, &format!("rebasing {line}"));
    }
    // the adopted lane's history is the remote's: the mirrored commit marked again
    if let Some(m) = mirror {
        mark_mirrored(st, lane, m)?;
    }
    note(st, "retrying export with rebased snaps");
    match export_once(st, git, sum, guard)? {
        Ok(_) => {
            sum.rebased(lane)?;
            Ok(())
        }
        Err(msg) => bail!("{msg}"),
    }
}

/// The export error of a lane another export created under the same id (bit.cloud's message, a scope directory's).
fn is_lane_hash_mismatch(msg: &str) -> bool {
    msg.contains(LANE_HASH_MISMATCH) || msg.contains(FILE_LANE_HASH_MISMATCH)
}

/// The export error of a lane component whose remote head the export doesn't build on.
fn is_component_divergence(msg: &str) -> bool {
    msg.contains(COMPONENT_DIVERGENCE) || msg.contains(FILE_COMPONENT_DIVERGENCE)
}

fn random_suffix() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ (std::process::id() as u128) << 20;
    let alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut x = n;
    (0..5)
        .map(|_| {
            let c = alphabet[(x % alphabet.len() as u128) as usize] as char;
            x /= alphabet.len() as u128;
            c
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------------------------
// merge

pub struct MergeOptions {
    pub message: Option<String>,
    pub build: CiBuild,
    pub strict: bool,
    /// `--increment` / `--patch` / `--minor` / `--major` / `--pre-release` (None: from the commit message, else patch)
    pub release: Option<String>,
    pub pre_id: Option<String>,
    pub auto_release: Option<String>,
    pub increment_by: u32,
    pub versions: Option<std::collections::HashMap<String, String>>,
    pub verbose: bool,
    pub auto_merge_resolve: Option<String>,
    pub force_theirs: bool,
    pub lane_name: Option<String>,
    pub skip_push: bool,
    pub no_bitmap_commit: bool,
    /// the result as JSON on stdout (the run's output on stderr)
    pub json: bool,
    /// `ci run`: the merged lane's bit.cloud change request marked done before the lane is archived
    pub change_request: bool,
    /// wait for the Ripple CI build of the release's export and fail when it fails (else one bounded look, a
    /// failure a warning)
    pub wait: bool,
    pub wait_timeout: std::time::Duration,
    pub wait_interval: std::time::Duration,
}

/// workspace.jsonc's `teambit.git/ci` config
fn ci_config(ws: &Workspace) -> Value {
    ws.config()
        .ok()
        .flatten()
        .map(|c| c["teambit.git/ci"].clone())
        .unwrap_or(Value::Null)
}

/// The version bump a commit message asks for, and what in it asks: BIT-BUMP-MAJOR / BIT-BUMP-MINOR (unless
/// `useExplicitBumpKeywords: false`), and conventional commits when `useConventionalCommitsForVersionBump` is on.
fn bump_in_message(cfg: &Value, message: &str) -> Option<(&'static str, &'static str)> {
    if cfg["useExplicitBumpKeywords"].as_bool() != Some(false) {
        if message.contains("BIT-BUMP-MAJOR") {
            return Some(("major", "found BIT-BUMP-MAJOR keyword in commit message"));
        }
        if message.contains("BIT-BUMP-MINOR") {
            return Some(("minor", "found BIT-BUMP-MINOR keyword in commit message"));
        }
    }
    if cfg["useConventionalCommitsForVersionBump"].as_bool() == Some(true) {
        let lines: Vec<&str> = message.lines().collect();
        let starts = |prefix: &str, bang: bool| {
            lines.iter().any(|l| {
                let Some(rest) = l.strip_prefix(prefix) else {
                    return false;
                };
                let rest = if rest.starts_with('(') {
                    rest.find(')').map(|i| &rest[i + 1..]).unwrap_or("")
                } else {
                    rest
                };
                if bang {
                    rest.starts_with("!:")
                } else {
                    rest.starts_with(':')
                }
            })
        };
        if starts("feat", true) || starts("fix", true) || message.contains("BREAKING CHANGE") {
            return Some((
                "major",
                "found breaking changes in commit message (conventional commits)",
            ));
        }
        if starts("feat", false) {
            return Some(("minor", "found feature commits (conventional commits)"));
        }
        if starts("fix", false) {
            return Some((
                "patch",
                "found fix commits (conventional commits) - using default patch",
            ));
        }
    }
    None
}

fn bump_rank(bump: &str) -> u8 {
    match bump {
        "major" => 3,
        "minor" => 2,
        _ => 1,
    }
}

/// A bump keyword one released merge asks for (its commits' messages and its pull request's title, the largest),
/// and the components it applies to: a keyword bumps what its own pull request changed, not every component a run
/// releases with it - a merge that changed no component (a README) bumps nothing, and doesn't carry over to the
/// next merge, whose run reads it again (a merge tagging nothing writes no commit-back to mark it read).
#[derive(Debug, Clone, PartialEq)]
struct MergeBump {
    /// the commit whose message (or pull request title) has it
    sha: String,
    bump: &'static str,
    why: &'static str,
    /// the components whose files its pull request changed
    owns: std::collections::BTreeSet<String>,
    /// it changed the workspace's configuration (workspace.jsonc, a root manifest) - or what it changed couldn't be
    /// read: it applies too to the changed components no released merge's files are in (changed through the config)
    config: bool,
}

/// Whether a merge's changed files (`files`, relative to the workspace; None: unknown) are changes a run releases:
/// files of a changed component (`changed_dirs`: id and directory), or the workspace's configuration.
fn releases_changes(files: Option<Vec<String>>, changed_dirs: &[(String, String)]) -> bool {
    let Some(files) = files else { return true };
    files
        .iter()
        .any(|f| owner_of(f, changed_dirs).is_some() || is_workspace_config(f))
}

/// The workspace's own files at its root: no component's (a root package doesn't own them), its configuration and
/// lockfiles - a change to one changes components without touching their files.
const WORKSPACE_OWN_FILES: [&str; 18] = [
    "workspace.jsonc",
    ".bitmap",
    "bit.lock",
    "pnpm-workspace.yaml",
    "pnpm-lock.yaml",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "deno.lock",
    "Cargo.lock",
    "go.sum",
    "go.work",
    "uv.lock",
    "poetry.lock",
    "Gemfile.lock",
    "composer.lock",
];

/// The files at the workspace's root that configure its components: its own files, and the root manifests (a root
/// package's own when the workspace has one, else what configures the members). `.bitmap` and bit.lock among them: a
/// component's config, such as `bitx env set`, is written there (a release's commit-back isn't among the merges read).
fn is_workspace_config(file: &str) -> bool {
    !file.contains('/')
        && (WORKSPACE_OWN_FILES.contains(&file)
            || [
                "package.json",
                "Cargo.toml",
                "pyproject.toml",
                "tsconfig.json",
                "go.mod",
            ]
            .contains(&file))
}

/// The component a workspace file belongs to (`dirs`: id and directory): the deepest directory holding it; a root
/// component (".", a single-package repository's package) holds what no other does, but not the workspace's own files.
fn owner_of<'a>(file: &str, dirs: &'a [(String, String)]) -> Option<&'a String> {
    let deeper = dirs
        .iter()
        .filter(|(_, d)| {
            !d.is_empty() && d != "." && (file == d || file.starts_with(&format!("{d}/")))
        })
        .max_by_key(|(_, d)| d.len());
    deeper
        .or_else(|| {
            (file.contains('/') || !WORKSPACE_OWN_FILES.contains(&file))
                .then(|| dirs.iter().find(|(_, d)| d == "."))
                .flatten()
        })
        .map(|(id, _)| id)
}

/// The released merges' bump keywords (`commits`: sha and message, newest first), each with what it applies to.
/// Commits of one merge count as one - a rebase lands a pull request's commits one by one (`merges`: a commit's
/// merge, by its pull request, else by this run's push; a commit not in it is its own merge). `files_of`: a commit's
/// changed files, relative to the workspace (None: unknown); `dirs`: each component's id and directory. With the
/// components whose files any released merge changed, keyword or not.
fn merge_bumps(
    cfg: &Value,
    commits: &[(String, String)],
    merges: &std::collections::HashMap<String, String>,
    files_of: &dyn Fn(&str) -> Option<Vec<String>>,
    dirs: &[(String, String)],
) -> (Vec<MergeBump>, std::collections::BTreeSet<String>) {
    let mut groups: Vec<(String, Vec<&(String, String)>)> = Vec::new();
    for c in commits {
        let key = merges.get(&c.0).cloned().unwrap_or_else(|| c.0.clone());
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, g)) => g.push(c),
            None => groups.push((key, vec![c])),
        }
    }
    let owner = |file: &str| owner_of(file, dirs);
    let mut out = Vec::new();
    let mut explained = std::collections::BTreeSet::new();
    for (_, group) in groups {
        let mut owns = std::collections::BTreeSet::new();
        let mut config = false;
        for (c, _) in &group {
            let Some(files) = files_of(c) else {
                config = true;
                continue;
            };
            for f in files {
                match owner(&f) {
                    Some(id) => {
                        owns.insert(id.clone());
                    }
                    None => config |= is_workspace_config(&f),
                }
            }
        }
        explained.extend(owns.iter().cloned());
        let mut best: Option<(&'static str, &'static str, &String)> = None;
        for (sha, message) in &group {
            if let Some((bump, why)) = bump_in_message(cfg, message) {
                if best.is_none_or(|(b, _, _)| bump_rank(bump) > bump_rank(b)) {
                    best = Some((bump, why, sha));
                }
            }
        }
        let Some((bump, why, sha)) = best else {
            continue;
        };
        out.push(MergeBump {
            sha: sha.clone(),
            bump,
            why,
            owns,
            config,
        });
    }
    (out, explained)
}

/// Each commit's merge, for `merge_bumps`: its pull request (`pulls`, from the git host); a commit of this run's push
/// (`pushed`: a rebase pushes a pull request's commits at once) whose pull request isn't known (no token, the host's
/// API failing, more commits than are asked about) is the push's merge - its pull request when the push's commits
/// whose pull request is known have one. With how many commits went by the push.
fn merge_groups(
    commits: &[(String, String)],
    pulls: &std::collections::HashMap<String, u64>,
    pushed: &std::collections::HashSet<String>,
) -> (std::collections::HashMap<String, String>, usize) {
    let mut out: std::collections::HashMap<String, String> = pulls
        .iter()
        .map(|(sha, n)| (sha.clone(), format!("#{n}")))
        .collect();
    let known: std::collections::BTreeSet<u64> = commits
        .iter()
        .filter(|(sha, _)| pushed.contains(sha))
        .filter_map(|(sha, _)| pulls.get(sha).copied())
        .collect();
    let push_key = match known.iter().collect::<Vec<_>>().as_slice() {
        [n] => format!("#{n}"),
        _ => "push".to_string(),
    };
    let unknown: Vec<&String> = commits
        .iter()
        .map(|(sha, _)| sha)
        .filter(|sha| pushed.contains(*sha) && !pulls.contains_key(*sha))
        .collect();
    // (one commit alone is its own merge either way)
    if unknown.len() + usize::from(push_key != "push") < 2 {
        return (out, 0);
    }
    for sha in &unknown {
        out.insert((*sha).clone(), push_key.clone());
    }
    (out, unknown.len())
}

/// The commits this run's push brought to the default branch (first-parent, `before..after` of the event: GitHub's
/// payload, GitLab's CI_COMMIT_BEFORE_SHA): empty when the event doesn't say (a new branch, another CI).
fn pushed_commits() -> std::collections::HashSet<String> {
    let event: Option<Value> = std::env::var("GITHUB_EVENT_PATH")
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok());
    let (before, after) = match &event {
        Some(e) => (
            e["before"].as_str().map(String::from),
            e["after"].as_str().map(String::from),
        ),
        None => (
            std::env::var("CI_COMMIT_BEFORE_SHA").ok(),
            std::env::var("CI_COMMIT_SHA").ok(),
        ),
    };
    let (Some(before), Some(after)) = (before, after) else {
        return Default::default();
    };
    if before.is_empty() || after.is_empty() || before.chars().all(|c| c == '0') {
        return Default::default();
    }
    git(&["rev-list", "--first-parent", &format!("{before}..{after}")])
        .map(|o| {
            o.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Each changed component's bump from the released merges' keywords (`bumps`), with the keyword's index: the
/// largest of the keywords whose merges changed its files; a component no released merge's files are in
/// (`explained`: those that are - else it changed through the workspace's config), the largest of the keywords that
/// changed the config. A changed component no keyword applies to bumps as without one (its API change, or a patch);
/// an auto-tagged dependent as always.
fn keyword_releases(
    bumps: &[MergeBump],
    explained: &std::collections::BTreeSet<String>,
    changed: &[String],
) -> std::collections::BTreeMap<String, (&'static str, usize)> {
    let pick = |filter: &dyn Fn(&MergeBump) -> bool| {
        bumps
            .iter()
            .enumerate()
            .filter(|(_, b)| filter(b))
            .max_by_key(|(i, b)| (bump_rank(b.bump), std::cmp::Reverse(*i)))
            .map(|(i, b)| (b.bump, i))
    };
    let mut out = std::collections::BTreeMap::new();
    for id in changed {
        let own = pick(&|b| b.owns.contains(id));
        // (one a released merge without a keyword changed: not through the config either)
        let found = own.or_else(|| {
            (!explained.contains(id))
                .then(|| pick(&|b| b.config))
                .flatten()
        });
        if let Some(f) = found {
            out.insert(id.clone(), f);
        }
    }
    out
}

/// Says the released merges' keywords and what each applies to (`commits`, newest first; `merged`: this run's own
/// merged commit).
fn say_merge_bumps(
    st: &Style,
    bumps: &[MergeBump],
    releases: &std::collections::BTreeMap<String, (&'static str, usize)>,
    commits: &[(String, String)],
    merged: &str,
) {
    for (i, b) in bumps.iter().enumerate() {
        let at = if b.sha == merged || commits.len() == 1 {
            String::new()
        } else {
            // (newest first: a commit before this run's merged one in the list came after it)
            let pos = commits.iter().position(|(s, _)| *s == b.sha).unwrap_or(0);
            let after = commits
                .iter()
                .position(|(s, _)| s == merged)
                .is_some_and(|m| pos < m);
            format!(
                " {} ({}; released by this run)",
                &b.sha[..7.min(b.sha.len())],
                if after {
                    "merged since"
                } else {
                    "merged earlier"
                }
            )
        };
        note(st, &format!("{}{at}", b.why));
        let ids: Vec<&str> = releases
            .iter()
            .filter(|(_, (_, j))| *j == i)
            .map(|(id, _)| id.as_str())
            .collect();
        if ids.is_empty() {
            note(
                st,
                &format!(
                    "  its merge changes none of the components this run tags: no {} bump from it",
                    b.bump
                ),
            );
        }
    }
    let mut by_bump: std::collections::BTreeMap<u8, (&str, Vec<&str>)> =
        std::collections::BTreeMap::new();
    for (id, (bump, _)) in releases {
        by_bump
            .entry(bump_rank(bump))
            .or_insert((bump, Vec::new()))
            .1
            .push(id.as_str());
    }
    for (bump, ids) in by_bump.values().rev() {
        let list = if ids.len() > 6 {
            format!("{} and {} more", ids[..6].join(", "), ids.len() - 6)
        } else {
            ids.join(", ")
        };
        note(st, &format!("auto-detected version bump: {bump} for {list} (changed by the merge asking for it)"));
    }
}

/// How far back `merged_commits` looks for the last commit-back.
const MERGED_COMMITS_MAX: usize = 100;

/// The files a `.bitmap` commit-back changes: what `ci merge` (and legacy's) commits after a release - `.bitmap` or
/// bit.lock, and the lockfiles beside them.
const COMMIT_BACK_FILES: [&str; 11] = [
    ".bitmap",
    "bit.lock",
    "pnpm-lock.yaml",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "Cargo.lock",
    "uv.lock",
    "deno.lock",
];

/// The message `ci merge` commits `.bitmap` back with (legacy's too) when no `commitMessageScript` sets one.
const COMMIT_BACK_MESSAGE: &str = "chore: update .bitmap and lockfiles as needed [skip ci]";

/// The trailer a commit-back gets when commits landed on the default branch while its run released (the push's
/// rebase put them under it): the commit the run released up to. The commits between it and the commit-back weren't
/// released by that run - the next run releases them, with their bump keywords.
const RELEASED_TRAILER: &str = "Bitx-Released:";

/// A commit-back's `RELEASED_TRAILER` commit.
fn released_up_to(message: &str) -> Option<&str> {
    message
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix(RELEASED_TRAILER))
        .map(str::trim)
        .filter(|s| s.len() >= 7 && s.chars().all(|c| c.is_ascii_hexdigit()))
}

/// A message without its `RELEASED_TRAILER` line.
fn without_released_trailer(message: &str) -> String {
    message
        .lines()
        .filter(|l| !l.trim().starts_with(RELEASED_TRAILER))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Whether `sha` is the commit `prefix` names (either may be abbreviated).
fn same_commit(sha: &str, prefix: &str) -> bool {
    sha.starts_with(prefix) || prefix.starts_with(sha)
}

/// The commits this merge run releases, newest first, from `log` (first-parent `(sha, message)` from the checkout's
/// head after its pull, back): the head, and the commits since the last release's `.bitmap` commit-back - this run's
/// merged commit, merges the pull brought in on top of it, and merges whose own run never ran (GitHub keeps one
/// pending run per concurrency group and cancels the one before it) - so each one's bump keyword counts, once.
/// An earlier commit counts only when it changed files in the workspace (`changed_files`). A commit-back is told by
/// its content, not its author (`commit_back`: a `[skip ci]` message, only `.bitmap` / bit.lock and lockfiles
/// changed); one with a `RELEASED_TRAILER` released only up to that commit, so the commits under it count too. None
/// when no commit-back is in the history read (a first release, a shallow clone).
fn merged_commits(
    log: &[(String, String)],
    changed_files: &dyn Fn(&str) -> bool,
    commit_back: &dyn Fn(&str, &str) -> bool,
) -> Option<Vec<(String, String)>> {
    let (head, rest) = log.split_first()?;
    let mut out = vec![head.clone()];
    // the commits in `under` above the commit a commit-back's trailer names: merged while its run released
    let unreleased = |message: &str, under: &[(String, String)]| -> Vec<(String, String)> {
        let Some(upto) = released_up_to(message) else {
            return Vec::new();
        };
        match under.iter().position(|(sha, _)| same_commit(sha, upto)) {
            Some(end) => under[..end]
                .iter()
                .filter(|(sha, m)| !commit_back(sha, m) && changed_files(sha))
                .cloned()
                .collect(),
            // (not in the history read: nothing more is known to be unreleased)
            None => Vec::new(),
        }
    };
    // a run on a commit-back itself (a rerun, or a later merge's run the commit-back's run released): what that run
    // didn't release
    if commit_back(&head.0, &head.1) {
        out.extend(unreleased(&head.1, rest));
        return Some(out);
    }
    let back = rest.iter().position(|(sha, m)| commit_back(sha, m))?;
    out.extend(
        rest[..back]
            .iter()
            .filter(|(sha, _)| changed_files(sha))
            .cloned(),
    );
    out.extend(unreleased(&rest[back].1, &rest[back + 1..]));
    Some(out)
}

/// `log` (newest first) down to and including `merged`: the merged commit, and what the pull brought in on top of it
/// (those that changed the workspace, `changed_files`). Only the merged commit when it isn't in `log`.
fn pulled_onto(
    log: &[(String, String)],
    merged: &(String, String),
    changed_files: &dyn Fn(&str) -> bool,
) -> Vec<(String, String)> {
    match log.iter().position(|(sha, _)| *sha == merged.0) {
        Some(at) => log[..at]
            .iter()
            .filter(|(sha, _)| changed_files(sha))
            .cloned()
            .chain(std::iter::once(merged.clone()))
            .collect(),
        None => vec![merged.clone()],
    }
}

/// The version message of a run releasing `commits` (newest first; `merged` this run's own, `commit_back` tells a
/// release's commit-back, `releases` a merge whose changes the run releases): that merge's message, or - several
/// released together - each one's subject. None of them releasing anything: the merged commit's message.
fn release_message(
    commits: &[(String, String)],
    merged: &(String, String),
    commit_back: &dyn Fn(&str, &str) -> bool,
    releases: &dyn Fn(&str) -> bool,
) -> String {
    let merges: Vec<&(String, String)> = commits
        .iter()
        .filter(|(sha, m)| (*sha == merged.0 || !commit_back(sha, m)) && releases(sha))
        .collect();
    match merges.as_slice() {
        [] => return merged.1.clone(),
        [one] => return one.1.clone(),
        _ => {}
    }
    merges
        .iter()
        .map(|(_, m)| m.lines().next().unwrap_or("").trim().to_string())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `commits` with their merged pull requests' titles: a squash of one commit keeps the commit's message, not the
/// pull request's title, so a keyword in the title is read from the git host (a merged pull request whose merge
/// commit it is; at most 20 asked, for at most 20 seconds in all). With each asked commit's merged pull request's
/// number: a rebase lands a pull request's commits one by one, and they're one merge.
fn with_pull_titles(
    commits: Vec<(String, String)>,
) -> (
    Vec<(String, String)>,
    std::collections::HashMap<String, u64>,
) {
    let mut pulls = std::collections::HashMap::new();
    let repo = std::env::var("GITHUB_REPOSITORY")
        .ok()
        .filter(|r| r.contains('/'))
        .or_else(azure_github_repo)
        .unwrap_or_default();
    // (GitHub's API needs the repository: a CI with a GITHUB_TOKEN but no GITHUB_REPOSITORY has none to ask)
    if repo.is_empty() && hosts::from_env().is_none() {
        return (commits, pulls);
    }
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    let mut asked = 0;
    let commits = commits
        .into_iter()
        .map(|(sha, message)| {
            if asked >= 20 || Instant::now() >= deadline || is_commit_back(&sha, &message) {
                return (sha, message);
            }
            asked += 1;
            let pull = merged_pull(&repo, &sha);
            if let Some(n) = pull
                .as_ref()
                .filter(|p| !p["merged_at"].is_null())
                .and_then(|p| p["number"].as_u64())
            {
                pulls.insert(sha.clone(), n);
            }
            match pull.and_then(|p| pull_title(&p, &sha)) {
                Some(t) if !message.contains(&t) => {
                    let m = format!("{message}\n\n{t}");
                    (sha, m)
                }
                _ => (sha, message),
            }
        })
        .collect();
    (commits, pulls)
}

/// A merged pull request's title, when `sha` is its merge commit (a host that doesn't say which: its merged one).
fn pull_title(pull: &Value, sha: &str) -> Option<String> {
    if pull["merged_at"].is_null() {
        return None;
    }
    if pull["merge_commit_sha"]
        .as_str()
        .is_some_and(|m| !m.is_empty() && m != sha)
    {
        return None;
    }
    pull["title"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from)
}

/// `merged_commits`'s log from git: the first-parent history of `head`.
fn merged_commits_of(head: &str) -> Vec<(String, String)> {
    let Ok(out) = git(&[
        "log",
        "--first-parent",
        &format!("--max-count={MERGED_COMMITS_MAX}"),
        "--format=%H%x1f%B%x1e",
        head,
    ]) else {
        return commit_message(head)
            .map(|m| vec![(head.to_string(), m)])
            .unwrap_or_default();
    };
    out.split('\u{1e}')
        .filter_map(|rec| {
            let (sha, message) = rec.trim_start_matches('\n').split_once('\u{1f}')?;
            let sha = sha.trim().to_string();
            (!sha.is_empty()).then(|| (sha, message.trim().to_string()))
        })
        .collect()
}

/// The files a commit changed against its first parent (paths from the repository root); None for a root commit or
/// when git can't tell.
fn commit_files(sha: &str) -> Option<Vec<String>> {
    git(&["diff", "--name-only", &format!("{sha}^1"), sha])
        .ok()
        .map(|f| {
            f.lines()
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
}

/// The files a commit changed against its first parent, relative to the current directory (the workspace); None
/// for a root commit or when git can't tell.
fn commit_files_in_workspace(sha: &str) -> Option<Vec<String>> {
    git(&[
        "-c",
        "core.quotePath=false",
        "diff",
        "--name-only",
        "--relative",
        &format!("{sha}^1"),
        sha,
    ])
    .ok()
    .map(|f| {
        f.lines()
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    })
}

/// Whether a commit's files are only a commit-back's, `.bitmap` or bit.lock among them.
fn only_commit_back_files(files: &[String]) -> bool {
    let name = |f: &String| f.rsplit('/').next().unwrap_or(f).to_string();
    !files.is_empty()
        && files
            .iter()
            .all(|f| COMMIT_BACK_FILES.contains(&name(f).as_str()))
        && files
            .iter()
            .any(|f| matches!(name(f).as_str(), ".bitmap" | "bit.lock"))
}

/// A release's `.bitmap` commit-back: the default commit-back message (whatever it changed), or another `[skip ci]`
/// message with only `.bitmap` / bit.lock and lockfiles changed.
fn is_commit_back(sha: &str, message: &str) -> bool {
    without_released_trailer(message) == COMMIT_BACK_MESSAGE
        || (message.contains("[skip ci]")
            && commit_files(sha).is_some_and(|f| only_commit_back_files(&f)))
}

/// Whether a commit changed files under the current directory (the workspace) other than a commit-back's, against
/// its first parent. Unknown (a root commit, git failing): yes.
fn commit_changes_workspace(sha: &str) -> bool {
    match git(&[
        "diff",
        "--name-only",
        "--relative",
        &format!("{sha}^1"),
        sha,
    ]) {
        Ok(files) => files.lines().any(|f| {
            !f.is_empty() && !COMMIT_BACK_FILES.contains(&f.rsplit('/').next().unwrap_or(f))
        }),
        Err(_) => true,
    }
}

/// `ci merge`: the run, then - on a failure before its export - its rollback, and the summary.
pub fn merge(opts: MergeOptions) -> Result<()> {
    let redirect = if opts.json {
        StdoutToStderr::start()
    } else {
        None
    };
    let st = Style::detect();
    let mut sum = Summary::new("merge");
    let mut guard = None;
    let r = run_merge(&st, &opts, &mut sum, &mut guard);
    // after the export and its commit-back: a failed Ripple CI build has nothing to roll back
    let ran = r.is_ok();
    let report_opts = ReportOptions {
        wait: opts.wait,
        timeout: opts.wait_timeout,
        interval: opts.wait_interval,
        simulate: false,
        dry_run: false,
        no_export: false,
    };
    let r = report::check_release(&st, r, &mut sum, &report_opts);
    finish_run(
        &st,
        r,
        &mut sum,
        guard.as_ref().filter(|_| !ran),
        redirect,
        opts.json,
    )
}

fn run_merge(
    st: &Style,
    opts: &MergeOptions,
    sum: &mut Summary,
    guard: &mut Option<Rollback>,
) -> Result<()> {
    let started = Instant::now();
    let build = opts.build.resolve(&[]);
    if let Some(s) = &opts.auto_merge_resolve {
        if !matches!(s.as_str(), "ours" | "theirs" | "manual") {
            bail!("--auto-merge-resolve must be one of the following: [ours, theirs, manual]");
        }
    }
    println!(" {}", st.bold(bit_core::cmds!("{BIT} ci merge")));
    sum.lane = Some("main".into());
    // the merge exports to bit.cloud: without a token it fails now, before any work
    token::require(&ws()?, &[])?;
    let initial_sha = git(&["rev-parse", "HEAD"])?;
    // read before the pull below moves HEAD: the merged commit's context
    let git_ctx = git_context(st, GitEvent::Merge, opts.verbose);
    sum.set_git(git_ctx.clone());
    // from here the run changes the workspace: a failure puts it back
    *guard = Some(Rollback::capture(&ws()?)?);
    let merged = (initial_sha.clone(), commit_message(&initial_sha).ok_or_else(|| anyhow!("Failed to get commit message from git. Please provide a message using --message option."))?);
    // the commits this run releases, for their bump keywords, are read after the pull below (it can bring in later
    // merges, released here too). When releases commit `.bitmap` back, which marks where the last one was, it's every
    // commit since it; without the commit-back (--no-bitmap-commit, --skip-push, a workspace releasing through the
    // release pull request, which commits nothing back) or one that can't be told apart (manifest mode: its
    // commit-backs change its manifests' versions too) nothing marks it: the merged commit, and what the pull brings
    let manifest = ws().is_ok_and(|w| w.is_manifest_mode());
    let release_pr = ws().ok().and_then(|w| release::mode(&w, None).ok()) == Some(ReleaseMode::Pr);
    let commit_back_marks = !(opts.no_bitmap_commit || opts.skip_push || release_pr || manifest);
    let current_lane = ws()?.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l));
    // the lane's components and heads, read before leaving it: their lane-only config is restored on main below
    let mut lane_components = std::collections::HashMap::new();
    if let Some(l) = &current_lane {
        let w = ws()?;
        if let Some(lane) =
            bit_core::heads::Lane::load(&bit_core::repo::Repository::open(&w.scope_path)?, l)?
        {
            lane_components = lane.components;
        }
        sum.phase("switch");
        note(
            st,
            &format!("currently on lane {}, switching to main", l.name),
        );
        ci_switch(st, "main", false)?;
        // components the lane created are new on main: tagged below as their first version
        let reset = bit_core::switch::reset_lane_components_to_new(&ws()?)?;
        if !reset.is_empty() {
            note(
                &st,
                &format!(
                    "{} component(s) created on the lane are new on main",
                    reset.len()
                ),
            );
        }
        println!(" {} switched to main lane", st.green("✓"));
    }

    sum.phase("git pull");
    let default = default_branch(st);
    section(
        st,
        &format!("⬇️  Pulling latest git changes from {default}"),
    );
    let dirty = !git(&["status", "--porcelain"])?.is_empty();
    // popped only when the push made a stash: with core.autocrlf (Git for Windows' default) status can list a file
    // whose content is unchanged, and the push then saves nothing ("No local changes to save")
    let stash_top = || git(&["rev-parse", "-q", "--verify", "refs/stash"]).ok();
    let mut stashed = false;
    if dirty {
        note(st, "stashing uncommitted changes before rebase");
        let before = stash_top();
        git(&["stash", "push", "-u", "-m", "CI merge temporary stash"])?;
        stashed = stash_top() != before;
    }
    let pulled = git(&["pull", "--rebase", "origin", &default]);
    if stashed {
        // a failed pull gets the changes back too
        note(st, "restoring stashed changes after rebase");
        git(&["stash", "pop"])?;
    }
    pulled?;
    println!(" {} pulled the latest git changes", st.green("✓"));
    let log = merged_commits_of("HEAD");
    let mut released_commits = match commit_back_marks
        .then(|| merged_commits(&log, &commit_changes_workspace, &is_commit_back))
        .flatten()
    {
        Some(c) => c,
        None => pulled_onto(&log, &merged, &commit_changes_workspace),
    };
    // (the newest commit, when another merge's, counts as the others do: when it changed the workspace)
    if released_commits.first().is_some_and(|(sha, m)| {
        *sha != merged.0 && !is_commit_back(sha, m) && !commit_changes_workspace(sha)
    }) {
        released_commits.remove(0);
    }
    // (the version message is said once what's changed is known: only the merges this run releases changes of)
    let message_commits = released_commits.clone();
    let (bump_commits, pulls) = if opts.release.is_none() {
        with_pull_titles(released_commits)
    } else {
        (released_commits, Default::default())
    };
    // git moved the checkout to the default branch's head: that's what a failure from here goes back to
    let guard = guard.insert(Rollback::capture(&ws()?)?);

    sum.phase("checkout");
    section(st, "🔄 Checking out to main head");
    import_current_objects()?;
    let strategy = match (&opts.auto_merge_resolve, opts.force_theirs) {
        (_, true) => bit_core::checkout::Strategy::ForceTheirs,
        (Some(s), _) => bit_core::checkout::Strategy::parse(s)?,
        (None, false) => bit_core::checkout::Strategy::ForceOurs,
    };
    let manual = opts.auto_merge_resolve.as_deref() == Some("manual");
    let w = ws()?;
    guard.capture_sources(&w)?;
    let prog = crate::progress_view::Progress::start("checkout");
    let r = bit_core::checkout::checkout(
        &w,
        &Remote::new(),
        &bit_core::checkout::Options {
            to: bit_core::checkout::To::Head,
            patterns: Vec::new(),
            all: false,
            strategy,
            workspace_only: false,
        },
    );
    prog.finish();
    let r = r?;
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!(
            "checked out {} component{}",
            r.checked.len(),
            if r.checked.len() == 1 { "" } else { "s" }
        )),
        st.dim(&format!("{} up to date", r.up_to_date))
    );
    if !lane_components.is_empty() && restore_lane_config(&ws()?, &lane_components)? {
        note(&st, "restored config changes from lane");
    }
    if r.workspace_deps
        .as_ref()
        .is_some_and(|d| !d.conflicts.is_empty())
    {
        println!(
            " {} workspace.jsonc conflicts detected during checkout",
            st.red("✖")
        );
        note(
            &st,
            bit_core::cmds!("to resolve them, run: {BIT} checkout head"),
        );
        bail!("Cannot complete CI merge due to workspace.jsonc conflicts. Please run \"{BIT} checkout head\" and fix the conflicts manually.");
    }
    let conflicted: Vec<String> = r
        .checked
        .iter()
        .filter(|c| !c.conflicts.is_empty())
        .map(|c| c.id.to_string())
        .collect();
    if manual && !conflicted.is_empty() {
        println!(" {} merge conflicts detected during checkout:", st.red("✖"));
        for id in &conflicted {
            println!("   {}", st.yellow(&format!("- {id}")));
        }
        note(
            &st,
            bit_core::cmds!("to resolve them, run: {BIT} checkout head"),
        );
        bail!("Cannot complete CI merge due to unresolved conflicts. Please resolve conflicts manually and try again.");
    }

    // manifest mode: packages released before that the workspace doesn't track yet (a CI run never creates git tags):
    // their last released versions, for the tag to compare the API with and continue from
    let released = bit_core::impact::import_untagged_releases(&ws()?, &Remote::new());
    if !released.is_empty() {
        note(st, &continued_note(&released));
    }

    sum.phase("status");
    verify_status(st, opts.strict)?;
    // (manifest mode: a soft tag already released - the lock not committed back after it - settled first, so what
    // `--persist` finds below is what's still to tag)
    if ws()?.is_manifest_mode() {
        bit_core::snap::settle_soft_tags(&ws()?, Some(&Remote::new()))?;
    }
    let w = ws()?;
    let status = bit_core::status::status(&w)?;
    let soft_tagged = status.components.iter().any(|c| c.soft_tagged);
    // what the tag finds changed: what the merges' keywords can apply to
    let changed: Vec<String> = status
        .components
        .iter()
        .filter(|c| (c.is_new && !c.is_invalid()) || c.is_modified() || c.pending_delete)
        .map(|c| c.id.to_string())
        .collect();

    sum.phase("tag");
    section(st, "📦 Component Operations");
    let cfg = ci_config(&w);
    // the merges' bump keywords, read once (it says what it found): each applies to the components its own merge
    // changed - not to the others this run releases with it, nor to a later merge's when its own tagged nothing
    let dirs: Vec<(String, String)> = w
        .bitmap()
        .map(|b| {
            b.entries
                .iter()
                .map(|e| {
                    (
                        e.id().to_string(),
                        e.root_dir().trim_end_matches('/').to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    // the version message: the merges whose changes this run releases (not one that changed no component - a README
    // merge whose own run tagged nothing)
    let message = match &opts.message {
        Some(m) => m.clone(),
        None => {
            let changed_dirs: Vec<(String, String)> = dirs
                .iter()
                .filter(|(id, _)| changed.contains(id))
                .cloned()
                .collect();
            release_message(&message_commits, &merged, &is_commit_back, &|sha| {
                releases_changes(commit_files_in_workspace(sha), &changed_dirs)
            })
        }
    };
    let keyword_bumps = if opts.release.is_none() {
        let (merges, by_push) = merge_groups(&bump_commits, &pulls, &pushed_commits());
        if by_push > 0 {
            note(&st, &format!("{by_push} commit(s) of this push grouped as one merge for their bump keyword: their pull request isn't known"));
        }
        let (bumps, explained) = merge_bumps(
            &cfg,
            &bump_commits,
            &merges,
            &commit_files_in_workspace,
            &dirs,
        );
        // (a deletion is a patch, keyword or not: its version only records the removal, as the comment says)
        let deleted: std::collections::HashSet<String> = status
            .components
            .iter()
            .filter(|c| c.pending_delete)
            .map(|c| c.id.to_string())
            .collect();
        let kept: Vec<String> = changed
            .iter()
            .filter(|id| !deleted.contains(*id))
            .cloned()
            .collect();
        let releases = keyword_releases(&bumps, &explained, &kept);
        say_merge_bumps(&st, &bumps, &releases, &bump_commits, &merged.0);
        releases
            .into_iter()
            .map(|(id, (bump, _))| (id, bump.to_string()))
            .collect::<std::collections::HashMap<String, String>>()
    } else {
        Default::default()
    };
    let release = match &opts.release {
        Some(r) => {
            note(&st, &format!("using explicit version bump: {r}"));
            r.clone()
        }
        // (said with what's tagged, below: a run tagging nothing has no bump to explain)
        None => "patch".into(),
    };
    // no release type asked for (flag or keyword): each component's API change picks its own - breaking → major, new
    // API → minor, else patch (a type change to review: minor)
    let from_api = opts.release.is_none() && crate::remote_cmds::api_bump_by_default();
    // (every changed component bumped by a keyword: the API isn't needed)
    let needs_api = from_api && changed.iter().any(|id| !keyword_bumps.contains_key(id));
    let tag_opts = bit_core::snap::TagOpts {
        release,
        exact: None,
        pre_id: opts.pre_id.clone(),
        auto_release: opts.auto_release.clone(),
        increment_by: opts.increment_by,
        unmodified: false,
        snapped: false,
        skip_auto_tag: false,
        ignore_issues: None,
        soft: false,
        persist: soft_tagged,
        ignore_newest: false,
        detach_head: false,
        versions: opts.versions.clone(),
        releases: None,
        exact_releases: (!keyword_bumps.is_empty()).then(|| keyword_bumps.clone()),
    };
    let mut tag_opts = tag_opts;
    sum.record_api(&w, true);
    // the API couldn't be worked out: a merge bumping by it stops (nothing found isn't "no API change") - a release
    // type given (a flag, or the commit message) merges without it
    let api_error = sum
        .impact
        .as_ref()
        .and_then(|i| i.types.as_ref())
        .and_then(|t| t.api_error.clone());
    if let (Some(why), true, None) = (&api_error, needs_api, &opts.versions) {
        bail!("API not checked: {why}\n  ci merge bumps each component by its API change and couldn't work it out. fix the cause, or give the release type (--patch, --minor or --major, or in the commit message) to merge without it");
    }
    let mut reviewed: Vec<String> = Vec::new();
    if from_api && opts.versions.is_none() {
        let mut releases: std::collections::HashMap<String, String> = sum
            .api
            .iter()
            .map(|(id, (bump, _))| (id.clone(), bit_core::snap::api_release(bump).to_string()))
            .collect();
        // (not one a keyword's release overrides)
        reviewed.extend(
            sum.api
                .iter()
                .filter(|(id, (b, _))| *b == "review" && !keyword_bumps.contains_key(*id))
                .map(|(id, _)| id.clone()),
        );
        // the dependents it takes along: bumped by their API change through their changed dependencies, as `bitx tag`
        // bumps them
        // (from the components whose own API changed: a change that leaves it as it was can't change theirs)
        let api_changed: std::collections::HashSet<bit_core::models::ComponentId> = sum
            .api
            .iter()
            .filter(|(_, (b, _))| *b != "patch")
            .map(|(id, _)| bit_core::models::ComponentId::parse_scoped(id).0)
            .collect();
        if opts.auto_release.is_none() && !soft_tagged && !api_changed.is_empty() {
            let (dependents, pass) = bit_core::api::dependent_changes(&w, Some(&api_changed));
            for (id, c) in &dependents {
                let bump = bit_core::api::bump(c);
                // (a type TypeScript couldn't compare across the versions: nothing to show changed - a patch, said)
                if bump == "review" {
                    note(&st, &format!("{id}: types naming its dependencies' couldn't be compared across the versions - bumped as a patch"));
                    continue;
                }
                if let Some(line) =
                    bit_core::api::summary_line(c).filter(|_| !bit_core::api::only_internal(c))
                {
                    note(
                        &st,
                        &format!("{id}: API changed through its dependencies ({line})"),
                    );
                }
                releases.insert(
                    id.to_string(),
                    bit_core::snap::api_release(bump).to_string(),
                );
            }
            if let Some(why) = pass
                .api_error
                .as_deref()
                .or(pass.skipped.as_deref())
                .filter(|_| !pass.ran)
            {
                note(&st, &format!("dependents' API not compared through their dependencies ({}): bumped as patches", crate::component_cmds::typescript_why(why)));
            }
        }
        // (a recovery re-adds its API: at least a minor, as the pull request's report promised - unless a keyword's
        // release says otherwise)
        let mut floored = releases.clone();
        bit_core::snap::floor_recoveries(&w, &mut floored);
        for (id, r) in floored {
            if !keyword_bumps.contains_key(&id) {
                releases.insert(id, r);
            }
        }
        tag_opts.releases = Some(releases);
    }
    let t = Instant::now();
    let prog = crate::progress_view::Progress::start("tag");
    let tagged = bit_core::snap::tag(&w, &message, &[], &tag_opts);
    prog.finish();
    let tagged = tagged?;
    guard
        .snapped
        .extend(tagged.snapped.iter().map(|s| s.id.clone()));
    sum.record_released(&tagged.snapped);
    if tagged.snapped.is_empty() {
        println!(" {} no components to tag", st.dim("·"));
    } else {
        if opts.release.is_none()
            && tagged
                .snapped
                .iter()
                .any(|s| !s.auto && !keyword_bumps.contains_key(&s.id.to_string()))
        {
            if crate::remote_cmds::api_bump_by_default() {
                note(&st, "no specific version bump in the commit message: each component bumped by its API change");
            } else {
                note(
                    &st,
                    "no specific version bump in the commit message: patch (api_bump is off)",
                );
            }
        }
        println!(
            " {} {}  {}",
            st.green("✓"),
            st.bold(&format!(
                "tagged {} component{}",
                tagged.snapped.len(),
                if tagged.snapped.len() == 1 { "" } else { "s" }
            )),
            st.dim(&crate::progress_view::duration(t.elapsed()))
        );
        for s in tagged.snapped.iter().filter(|s| !s.auto).take(12) {
            println!(
                "   {} {}@{}{}",
                st.cyan("◆"),
                s.id,
                s.tag.as_deref().unwrap_or(&s.hash),
                if s.removed {
                    st.dim(" (deleted)")
                } else {
                    String::new()
                }
            );
        }
        // what `bitx tag` says of them too: a type change syntax couldn't judge went in as a feature
        if !reviewed.is_empty() {
            println!("   {}", st.dim(&format!("{}: type changes bumped as features - {BIT} api --diff to check they don't break callers", reviewed.join(", "))));
        }
        if let Some(why) = &api_error {
            println!("   {} API not checked: {why}", st.yellow("⚠"));
        }
    }
    // what this run released: the lane cleanup doesn't count it as unreleased
    let mut released: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if !tagged.snapped.is_empty() {
        let versions: Vec<(bit_core::models::ComponentId, String)> = tagged
            .snapped
            .iter()
            .map(|s| (s.id.clone(), s.hash.clone()))
            .collect();
        build_in_ci(
            st,
            sum,
            &versions,
            build,
            bit_core::build_pipeline::Deploy::Tag,
        )?;
        sum.phase("export");
        match export_once(st, git_ctx.as_ref(), sum, guard)? {
            Ok(_) => {}
            Err(msg) => bail!("{msg}"),
        }
        for s in &tagged.snapped {
            released.insert(s.id.to_string(), s.hash.clone());
        }
        if opts.no_bitmap_commit {
            note(st, "skipping the .bitmap commit (--no-bitmap-commit): the new versions are in the scope, no git commit on the default branch");
        } else {
            sum.phase("git push");
            commit_and_push(st, &cfg, &default, opts.verbose, opts.skip_push)?;
        }
    } else if current_lane.is_some() && !opts.no_bitmap_commit {
        sum.phase("git push");
        note(st, "no components were tagged; committing main's .bitmap");
        commit_and_push(st, &cfg, &default, opts.verbose, opts.skip_push)?;
    } else if !opts.no_bitmap_commit && !release_pr && workspace_versions_moved() {
        // nothing to tag, yet the checkout moved the workspace's versions to bit.cloud's newer ones: a release whose
        // commit-back never landed (bit.cloud completed a queued export after its run failed) - committed back now,
        // so the repository records what was released
        sum.phase("git push");
        note(st, "no components were tagged, but bit.cloud has newer versions this repository doesn't record (a release whose commit-back didn't land): committing them back");
        commit_and_push(st, &cfg, &default, opts.verbose, opts.skip_push)?;
    } else {
        note(
            &st,
            "no components were tagged, skipping export and git operations",
        );
    }
    // "merged PR" only for a pull request's merge: a direct push to the default branch has none (its push said so)
    if let Some(n) = git_ctx.as_ref().and_then(|g| g.pr_number) {
        println!(" {} merged PR #{n}", st.green("✓"));
    }

    sum.phase("lane cleanup");
    let lane = merged_lane(
        st,
        current_lane.as_ref(),
        opts.lane_name.as_deref(),
        &initial_sha,
    );
    if let (true, Some(l)) = (opts.change_request, &lane) {
        sum.phase("change request");
        run::close_merged_change_request(st, sum, l)?;
        sum.phase("archive");
        section(st, "🧹 Archiving the Lane");
    }
    // the other merges this run released (their own runs cancelled, or still pending and to find nothing): their
    // pull requests' lanes are archived here too
    let others = other_merges_lanes(st, &bump_commits, &initial_sha, lane.as_ref());
    lane_cleanup(st, lane, &released);
    for l in others {
        if opts.change_request {
            if let Err(e) = run::close_merged_change_request(st, sum, &l) {
                println!(
                    " {} couldn't close the change request of {l}: {}",
                    st.yellow("⚠"),
                    short_reason(&format!("{e:#}"))
                );
            }
        }
        lane_cleanup(st, Some(l), &released);
    }
    println!(
        "\n {} {}  {}",
        st.green("✓"),
        st.bold("merge completed"),
        st.dim(&crate::progress_view::duration(started.elapsed()))
    );
    Ok(())
}

/// A Version's aspect config (legacy's `extensions.toConfigObject()`): each extension's non-empty config, without
/// `__specific`, by its id with version.
fn config_object(version: &Value) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    for ext in version["extensions"].as_array().into_iter().flatten() {
        let Some(mut config) = ext["config"].as_object().cloned() else {
            continue;
        };
        config.remove("__specific");
        if config.is_empty() {
            continue;
        }
        let Some(id) = bit_core::models::ext_id(ext) else {
            continue;
        };
        let id = match ext["extensionId"]["version"].as_str() {
            Some(v) if !id.contains('@') => format!("{id}@{v}"),
            _ => id,
        };
        out.insert(id, Value::Object(config));
    }
    out
}

/// legacy's `restoreLaneConfigChanges`: the switch to main checked out main's config, so each tracked lane
/// component's aspect config that differs from its main head's goes into its `.bitmap` config, and the tag carries
/// it (an `env set` made on the lane survives the merge). Whether `.bitmap` changed.
fn restore_lane_config(
    w: &Workspace,
    lane_components: &std::collections::HashMap<bit_core::models::ComponentId, String>,
) -> Result<bool> {
    use bit_core::models::{ModelComponent, Version};
    let repo = bit_core::repo::Repository::open(&w.scope_path)?;
    let mut bitmap = w.bitmap()?;
    let mut changed = false;
    for (id, head) in lane_components {
        let Some(entry) = bitmap.entries.iter_mut().find(|e| e.id() == *id) else {
            continue;
        };
        let Some(lane_version) = Version::load(&repo, head)? else {
            println!("   could not load the Version object of {id} on the lane");
            continue;
        };
        let lane_config = config_object(&lane_version.value);
        if lane_config.is_empty() {
            continue;
        }
        let main_head = ModelComponent::load(&repo, id)?.and_then(|m| m.head());
        let main_config = match main_head {
            Some(h) => Version::load(&repo, &h)?
                .map(|v| config_object(&v.value))
                .unwrap_or_default(),
            None => serde_json::Map::new(),
        };
        for (aspect, config) in lane_config {
            if main_config.get(&aspect) == Some(&config) {
                continue;
            }
            let Some(o) = entry.value.as_object_mut() else {
                continue;
            };
            let entry_config = o
                .entry("config")
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if let Some(c) = entry_config.as_object_mut() {
                if c.get(&aspect) != Some(&config) {
                    c.insert(aspect, config);
                    changed = true;
                }
            }
        }
    }
    if changed {
        w.write_bitmap(&bitmap)?;
    }
    Ok(changed)
}

/// Stage everything but `.bit` and `node_modules`, commit as Bit CI, rebase on origin, push (legacy).
fn commit_and_push(
    st: &Style,
    cfg: &Value,
    default: &str,
    verbose: bool,
    skip_push: bool,
) -> Result<()> {
    section(st, "🔄 Git Operations");
    git(&["config", "user.email", "bit-ci[bot]@bit.cloud"])?;
    git(&["config", "user.name", "Bit CI"])?;
    let before = git(&["status", "--porcelain"])?;
    note(
        st,
        &format!(
            "git status before commit: {} files",
            before.lines().filter(|l| !l.is_empty()).count()
        ),
    );
    for l in before.lines().filter(|l| !l.is_empty()) {
        note(st, &format!("  {l}"));
    }
    if verbose && !before.is_empty() {
        if let Ok(d) = git(&["diff"]) {
            println!("{d}");
        }
    }
    // everything the run changed (a checkout may touch more than .bitmap and lockfiles), but never the local scope,
    // the install, or what a build or the job's caches put in the workspace - a workspace's .gitignore may lack them
    let mut add: Vec<String> = ["add", "-A", "--", "."].map(String::from).to_vec();
    add.extend(NEVER_COMMITTED.iter().map(|p| format!(":(exclude){p}")));
    if git(&add.iter().map(String::as_str).collect::<Vec<_>>()).is_err() {
        git(&["add", "-A", "--", "."])?;
        let mut reset = vec!["reset", "-q", "--"];
        reset.extend(NEVER_COMMITTED);
        git(&reset)?;
    }
    let message = custom_commit_message(st, cfg);
    // what this run released: the commit-back goes on top of it, unless main moved meanwhile (below)
    let released = git(&["rev-parse", "HEAD"])?;
    let committed = if git(&["diff", "--cached", "--quiet"]).is_ok() {
        note(st, "nothing to commit");
        false
    } else {
        git(&["commit", "-m", &message])?;
        true
    };
    // the push: on top of the default branch as it is - another push landing between the pull and the push
    // (another run's commit-back, a merge) is pulled again, a few times
    for attempt in 1..=PUSH_TRIES {
        git(&["pull", "--rebase", "origin", default])?;
        // commits merged while this run released are under the commit-back now: it says what it released up to, so
        // the next run releases those commits with their bump keywords instead of taking them as released. Only
        // our own commit-back is amended: the rebase drops it when the default branch has the same change already,
        // and HEAD is then someone else's commit
        let ours_on_top = committed
            && git(&[
                "rev-list",
                "--count",
                "HEAD",
                "--not",
                &format!("refs/remotes/origin/{default}"),
            ])
            .ok()
            .as_deref()
                == Some("1");
        if ours_on_top
            && git(&["rev-parse", "HEAD^"]).ok().as_deref() != Some(released.as_str())
            && released_up_to(&commit_message("HEAD").unwrap_or_default()).is_none()
        {
            note(st, &format!("{default} moved while this run released: the commit-back marks {} as what it released", &released[..7.min(released.len())]));
            git(&[
                "commit",
                "--amend",
                "-q",
                "-m",
                &format!("{message}\n\n{RELEASED_TRAILER} {released}"),
            ])?;
        }
        if skip_push {
            note(st, "skipping git push (--skip-push)");
            return Ok(());
        }
        match git(&["push", "origin", default]) {
            Ok(_) => break,
            Err(e) if attempt < PUSH_TRIES && is_push_rejected(&format!("{e:#}")) => {
                note(st, &format!("{default} moved before the push (try {attempt}/{PUSH_TRIES}): pulling it again"));
            }
            Err(e) => return Err(e),
        }
    }
    println!(" {} pushed to {default}", st.green("✓"));
    Ok(())
}

/// What the commit-back never stages: the local scope and the install (as legacy excludes them), Bit's preview
/// bundle (a build's preview task writes it into the workspace), bitx's preview scratch dirs, and the CI caches the
/// managed GitLab job keeps in the project dir.
const NEVER_COMMITTED: &[&str] = &[
    ".bit",
    "node_modules",
    "public/bit-preview",
    ".bitx-preview",
    ".bitx-capsules",
    ".bitx-store",
    ".bitx-runtime",
];

/// How many times the commit-back is pulled onto the default branch and pushed.
const PUSH_TRIES: u32 = 3;

/// A push refused because the remote branch moved (not a permission or network error).
fn is_push_rejected(e: &str) -> bool {
    let l = e.to_ascii_lowercase();
    [
        "non-fast-forward",
        "fetch first",
        "[rejected]",
        "failed to update ref",
        "cannot lock ref",
        "stale info",
    ]
    .iter()
    .any(|m| l.contains(m))
}

/// `commitMessageScript` (its stdout), else legacy's default message.
fn custom_commit_message(st: &Style, cfg: &Value) -> String {
    if let Some(script) = cfg["commitMessageScript"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        note(
            st,
            &format!("running custom commit message script: {script}"),
        );
        let mut parts = script.split_whitespace();
        if let Some(cmd) = parts.next() {
            match Command::new(cmd).args(parts).output() {
                Ok(o) if o.status.success() => {
                    let m = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    if !m.is_empty() {
                        return m;
                    }
                }
                Ok(o) => note(
                    st,
                    &format!(
                        "failed to run custom commit message script: {}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    ),
                ),
                Err(e) => note(
                    st,
                    &format!("failed to run custom commit message script: {e}"),
                ),
            }
        }
    }
    COMMIT_BACK_MESSAGE.into()
}

/// The merged pull request's branch: the git host's API for the commit (GitHub's with GITHUB_TOKEN; GitLab's,
/// Azure DevOps' or Bitbucket's in their jobs), else the merge commit's message.
fn source_branch(st: &Style, sha: &str) -> Option<String> {
    match hosts::from_env() {
        Some(Ok(host)) => {
            if let Some(b) = host.merged_pull(sha).and_then(|p| p["head"]["ref"].as_str().map(String::from)).filter(|b| !b.is_empty()) {
                note(st, &format!("found source branch from {}: {b}", host.name()));
                return Some(b);
            }
            note(st, &format!("{} has no merged pull request for {}: reading the merge commit's message", host.name(), &sha[..sha.len().min(7)]));
        }
        // the job's git host couldn't be used: said, then the commit message is read
        Some(Err(e)) => note(st, &format!("couldn't ask the git host for the merged pull request ({e:#}): reading the merge commit's message")),
        None => {
            if let Some(b) = source_branch_from_github(sha) {
                note(st, &format!("found source branch from GitHub: {b}"));
                return Some(b);
            }
        }
    }
    let message = commit_message(sha)?;
    let after = |s: &str, prefix: &str, end: char| {
        s.split_once(prefix)
            .map(|(_, r)| r.split(end).next().unwrap_or("").to_string())
    };
    let not_default = |b: &String| b != "main" && b != "master" && !b.is_empty();
    // "Merge pull request #12 from owner/branch"
    if let Some(rest) = message
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("Merge pull request #"))
    {
        if let Some((_, from)) = rest.split_once(" from ") {
            if let Some((_, branch)) = from.split_once('/') {
                return Some(branch.trim().to_string());
            }
        }
    }
    after(&message, "Merge branch '", '\'')
        .filter(not_default)
        .or_else(|| {
            after(&message, "Merge remote-tracking branch 'origin/", '\'').filter(not_default)
        })
}

fn source_branch_from_github(sha: &str) -> Option<String> {
    let repo = std::env::var("GITHUB_REPOSITORY")
        .ok()
        .filter(|r| r.contains('/'))
        .or_else(azure_github_repo)?;
    merged_pull_from_github(&repo, sha)?["head"]["ref"]
        .as_str()
        .map(String::from)
}

/// The pull request that merged a commit (else the first one containing it), from GitHub's
/// `/repos/{repo}/commits/{sha}/pulls` (GITHUB_TOKEN; GITHUB_API_URL for an enterprise host).
fn merged_pull_from_github(repo: &str, sha: &str) -> Option<Value> {
    let token = std::env::var("GITHUB_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())?;
    let api = std::env::var("GITHUB_API_URL").unwrap_or_else(|_| "https://api.github.com".into());
    let agent: bit_core::platform::HttpAgent = bit_core::platform::http_agent("ci", |c| {
        c.timeout_global(Some(std::time::Duration::from_secs(10)))
            .http_status_as_error(false)
    });
    let mut resp = agent
        .get(&format!("{api}/repos/{repo}/commits/{sha}/pulls"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("Authorization", &format!("Bearer {token}"))
        .call()
        .ok()?;
    if resp.status().as_u16() >= 400 {
        return None;
    }
    let pulls: Value = serde_json::from_str(&resp.body_mut().read_to_string().ok()?).ok()?;
    pulls
        .as_array()?
        .iter()
        .find(|p| !p["merged_at"].is_null())
        .or_else(|| pulls.as_array()?.first())
        .cloned()
}

/// An Azure Pipelines build's GitHub repository (`owner/name`), whose pull requests GitHub's API has.
fn azure_github_repo() -> Option<String> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    var("TF_BUILD")?;
    (var("BUILD_REPOSITORY_PROVIDER").as_deref() == Some("GitHub"))
        .then(|| var("BUILD_REPOSITORY_NAME"))
        .flatten()
        .filter(|r| r.contains('/'))
}

/// The pull request that merged a commit, from the CI job's git host: GitLab's, Azure DevOps' or Bitbucket's API in
/// their jobs, else GitHub's.
fn merged_pull(repo: &str, sha: &str) -> Option<Value> {
    match hosts::from_env() {
        Some(host) => host.ok()?.merged_pull(sha),
        None => merged_pull_from_github(repo, sha),
    }
}

/// This checkout's git context for the export's push-options (bit_core::git_context), from the CI job's
/// environment, git and the git host's API. The header it makes is printed with `--verbose` or BITX_DEBUG.
fn git_context(st: &Style, event: GitEvent, verbose: bool) -> Option<GitContext> {
    let env = |k: &str| std::env::var(k).ok();
    let git_out = |args: &[&str]| git(args).ok();
    let ctx = bit_core::git_context::gather(
        event,
        &bit_core::git_context::Sources {
            env: &env,
            git: &git_out,
            merged_pull: &merged_pull,
        },
    );
    if verbose || std::env::var_os("BITX_DEBUG").is_some() {
        note(
            st,
            &format!(
                "export push-options: {}",
                bit_core::remote::push_options_header(ctx.as_ref())
            ),
        );
    }
    ctx
}

/// A branch's lane id (`lane_for_branch`); one that can't be worked out is said - the lane isn't archived.
fn branch_lane(st: &Style, branch: &str) -> Option<LaneId> {
    let found = ws().and_then(|w| lane_for_branch(&w, branch));
    match found {
        Ok(s) => {
            let id = LaneId::parse(&s);
            if id.is_none() {
                note(
                    st,
                    &format!("branch {branch}'s lane \"{s}\" isn't a lane id: no lane archived"),
                );
            }
            id
        }
        Err(e) => {
            note(
                st,
                &format!("couldn't work out branch {branch}'s lane ({e:#}): no lane archived"),
            );
            None
        }
    }
}

/// The merged pull request's lane: the workspace's, else `--lane-name`, else the merged branch's.
fn merged_lane(
    st: &Style,
    current: Option<&LaneId>,
    explicit: Option<&str>,
    initial_sha: &str,
) -> Option<LaneId> {
    section(st, "🧹 Lane Cleanup");
    if let Some(l) = current {
        note(st, &format!("found current lane: {}", l.name));
        Some(l.clone())
    } else if let Some(e) = explicit {
        note(st, &format!("using explicitly provided lane name: {e}"));
        match LaneId::parse(e).filter(|l| !l.scope.is_empty()) {
            Some(l) => Some(l),
            None => branch_lane(st, e),
        }
    } else {
        match source_branch(st, initial_sha) {
            // the release pull request's branch: CI's own, never snapped onto a lane
            Some(b)
                if ws()
                    .ok()
                    .and_then(|w| release::branch(&w, "").ok())
                    .as_deref()
                    == Some(b.as_str()) =>
            {
                None
            }
            Some(b) => {
                let id = branch_lane(st, &b);
                // (a branch that changed no component never got a lane; one whose deletion ran first lost it already)
                match &id {
                    Some(id) if matches!(remote_has_lane(id), Ok(false)) => note(st, &format!("source branch {b}: its lane {id} was never created, or the branch's deletion archived it already")),
                    Some(id) => note(st, &format!("source branch {b}: its lane {id} is archived")),
                    None => {}
                }
                id
            }
            // a direct push to the default branch (no pull request, no lane): nothing to clean up
            None => {
                note(st, "no pull request lane to archive");
                None
            }
        }
    }
}

/// The lanes of the merges a run released besides its own (`merged`, whose lane is `own`): each released commit's
/// pull request branch's (at most 20 commits asked).
fn other_merges_lanes(
    st: &Style,
    released: &[(String, String)],
    merged: &str,
    own: Option<&LaneId>,
) -> Vec<LaneId> {
    let mut out: Vec<LaneId> = Vec::new();
    for (sha, _) in released
        .iter()
        .filter(|(sha, m)| sha != merged && !is_commit_back(sha, m))
        .take(20)
    {
        let Some(branch) = source_branch(st, sha) else {
            continue;
        };
        let Some(l) = branch_lane(st, &branch) else {
            continue;
        };
        if own != Some(&l) && !out.contains(&l) {
            note(
                st,
                &format!(
                    "{} merged {branch} too: archiving its lane {l}",
                    &sha[..7.min(sha.len())]
                ),
            );
            out.push(l);
        }
    }
    out
}

/// Archive the pull request's lane - unless it carries other scopes' components not on their main yet (their own
/// repositories release them; the last release archives). Never fails the merge.
fn lane_cleanup(
    st: &Style,
    lane: Option<LaneId>,
    released: &std::collections::HashMap<String, String>,
) {
    let Some(lane) = lane else { return };
    // the branch's deletion runs too, and often archives the lane first (or the branch changed no component, and got
    // none): gone is what the cleanup wants - nothing to say, every merge
    if matches!(remote_has_lane(&lane), Ok(false)) {
        return;
    }
    match lane_releasable(&lane, released) {
        Ok(None) => {}
        Ok(Some(why)) => {
            println!(" {} keeping lane {lane}: {why}", st.yellow("⚠"));
            return;
        }
        Err(e) => {
            println!(
                " {} couldn't read lane {lane} before archiving it, keeping it: {e:#}",
                st.yellow("⚠")
            );
            return;
        }
    }
    match archive_lane(st, &lane) {
        Ok(true) => println!(" {} lane '{lane}' archived", st.green("✓")),
        Ok(false) => {}
        // (the lane's own "not found" only: a scope that isn't found, or an auth error, is an error)
        Err(e) if is_lane_not_found(&format!("{e:#}"), &lane) => {}
        Err(e) => println!(" {} error archiving lane '{lane}': {e:#}", st.red("✖")),
    }
}

/// A pull request's lane the remote doesn't have, at cleanup: never snapped (the branch changed no component), or
/// archived already (the branch's deletion run did it).
pub(super) fn no_remote_lane(lane: &LaneId) -> String {
    format!("no lane '{lane}' on the remote (the branch never snapped one, or it's archived already): nothing to archive")
}

/// A remote's answer that `lane` itself isn't there (bit.cloud: "lane with id: <lane> was not found").
fn is_lane_not_found(msg: &str, lane: &LaneId) -> bool {
    msg.contains(&format!("{lane} was not found"))
}

/// Why the lane must stay (None: archive it): components of scopes other than the workspace's whose lane head isn't
/// on their main yet.
fn lane_releasable(
    lane: &LaneId,
    released: &std::collections::HashMap<String, String>,
) -> Result<Option<String>> {
    let remote = Remote::new();
    let lanes = match remote.list_lanes(&lane.scope, &[lane.to_string()]) {
        Ok(l) => l,
        Err(e) if format!("{e:#}").contains("was not found") => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some((_, comps)) = lanes.into_iter().find(|(id, _)| id.name == lane.name) else {
        return Ok(None);
    };
    let w = ws()?;
    let own = w.default_scope()?.unwrap_or_default();
    let foreign: Vec<_> = comps
        .into_iter()
        .filter(|(id, _)| id.scope != own && !released.contains_key(&id.to_string()))
        .collect();
    if foreign.is_empty() {
        return Ok(None);
    }
    let repo = bit_core::repo::Repository::open(&w.scope_path)?;
    let ids: Vec<bit_core::models::ComponentId> =
        foreign.iter().map(|(id, _)| id.clone()).collect();
    bit_core::import::fetch_main_heads(&repo, &remote, &ids)?;
    let mut pending = Vec::new();
    for (id, head) in &foreign {
        let on_main = bit_core::models::ModelComponent::load(&repo, id)?.is_some_and(|m| {
            m.head().as_deref() == Some(head.as_str()) || m.tag_of(head).is_some()
        });
        if !on_main {
            pending.push(id.to_string());
        }
    }
    if pending.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "{} component(s) of other scopes aren't on their main yet ({})",
        pending.len(),
        pending.join(", ")
    )))
}

/// The note for the packages `import_untagged_releases` put at their released versions: how many, and which.
pub(super) fn continued_note(ids: &[bit_core::models::ComponentId]) -> String {
    let names: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    let (shown, more) = if names.len() > 10 {
        (&names[..10], format!(" +{} more", names.len() - 10))
    } else {
        (&names[..], String::new())
    };
    format!(
        "{} package{} continue{} the versions released to {} scope: {}{more}",
        names.len(),
        if names.len() == 1 { "" } else { "s" },
        if names.len() == 1 { "s" } else { "" },
        if names.len() == 1 { "its" } else { "their" },
        shown.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Outside every component, any changed file counts as a change of dependencies (so nothing is left out of a pull
    /// request's snap) - a manifest or lockfile of any toolchain - but docs, CI config and the like don't.
    #[test]
    fn any_file_outside_the_components_may_change_dependencies_but_docs() {
        for p in [
            "pyproject.toml",
            "uv.lock",
            "poetry.lock",
            "requirements-dev.txt",
            "pom.xml",
            "build.gradle.kts",
            "settings.gradle",
            "go.mod",
            "go.sum",
            "bunfig.toml",
            "deno.json",
            "package.json",
            "pnpm-lock.yaml",
            "Cargo.lock",
            "sub/workspace.jsonc",
            "tsconfig.json",
            "scripts/gen.mjs",
        ] {
            assert!(may_change_dependencies(p), "{p} counts");
        }
        for p in [
            "README.md",
            "docs/guide/intro.txt",
            "sub/docs/x.json",
            ".github/workflows/ci.yml",
            "LICENSE",
            "LICENSE-APACHE",
            "CHANGELOG.md",
            ".gitignore",
            "bit.lock",
            ".bitmap",
            "assets/logo.svg",
            "CONTRIBUTING.md",
        ] {
            assert!(!may_change_dependencies(p), "{p} doesn't count");
        }
    }

    #[test]
    fn a_released_deletion_is_labelled_deleted() {
        let id = bit_core::models::ComponentId::parse_scoped("acme.kitchen/salad").0;
        let mut r = Released::new(&id, Some("0.0.2"), "abcdef0123");
        assert_eq!(r.label(), "acme.kitchen/salad@0.0.2");
        r.removed = true;
        assert_eq!(r.label(), "acme.kitchen/salad@0.0.2 (deleted)");
        let lane = LaneId::parse("acme.kitchen/fix-x").unwrap();
        assert!(no_remote_lane(&lane).contains("never snapped one, or it's archived already"));
    }

    #[test]
    fn the_continued_versions_note_names_its_packages() {
        let ids: Vec<bit_core::models::ComponentId> = ["acme.kitchen/salad", "acme.kitchen/oven"]
            .iter()
            .map(|i| bit_core::models::ComponentId::parse_scoped(i).0)
            .collect();
        assert_eq!(
            continued_note(&ids[..1]),
            "1 package continues the versions released to its scope: acme.kitchen/salad"
        );
        assert_eq!(continued_note(&ids), "2 packages continue the versions released to their scope: acme.kitchen/salad, acme.kitchen/oven");
    }

    #[test]
    fn skip_tasks_token() {
        let (t, m) = extract_skip_tasks("fix: x [skip-tasks: GeneratePreview, ExtractSchema] done");
        assert_eq!(t, vec!["GeneratePreview", "ExtractSchema"]);
        assert_eq!(m, "fix: x done");
        let (t, m) = extract_skip_tasks("no token");
        assert!(t.is_empty());
        assert_eq!(m, "no token");
    }

    #[test]
    fn the_merged_commits_run_back_to_the_last_commit_back() {
        let c = |sha: &str, msg: &str| (sha.to_string(), msg.to_string());
        let all = |_: &str| true;
        // a commit-back is told by its content: here, "ccc"
        let back = |sha: &str, msg: &str| msg.contains("[skip ci]") && sha == "ccc";
        // the merged commit, then one whose run was cancelled, then the last release's commit-back
        let log = vec![
            c("aaa", "Merge #9"),
            c("bbb", "Merge #8\n\nBIT-BUMP-MINOR"),
            c("ccc", "chore: update .bitmap [skip ci]"),
            c("ddd", "BIT-BUMP-MAJOR"),
        ];
        let shas = |v: Option<Vec<(String, String)>>| {
            v.unwrap().into_iter().map(|(s, _)| s).collect::<Vec<_>>()
        };
        assert_eq!(shas(merged_commits(&log, &all, &back)), ["aaa", "bbb"]);
        // an earlier commit that changed nothing in the workspace doesn't count
        assert_eq!(
            shas(merged_commits(&log, &|s: &str| s != "bbb", &back)),
            ["aaa"]
        );
        // no commit-back found (a `[skip ci]` message that changed more isn't one): None - the caller takes the
        // merged commit and what its pull brought
        let log = vec![
            c("aaa", "Merge #9"),
            c("bbb", "docs [skip ci]"),
            c("ddd", "BIT-BUMP-MAJOR"),
        ];
        assert!(merged_commits(&log, &all, &back).is_none());
        // a run on the commit-back itself: nothing more
        let log = vec![c("ccc", "chore [skip ci]"), c("bbb", "BIT-BUMP-MAJOR")];
        assert_eq!(shas(merged_commits(&log, &all, &back)), ["ccc"]);
        assert!(merged_commits(&[], &all, &back).is_none());
        // a commit-back its run pushed after main moved: the commits under it, above what it released, count
        let moved = "chore: update .bitmap [skip ci]\n\nBitx-Released: 0000eee";
        let log = vec![
            c("ccc", moved),
            c("bbb", "Merge #8\n\nBIT-BUMP-MINOR"),
            c("0000eee111", "Merge #7"),
            c("ddd", "chore [skip ci]"),
        ];
        // (the next merge's run, on the commit-back)
        assert_eq!(shas(merged_commits(&log, &all, &back)), ["ccc", "bbb"]);
        // (and a later merge on top of it)
        let mut later = vec![c("fff", "Merge #10")];
        later.extend(log.clone());
        assert_eq!(shas(merged_commits(&later, &all, &back)), ["fff", "bbb"]);
        // what the trailer names isn't in the history read: only what's above the commit-back
        let log = vec![
            c("fff", "Merge #10"),
            c(
                "ccc",
                "chore: update .bitmap [skip ci]\n\nBitx-Released: 1234567",
            ),
            c("bbb", "x"),
        ];
        assert_eq!(shas(merged_commits(&log, &all, &back)), ["fff"]);
        assert_eq!(released_up_to(moved), Some("0000eee"));
        assert_eq!(
            without_released_trailer(&format!(
                "{COMMIT_BACK_MESSAGE}\n\nBitx-Released: 0123456789"
            )),
            COMMIT_BACK_MESSAGE
        );
        assert!(is_commit_back(
            "not-a-commit",
            &format!("{COMMIT_BACK_MESSAGE}\n\nBitx-Released: 0123456789")
        ));
        // without a commit-back to mark the last release: the merged commit and what the pull brought on top
        let log = vec![
            c("p2", "Merge #27"),
            c("docs", "docs"),
            c("p1", "Merge #26 BIT-BUMP-MINOR"),
            c("m", "Merge #25"),
            c("old", "BIT-BUMP-MAJOR"),
        ];
        let merged = c("m", "Merge #25");
        let got: Vec<String> = pulled_onto(&log, &merged, &|s: &str| s != "docs")
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert_eq!(got, ["p2", "p1", "m"]);
        assert_eq!(pulled_onto(&log, &c("gone", "x"), &all).len(), 1);
        // the version message: the merged commit's, or each released merge's subject
        let every = |_: &str| true;
        assert_eq!(
            release_message(&[c("m", "Merge #25")], &merged, &back, &every),
            "Merge #25"
        );
        assert_eq!(
            release_message(
                &[c("p2", "Merge #27\n\nx"), c("m", "Merge #25\n\nbody")],
                &merged,
                &back,
                &every
            ),
            "Merge #27\nMerge #25"
        );
        assert_eq!(
            release_message(
                &[c("ccc", "chore [skip ci]"), c("m", "Merge #25")],
                &merged,
                &back,
                &every
            ),
            "Merge #25"
        );
        // a merge that changed no released component (a README whose own run tagged nothing): not in the message
        assert_eq!(
            release_message(
                &[c("m", "Merge #58\n\nfix"), c("readme", "Merge #57 readme")],
                &merged,
                &back,
                &|s: &str| s != "readme"
            ),
            "Merge #58\n\nfix"
        );
        assert_eq!(
            release_message(
                &[c("p2", "Merge #59"), c("m", "Merge #57 readme")],
                &c("m", "Merge #57 readme"),
                &back,
                &|s: &str| s == "p2"
            ),
            "Merge #59"
        );
        assert_eq!(
            release_message(&[c("m", "Merge #57")], &merged, &back, &|_: &str| false),
            "Merge #25"
        );
        let dirs = vec![("acme/price".to_string(), "utils/price".to_string())];
        assert!(
            releases_changes(Some(vec!["utils/price/a.ts".into()]), &dirs)
                && releases_changes(Some(vec!["workspace.jsonc".into()]), &dirs)
                && releases_changes(None, &dirs)
        );
        assert!(!releases_changes(
            Some(vec!["README.md".into(), "docs/x.md".into()]),
            &dirs
        ));
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(
            only_commit_back_files(&f(&[".bitmap"]))
                && only_commit_back_files(&f(&["apps/web/bit.lock", "pnpm-lock.yaml"]))
        );
        assert!(
            !only_commit_back_files(&f(&["pnpm-lock.yaml"]))
                && !only_commit_back_files(&f(&[".bitmap", "src/a.ts"]))
                && !only_commit_back_files(&[])
        );
        assert!(only_commit_back_files(&f(&[
            "bit.lock",
            "Cargo.lock",
            "uv.lock",
            "deno.lock",
            "npm-shrinkwrap.json"
        ])));
        // the default commit-back message is one whatever it changed (a sha git can't read: no files to check)
        assert!(
            is_commit_back("not-a-commit", COMMIT_BACK_MESSAGE)
                && !is_commit_back("not-a-commit", "docs [skip ci]")
        );
    }

    #[test]
    fn a_push_refused_for_a_moved_branch_is_tried_again() {
        assert!(is_push_rejected(
            "git push origin main failed: ! [rejected] main -> main (fetch first)"
        ));
        assert!(is_push_rejected(
            "git push origin main failed: ! [rejected] main -> main (non-fast-forward)"
        ));
        assert!(!is_push_rejected(
            "git push origin main failed: remote: Permission to acme/shop.git denied"
        ));
        assert!(!is_push_rejected(
            "git push origin main failed: Could not resolve host: github.com"
        ));
    }

    #[test]
    fn the_largest_bump_of_the_merged_commits_wins() {
        let cfg = Value::Null;
        let m = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(s, m)| (s.to_string(), m.to_string()))
                .collect::<Vec<_>>()
        };
        let dirs = vec![("acme/c".to_string(), "c".to_string())];
        let in_c = |_: &str| Some(vec!["c/index.ts".to_string()]);
        // one pull request (its rebased commits): its largest keyword
        let pulls: std::collections::HashMap<String, String> = [
            ("a".to_string(), "#1".to_string()),
            ("b".to_string(), "#1".to_string()),
        ]
        .into_iter()
        .collect();
        let top = |cfg: &Value, commits: &[(String, String)]| {
            let (bumps, explained) = merge_bumps(cfg, commits, &pulls, &in_c, &dirs);
            keyword_releases(&bumps, &explained, &["acme/c".to_string()])
                .get("acme/c")
                .map(|(b, _)| *b)
        };
        assert_eq!(
            top(&cfg, &m(&[("a", "fix"), ("b", "x BIT-BUMP-MINOR")])),
            Some("minor")
        );
        assert_eq!(
            top(
                &cfg,
                &m(&[("a", "BIT-BUMP-MINOR"), ("b", "BIT-BUMP-MAJOR")])
            ),
            Some("major")
        );
        assert_eq!(top(&cfg, &m(&[("a", "fix"), ("b", "chore")])), None);
        // keywords off
        let off = serde_json::json!({ "useExplicitBumpKeywords": false });
        assert_eq!(top(&off, &m(&[("a", "BIT-BUMP-MAJOR")])), None);
        // conventional commits
        let cc = serde_json::json!({ "useConventionalCommitsForVersionBump": true });
        assert_eq!(
            top(&cc, &m(&[("a", "fix: x"), ("b", "feat(ui): y")])),
            Some("minor")
        );
        // a pull request's title, from a merged one whose merge commit it is
        let pr = serde_json::json!({ "merged_at": "2026-01-01", "merge_commit_sha": "abc", "title": "feat: x BIT-BUMP-MINOR" });
        assert_eq!(
            pull_title(&pr, "abc").as_deref(),
            Some("feat: x BIT-BUMP-MINOR")
        );
        assert_eq!(pull_title(&pr, "other"), None);
        assert_eq!(
            pull_title(
                &serde_json::json!({ "merged_at": null, "title": "t" }),
                "abc"
            ),
            None
        );
        assert_eq!(
            pull_title(
                &serde_json::json!({ "merged_at": "x", "title": "t" }),
                "abc"
            )
            .as_deref(),
            Some("t")
        );
    }

    /// A single-package repository: its root package (".") holds every file no deeper component does, but not the
    /// workspace's own files (configuration, lockfiles) - its keyword bumps it.
    #[test]
    fn a_root_package_owns_what_no_deeper_component_does() {
        let dirs = vec![
            ("acme/solo".to_string(), ".".to_string()),
            ("acme/lib".to_string(), "libs/lib".to_string()),
        ];
        assert_eq!(
            owner_of("src/index.ts", &dirs).map(String::as_str),
            Some("acme/solo")
        );
        assert_eq!(
            owner_of("package.json", &dirs).map(String::as_str),
            Some("acme/solo")
        );
        assert_eq!(
            owner_of("libs/lib/index.ts", &dirs).map(String::as_str),
            Some("acme/lib")
        );
        assert_eq!(owner_of("pnpm-lock.yaml", &dirs), None);
        assert_eq!(owner_of("workspace.jsonc", &dirs), None);
        assert!(
            is_workspace_config("pnpm-lock.yaml")
                && is_workspace_config("Cargo.lock")
                && !is_workspace_config("README.md")
        );
        let solo = vec![("acme/solo".to_string(), ".".to_string())];
        let m = vec![("a".to_string(), "feat: x BIT-BUMP-MINOR".to_string())];
        let none: std::collections::HashMap<String, String> = Default::default();
        let (bumps, explained) = merge_bumps(
            &Value::Null,
            &m,
            &none,
            &|_: &str| Some(vec!["src/x.ts".into()]),
            &solo,
        );
        assert_eq!(
            keyword_releases(&bumps, &explained, &["acme/solo".to_string()])
                .get("acme/solo")
                .map(|(b, _)| *b),
            Some("minor")
        );
    }

    /// Commits of one push whose pull request the git host didn't say (no token, a failure, too many asked) are one
    /// merge: a rebase's commits keep their pull request's keyword together.
    #[test]
    fn a_pushs_commits_without_a_known_pull_request_are_one_merge() {
        let c = |s: &str| (s.to_string(), String::new());
        let commits = vec![c("c3"), c("c2"), c("c1"), c("old")];
        let pushed: std::collections::HashSet<String> =
            ["c3", "c2", "c1"].iter().map(|s| s.to_string()).collect();
        let (g, n) = merge_groups(&commits, &Default::default(), &pushed);
        assert_eq!(
            (g.get("c1"), g.get("c3"), g.get("old"), n),
            (
                Some(&"push".to_string()),
                Some(&"push".to_string()),
                None,
                3
            )
        );
        // the push's known pull request takes the rest
        let pulls: std::collections::HashMap<String, u64> =
            [("c3".to_string(), 12)].into_iter().collect();
        let (g, n) = merge_groups(&commits, &pulls, &pushed);
        assert_eq!(
            (
                g.get("c1").map(String::as_str),
                g.get("c3").map(String::as_str),
                n
            ),
            (Some("#12"), Some("#12"), 2)
        );
        // one commit pushed: its own merge, nothing said
        let one: std::collections::HashSet<String> = ["c3".to_string()].into_iter().collect();
        assert_eq!(
            merge_groups(&commits, &Default::default(), &one),
            (Default::default(), 0)
        );
    }

    /// A branch with no lane says why as what merging does: a recovery is released, not "no component changed".
    #[test]
    fn no_lane_says_what_merging_does() {
        assert_eq!(
            no_lane_text(None),
            "not created: the branch changes no component"
        );
        let p = MergePreview {
            changed: ["acme/billing".to_string()].into_iter().collect(),
            recovered: ["acme/billing".to_string()].into_iter().collect(),
            ..Default::default()
        };
        assert!(no_lane_text(Some(&p))
            .contains("recovers acme/billing (deleted on bit.cloud), which merging releases"));
        assert!(!no_lane_text(Some(&p)).contains("changes no component"));
    }

    /// A keyword bumps the components its own merge changed: not a merge's that changed none (a README, released by
    /// nothing - its keyword doesn't carry over to the next merge), and not the others a batched run releases with it.
    #[test]
    fn a_keyword_bumps_only_what_its_own_merge_changed() {
        let cfg = Value::Null;
        let m = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(s, m)| (s.to_string(), m.to_string()))
                .collect::<Vec<_>>()
        };
        let dirs = vec![
            ("acme/price".to_string(), "utils/price".to_string()),
            ("acme/card".to_string(), "ui/card".to_string()),
            ("acme/ui".to_string(), "ui".to_string()),
        ];
        let files = |sha: &str| -> Option<Vec<String>> {
            Some(match sha {
                "readme" => vec!["README.md".into(), "docs/releases.md".into()],
                "price" => vec!["utils/price/index.ts".into()],
                "card" => vec!["ui/card/card.tsx".into()],
                "config" => vec!["workspace.jsonc".into()],
                _ => return None,
            })
        };
        let changed = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let none: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let run = |commits: &[(String, String)], ids: &[&str]| {
            let (bumps, explained) = merge_bumps(&cfg, commits, &none, &files, &dirs);
            keyword_releases(&bumps, &explained, &changed(ids))
                .into_iter()
                .map(|(id, (b, _))| (id, b))
                .collect::<Vec<_>>()
        };
        // a README-only merge's keyword, then a plain change: a patch (by API), not the README's minor
        assert_eq!(
            run(
                &m(&[
                    ("price", "fix: a comment"),
                    ("readme", "Merge pull request #57\n\nreadme BIT-BUMP-MINOR")
                ]),
                &["acme/price"]
            ),
            vec![]
        );
        // batched: the keyword's merge's component only (the deepest directory owns a file)
        let batch = m(&[("card", "Merge #60"), ("price", "Merge #53 BIT-BUMP-MINOR")]);
        assert_eq!(
            run(&batch, &["acme/card", "acme/price"]),
            vec![("acme/price".to_string(), "minor")]
        );
        // a workspace config change asks: the changed components no merge's files explain (a dependency bump)
        let cfg_batch = m(&[
            ("card", "Merge #61"),
            ("config", "deps: next BIT-BUMP-MAJOR"),
        ]);
        assert_eq!(
            run(&cfg_batch, &["acme/card", "acme/price"]),
            vec![("acme/price".to_string(), "major")]
        );
        // what a merge changed unknown (a root commit): as a config change
        assert_eq!(
            run(&m(&[("root", "initial BIT-BUMP-MINOR")]), &["acme/price"]),
            vec![("acme/price".to_string(), "minor")]
        );
        // commits of one pull request are one merge: the title's keyword on its last commit covers its other commits
        let pulls: std::collections::HashMap<String, String> = [
            ("card".to_string(), "#9".to_string()),
            ("price".to_string(), "#9".to_string()),
        ]
        .into_iter()
        .collect();
        let (bumps, explained) = merge_bumps(
            &cfg,
            &m(&[("card", "two\n\nfeat: a BIT-BUMP-MINOR"), ("price", "one")]),
            &pulls,
            &files,
            &dirs,
        );
        assert_eq!(bumps.len(), 1);
        assert_eq!(
            keyword_releases(&bumps, &explained, &changed(&["acme/card", "acme/price"])).len(),
            2
        );
    }

    #[test]
    fn only_the_lanes_own_not_found_is_already_removed() {
        let lane = LaneId::parse("acme.shop/fix-cart").unwrap();
        assert!(is_lane_not_found("Failed to delete remote lane 'acme.shop/fix-cart': bit.cloud didn't delete the lanes: lane with id: acme.shop/fix-cart was not found", &lane));
        assert!(!is_lane_not_found("scope acme.shop was not found", &lane));
        assert!(!is_lane_not_found(
            "lane with id: acme.shop/other was not found",
            &lane
        ));
        assert!(!is_lane_not_found("access denied: token not found", &lane));
    }

    #[test]
    fn pull_request_refs() {
        assert!(is_pull_request_ref("pull/10293"));
        assert!(is_pull_request_ref("pull/1/merge"));
        assert!(!is_pull_request_ref("feature/pull/1"));
        assert!(!is_pull_request_ref("pull/x"));
    }
}
