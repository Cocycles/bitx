//! `bitx ci run`'s release pull request (`--release-mode pr`, or `teambit.git/ci.release: "pr"`; manifest mode only -
//! `bitx ci init` writes the flag into a manifest-mode workspace's CI file): a merge to the default branch doesn't
//! tag. CI keeps one pull request, from the branch `bitx/release` (`teambit.git/ci.releaseBranch`, never the default
//! branch), whose commit is `bitx tag --soft` on the default branch's head: the next versions - each component's bump
//! from its API change since its last release, its dependents patched - written in `bit.lock` (`nextVersion`) and
//! where the packages declare their versions (Cargo.toml, pyproject.toml, package.json, pom.xml), and listed in its
//! description. Every merge regenerates it from the new head, so it never conflicts and is never stale.
//!
//! Merging it is the release: the run on the default branch finds the soft tags, tags exactly those versions
//! (`tag --persist`), builds with `--build` and exports; the merged pull request's lane is archived (its change
//! request closed) as on a merge that releases. Nothing is pushed to the default branch: the files already say the
//! released versions. `bit.lock` keeps their `nextVersion` until the next release pull request, which carries them
//! settled (a soft tag whose version the scope has is a released one: bit_core::snap::settle_soft_tags, which `bitx
//! tag` runs too in manifest mode, so a tag after pulling never tags a released version again).
//!
//! Without the flag (the default, and always in a `.bitmap` workspace) a merge is legacy's `ci merge`: tag, export
//! and commit the versions back on every merge - a CI file written before the release pull request keeps that.
//!
//! The release pull request's own runs only verify (no lane). GitHub starts no workflow for a push made with the job's
//! GITHUB_TOKEN (nor GitLab for CI_JOB_TOKEN's): the run that pushes it posts its "bitx" status on its commit
//! (`post_status`), so a required "bitx" check doesn't block it. For the workflow itself to run on it, check the
//! repository out with a token that can (a GitHub App's or a fine-grained one with contents and pull requests write).

use anyhow::{anyhow, bail, Result};
use bit_core::heads::LaneId;

use super::*;

/// The release pull request's branch, unless `teambit.git/ci.releaseBranch` names another.
pub const DEFAULT_BRANCH: &str = "bitx/release";
/// Found in the release pull request's description: the run edits only its own.
const MARKER: &str = "<!-- bitx-release -->";

/// How a merge to the default branch releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseMode {
    /// a release pull request with the next versions; merging it releases
    Pr,
    /// tag, export and commit back on every merge (legacy's `ci merge`)
    OnMerge,
}

pub fn parse_release_mode(s: &str) -> std::result::Result<ReleaseMode, String> {
    match s.trim() {
        "pr" | "release-pr" => Ok(ReleaseMode::Pr),
        "on-merge" | "merge" => Ok(ReleaseMode::OnMerge),
        other => Err(format!("\"{other}\" isn't a release mode: pr or on-merge")),
    }
}

/// `--release-mode`, else workspace.jsonc's `teambit.git/ci.release`, else on-merge: the release pull request is opted
/// into (`bitx ci init` writes `--release-mode pr` into a manifest-mode workspace's CI file), so a CI file written
/// before it keeps releasing on merge. Only manifest mode takes it: a `.bitmap` workspace's soft tags record release
/// types, not versions, so a release pull request couldn't name them or settle after its release.
pub(super) fn mode(ws: &Workspace, flag: Option<ReleaseMode>) -> Result<ReleaseMode> {
    let asked = flag.or_else(|| ci_config(ws)["release"].as_str().and_then(|s| parse_release_mode(s).ok())).unwrap_or(ReleaseMode::OnMerge);
    if asked == ReleaseMode::Pr && !ws.is_manifest_mode() {
        bail!("the release pull request (--release-mode pr, teambit.git/ci.release) needs a manifest-mode workspace (bit.lock); a .bitmap workspace releases on merge");
    }
    Ok(asked)
}

/// The release pull request's branch - never the default branch (CI pushes over it).
pub(super) fn branch(ws: &Workspace, default: &str) -> Result<String> {
    let b = ci_config(ws)["releaseBranch"].as_str().map(str::trim).filter(|b| valid_branch(b)).unwrap_or(DEFAULT_BRANCH).to_string();
    if b == default || b == "main" || b == "master" {
        bail!("teambit.git/ci.releaseBranch \"{b}\" is a default branch: the release pull request's branch is one CI owns and pushes over (bitx/release by default)");
    }
    Ok(b)
}

/// A push to the default branch in release-PR mode: the release when the head carries soft tags (the release pull
/// request merged), then the release pull request brought in step with what's left to release.
pub(super) fn merged(st: &Style, opts: &super::RunOptions, sum: &mut Summary, guard: &mut Option<Rollback>, default: &str) -> Result<()> {
    let started = Instant::now();
    println!(" {}", st.bold("bitx ci run · release pull request"));
    sum.lane = Some("main".into());
    sum.action = Some("release PR");
    let git_ctx = git_context(st, GitEvent::Merge, false);
    sum.set_git(git_ctx.clone());
    let w = ws()?;
    let release_branch = branch(&w, default)?;
    let initial_sha = git(&["rev-parse", "HEAD"])?;
    let current_lane = w.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l));
    *guard = Some(Rollback::capture(&w)?);
    let guard = guard.as_mut().expect("captured above");

    // the deletions a release pull request's commit released by taking them out of bit.lock (main keeps no entry for
    // a directory that's gone): back with their planned versions, for the tag below to record them. Only a release
    // commit's (its message lists them) - a pull request dropping an entry releases nothing - and from the commit
    // before it, so a later merge's run still finds them when the release's own run didn't finish (cancelled)
    let mut restored_ids: Vec<String> = Vec::new();
    if !opts.dry_run {
        for (release, planned) in release_deletions(&w.root) {
            let root = w.root.to_string_lossy().to_string();
            let Ok(before) = git(&["-C", &root, "show", &format!("{release}^1:./bit.lock")]) else { continue };
            let restored = bit_core::workspace::manifest::restore_released_deletions(&w.root, &before, &planned)?;
            if !restored.is_empty() {
                bit_core::progress::log(&format!("ci: deletions the release commit {release} took out of bit.lock: {}", restored.join(", ")));
            }
            restored_ids.extend(restored);
        }
    }

    sum.phase("import");
    import_current_objects()?;
    let w = ws()?;
    let continued = bit_core::impact::import_untagged_releases(&w, &Remote::new());
    if !continued.is_empty() {
        note(st, &format!("{} package(s) continue the versions released to their scope", continued.len()));
    }
    // (a dry run writes nothing, bit.lock included)
    let settled = if opts.dry_run { Vec::new() } else { bit_core::snap::settle_soft_tags(&w, Some(&Remote::new()))? };
    // (a release commit's deletion released earlier, found again: settled and left out quietly)
    let settled: Vec<_> = settled.into_iter().filter(|(id, _)| !restored_ids.contains(&id.to_string())).collect();
    if !settled.is_empty() {
        note(st, &format!("{} soft tag(s) already released: {}", settled.len(), settled.iter().map(|(id, v)| format!("{id}@{v}")).collect::<Vec<_>>().join(", ")));
    }

    sum.phase("status");
    verify_status(st, false)?;
    let soft: Vec<String> = bit_core::status::status(&ws()?)?.components.iter().filter(|c| c.soft_tagged).map(|c| c.id.to_string()).collect();
    let mut released: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if !soft.is_empty() {
        sum.action = Some("merge");
        released = release(st, opts, sum, guard, git_ctx.as_ref(), &soft)?;
    }

    sum.phase("release PR");
    refresh(st, opts, sum, &release_branch, default)?;

    // the merged pull request's lane, as a merge on release does: its change request closed, the lane archived
    if !opts.dry_run {
        sum.phase("lane cleanup");
        let lane = merged_lane(st, current_lane.as_ref(), opts.lane.as_deref(), &initial_sha);
        if let (true, Some(l)) = (opts.change_request, &lane) {
            sum.phase("change request");
            super::run::close_merged_change_request(st, sum, l)?;
            sum.phase("archive");
            section(st, "🧹 Archiving the Lane");
        }
        lane_cleanup(st, lane, &released);
    }
    println!("\n {} {}  {}", st.green("✓"), st.bold("done"), st.dim(&crate::progress_view::duration(started.elapsed())));
    Ok(())
}

/// The soft-tagged versions tagged as they are (`tag --persist`), built with `--build`, exported. No commit back.
fn release(st: &Style, opts: &super::RunOptions, sum: &mut Summary, guard: &mut Rollback, git_ctx: Option<&GitContext>, soft: &[String]) -> Result<std::collections::HashMap<String, String>> {
    section(st, "📦 Release");
    note(st, &format!("{} soft-tagged component(s): the release pull request merged", soft.len()));
    let message = commit_message("HEAD").unwrap_or_else(|| "release".into());
    if opts.dry_run {
        println!(" {} dry-run: would tag {} and export", st.yellow("◌"), soft.join(", "));
        sum.status = "dry-run";
        return Ok(Default::default());
    }
    let w = ws()?;
    let tag_opts = bit_core::snap::TagOpts { persist: true, ..bit_core::snap::TagOpts::default() };
    sum.phase("tag");
    let t = Instant::now();
    let prog = crate::progress_view::Progress::start("tag");
    let tagged = bit_core::snap::tag(&w, &message, &[], &tag_opts);
    prog.finish();
    let tagged = tagged?;
    guard.snapped.extend(tagged.snapped.iter().map(|s| s.id.clone()));
    sum.record_released(&tagged.snapped);
    println!(" {} {}  {}", st.green("✓"), st.bold(&format!("tagged {} component{}", tagged.snapped.len(), if tagged.snapped.len() == 1 { "" } else { "s" })), st.dim(&crate::progress_view::duration(t.elapsed())));
    for s in tagged.snapped.iter().take(20) {
        println!("   {} {}@{}{}", st.cyan("◆"), s.id, s.tag.as_deref().unwrap_or(&s.hash), if s.removed { st.dim(" (deleted)") } else { String::new() });
    }
    if tagged.snapped.is_empty() {
        return Ok(Default::default());
    }
    let versions: Vec<(bit_core::models::ComponentId, String)> = tagged.snapped.iter().map(|s| (s.id.clone(), s.hash.clone())).collect();
    build_in_ci(st, sum, &versions, opts.build.resolve(&[]), bit_core::build_pipeline::Deploy::Tag)?;
    sum.phase("export");
    if let Err(msg) = export_once(st, git_ctx, sum, guard)? {
        bail!("{msg}");
    }
    note(st, "nothing pushed to the default branch: its files already carry the released versions");
    Ok(tagged.snapped.iter().map(|s| (s.id.to_string(), s.hash.clone())).collect())
}

/// The release pull request's commit message lists each deletion it releases: `Bitx-Release-Delete: <id>@<version>`.
const DELETE_TRAILER: &str = "Bitx-Release-Delete:";
/// How far back the run on the default branch looks for release commits (commits, every parent).
const RELEASE_LOOKBACK: &str = "300";

/// The deletions the last release took out of bit.lock, for the run on the default branch: (the release commit - the
/// one whose parent had them - and [(id, version)]). Only the default branch's own history (first parents), and only
/// its newest release: the releases before it were released by their own runs, or by a run after them (a deletion
/// already released is left out by the run: `snap::settle_in`). The release commit is
/// - a merge commit's second parent (the release branch's commit), listing the deletions in its message;
/// - a squash or rebase merge listing them in its message (or its description, kept by the squash);
/// - a squash merge with only the release pull request's title: its deletions, from what it took out of bit.lock.
fn release_deletions(root: &std::path::Path) -> Vec<(String, Vec<(String, String)>)> {
    let root = root.to_string_lossy().to_string();
    // (a shallow checkout: deepened to the look-back)
    if git(&["-C", &root, "rev-parse", "--is-shallow-repository"]).is_ok_and(|s| s == "true") {
        let _ = git(&["-C", &root, "fetch", "-q", &format!("--deepen={RELEASE_LOOKBACK}"), "origin"]);
    }
    let Ok(log) = git(&["-C", &root, "log", "--first-parent", "-n", RELEASE_LOOKBACK, "--format=%H%x1f%P%x1f%B%x1e", "HEAD"]) else { return Vec::new() };
    let listed = |body: &str| -> Vec<(String, String)> {
        body.lines().filter_map(|l| l.trim().strip_prefix(DELETE_TRAILER)).filter_map(|v| v.trim().rsplit_once('@').map(|(id, ver)| (id.to_string(), ver.to_string()))).collect()
    };
    for rec in log.split('\x1e') {
        let mut parts = rec.trim().splitn(3, '\x1f');
        let (Some(sha), Some(parents)) = (parts.next().map(str::trim), parts.next().map(str::trim)) else { continue };
        let body = parts.next().unwrap_or_default();
        if sha.is_empty() {
            continue;
        }
        let parents: Vec<&str> = parents.split_whitespace().collect();
        if let [_, second, ..] = parents.as_slice() {
            // a merge commit: the release branch's commit is its second parent
            let Ok(side) = git(&["-C", &root, "log", "-1", "--format=%ae%x1f%B", second]) else { continue };
            let (email, side_body) = side.split_once('\x1f').unwrap_or_default();
            let planned = listed(side_body);
            if !planned.is_empty() {
                return vec![(second.to_string(), planned)];
            }
            if email == RELEASE_EMAIL && side_body.lines().next().is_some_and(is_release_title) {
                // the newest release, with no deletion
                return Vec::new();
            }
            continue;
        }
        let planned = listed(body);
        if !planned.is_empty() {
            return vec![(sha.to_string(), planned)];
        }
        let subject = body.lines().next().unwrap_or_default();
        if is_release_title(subject) {
            if let Some(release) = squashed_release(&root, sha, subject) {
                return release.map(|p| vec![(sha.to_string(), p)]).unwrap_or_default();
            }
        }
    }
    Vec::new()
}

/// The release pull request's commit author (`commit_versions`).
const RELEASE_EMAIL: &str = "bit-ci[bot]@bit.cloud";

/// A release pull request's title (`title`), as a squash merge keeps it (` (#N)` after it): `release: N components`, or
/// `release: <name> <version>[ (deleted)], …`.
fn is_release_title(subject: &str) -> bool {
    let s = subject.trim();
    let s = match s.rsplit_once(" (#") {
        Some((t, n)) if n.trim_end_matches(')').chars().all(|c| c.is_ascii_digit()) && n.ends_with(')') => t,
        _ => s,
    };
    let Some(rest) = s.strip_prefix("release: ") else { return false };
    if let Some(n) = rest.strip_suffix(" components") {
        return n.chars().all(|c| c.is_ascii_digit()) && !n.is_empty();
    }
    rest.split(", ").all(|item| {
        let item = item.strip_suffix(" (deleted)").unwrap_or(item);
        item.rsplit_once(' ').is_some_and(|(name, v)| !name.is_empty() && bit_core::semver::Semver::parse(v).is_some())
    })
}

/// A commit with a release pull request's title on the default branch's own history (a squash merge): None when it
/// isn't shaped like one (it changes more than bit.lock and the packages' manifests - the versions a release writes);
/// else Some of the deletions it took out of bit.lock - each a patch of the version it was on, and named in the title
/// when the title names the components - or None when it released none.
fn squashed_release(root: &str, sha: &str, title: &str) -> Option<Option<Vec<(String, String)>>> {
    let files = git(&["-C", root, "diff", "--name-only", &format!("{sha}^1"), sha]).ok()?;
    let versioned = |f: &str| {
        let name = f.rsplit('/').next().unwrap_or(f);
        matches!(name, "package.json" | "Cargo.toml" | "pyproject.toml" | "pom.xml") || f == bit_core::workspace::manifest::LOCK || f == bit_core::workspace::BITMAP
    };
    let files: Vec<&str> = files.lines().map(str::trim).filter(|f| !f.is_empty()).collect();
    if !files.contains(&bit_core::workspace::manifest::LOCK) || !files.iter().all(|f| versioned(f)) {
        return None;
    }
    let before = git(&["-C", root, "show", &format!("{sha}^1:./bit.lock")]).ok()?;
    let after = git(&["-C", root, "show", &format!("{sha}:./bit.lock")]).ok()?;
    let itemized = !title.contains(" components");
    let dropped: Vec<(String, String)> = bit_core::workspace::manifest::dropped_lock_entries(&before, &after)
        .into_iter()
        .filter(|(id, v)| !itemized || title.contains(&format!("{} {v} (deleted)", id.rsplit('/').next().unwrap_or(id))))
        .collect();
    Some((!dropped.is_empty()).then_some(dropped))
}/// One planned release: the component, its version now, the next, and why.
struct Planned {
    id: String,
    from: String,
    to: String,
    why: String,
    /// the version records the component's deletion
    removed: bool,
}

/// The release pull request regenerated from the head: `tag --soft` on the release branch, committed, pushed, and
/// the pull request opened or updated. Nothing to release: an open one closed and its branch deleted.
fn refresh(st: &Style, opts: &super::RunOptions, sum: &mut Summary, release_branch: &str, default: &str) -> Result<()> {
    section(st, "🚀 Release Pull Request");
    let w = ws()?;
    // the bump of each component from its API change since its last release (the commit messages' keywords are
    // per merge, and a release spans merges)
    sum.record_api(&w, true);
    // the API couldn't be worked out: no release pull request with guessed versions (a breaking change as a patch) -
    // as a merge on release stops
    if let Some(why) = sum.impact.as_ref().and_then(|i| i.types.as_ref()).and_then(|t| t.api_error.clone()) {
        bail!("API not checked: {why}\n  the release pull request bumps each component by its API change and couldn't work it out: fix the cause, then rerun");
    }
    let status = bit_core::status::status(&w)?;
    // (a deletion is a patch, as a merge on release tags it: its version only records the removal)
    let deleted: std::collections::HashSet<String> = status.components.iter().filter(|c| c.pending_delete).map(|c| c.id.to_string()).collect();
    let releases: std::collections::HashMap<String, String> = sum.api.iter().filter(|(id, _)| !deleted.contains(*id)).map(|(id, (bump, _))| (id.clone(), bit_core::snap::api_release(bump).to_string())).collect();
    // (a deletion alone is a release too: its next version records the removal)
    let pending: Vec<String> = status.components.iter().filter(|c| c.is_new || c.is_modified() || c.snapped_head.is_some() || c.pending_delete).map(|c| c.id.to_string()).collect();
    if pending.is_empty() {
        note(st, "nothing to release since the last versions");
        return close_open(st, opts, release_branch, default);
    }
    if opts.dry_run {
        println!(" {} dry-run: would update the release pull request ({release_branch} → {default}) with {}", st.yellow("◌"), pending.join(", "));
        sum.status = "dry-run";
        return Ok(());
    }
    let head = git(&["rev-parse", "HEAD"])?;
    let on_branch = git(&["symbolic-ref", "-q", "--short", "HEAD"]).ok().filter(|b| !b.is_empty());
    git(&["checkout", "-q", "-B", release_branch])?;
    let r = commit_versions(st, &w, &releases, release_branch);
    // back where the job was, whatever happened
    let back = match &on_branch {
        Some(b) => git(&["checkout", "-q", "-f", b]),
        None => git(&["checkout", "-q", "-f", "--detach", &head]),
    };
    let (planned, release_sha) = r?;
    back?;
    let (title, body) = describe(&planned, sum, default);
    let host = match report::pr_host() {
        Ok(h) => h,
        Err(why) => {
            println!(" {} pushed {release_branch}; the pull request isn't opened ({why}): open {release_branch} → {default}", st.yellow("⚠"));
            return Ok(());
        }
    };
    let (n, url, verb) = match host.find_pull(release_branch, default)? {
        Some(n) => (n, host.edit_pull(n, &title, &host.adapt(&body))?, "updated"),
        None => {
            let (n, url) = host.create_pull(release_branch, default, &title, &host.adapt(&body)).map_err(|e| {
                let msg = format!("{e:#}");
                if msg.contains("not permitted to create") {
                    anyhow!("{msg}\nthe repository doesn't let GitHub Actions open pull requests: turn on Settings → Actions → General → \"Allow GitHub Actions to create and approve pull requests\" (or run with a token that can); {release_branch} is pushed")
                } else {
                    e
                }
            })?;
            (n, url, "opened")
        }
    };
    println!(" {} {} {verb}: {title}  {}", st.green("✓"), host.pull_label(n), st.dim(url.as_deref().unwrap_or("")));
    post_status(st, host.as_ref(), n, &release_sha, &planned, default);
    Ok(())
}

/// The release pull request's "bitx" status, posted on its commit by the run that pushed it: the host starts no
/// pipeline for a push made with the job's own token (GitHub's GITHUB_TOKEN, GitLab's CI_JOB_TOKEN), so nothing else
/// reports one - and with "bitx" a required check, the pull request couldn't be merged. Its commit is the default
/// branch's head (whose merges passed their own pull requests' checks) with only the versions written: what it
/// verifies is that they're the versions the release will tag. Merging it builds them (`--build`) and exports.
fn post_status(st: &Style, host: &dyn super::hosts::PrHost, number: u64, sha: &str, planned: &[Planned], default: &str) {
    let title = format!("release: {} version(s), ready to merge", planned.len());
    let summary = format!(
        "The release {noun}'s commit is `{default}`'s head with only the next versions written (bit.lock and the manifests), each change in it already checked on its own {noun}. Merging it tags and exports these versions: the run on `{default}` builds them first.\n\nPosted by the `bitx ci run` that pushed the branch: the host runs no pipeline for a push made with the job's token.",
        noun = host.pull_noun()
    );
    let post = super::hosts::StatusPost { sha, number: Some(number), conclusion: Some("success"), title: &title, summary: &summary, url: None, annotations: &[] };
    match host.upsert_status(&post, None) {
        Ok(_) => println!(" {} {} posted on the release {}'s commit", st.green("✓"), host.status_label(), host.pull_noun()),
        Err(e) => println!(" {} the release {}'s {} isn't posted ({e:#}): with it required, the {} can't be merged", st.yellow("⚠"), host.pull_noun(), host.status_label(), host.pull_noun()),
    }
}

/// On the release branch: the next versions soft-tagged (written in bit.lock and the manifests), committed and
/// pushed over the branch (CI owns it).
fn commit_versions(st: &Style, w: &Workspace, releases: &std::collections::HashMap<String, String>, release_branch: &str) -> Result<(Vec<Planned>, String)> {
    let tag_opts = bit_core::snap::TagOpts { soft: true, releases: Some(releases.clone()), ..bit_core::snap::TagOpts::default() };
    let soft = bit_core::snap::tag(w, "release", &[], &tag_opts)?;
    if soft.snapped.is_empty() {
        bail!("tag --soft planned nothing to release");
    }
    let planned: Vec<Planned> = soft
        .snapped
        .iter()
        .map(|s| Planned {
            id: s.id.to_string(),
            from: s.previous_version.clone(),
            to: s.tag.clone().unwrap_or_default(),
            why: if s.removed {
                "🗑️ deleted".into()
            } else if s.auto {
                "dependency bumped".into()
            } else {
                releases.get(&s.id.to_string()).cloned().unwrap_or_else(|| "patch".into())
            },
            removed: s.removed,
        })
        .collect();
    // a deletion's entry out of bit.lock: merged, main keeps none for the directory that's gone (the run on the
    // default branch finds it in the parent's bit.lock to release it)
    let removed: std::collections::HashSet<String> = soft.snapped.iter().filter(|s| s.removed).map(|s| s.id.to_string()).collect();
    if !removed.is_empty() {
        bit_core::workspace::manifest::drop_lock_entries(&w.root, &removed)?;
    }
    let mut paths: Vec<String> = soft.manifests.clone();
    for f in [bit_core::workspace::manifest::LOCK, bit_core::workspace::BITMAP] {
        if w.root.join(f).exists() {
            paths.push(f.to_string());
        }
    }
    let mut add = vec!["add", "--"];
    add.extend(paths.iter().map(String::as_str));
    git(&add)?;
    let subject = title(&planned);
    // (the deletions it releases, for the run on the default branch: their entries leave bit.lock with this commit)
    let mut message = subject.clone();
    let deletes: Vec<String> = planned.iter().filter(|p| p.removed).map(|p| format!("{DELETE_TRAILER} {}@{}", p.id, p.to)).collect();
    if !deletes.is_empty() {
        message.push_str("\n\n");
        message.push_str(&deletes.join("\n"));
    }
    git(&["-c", "user.name=Bit CI", "-c", "user.email=bit-ci[bot]@bit.cloud", "commit", "-q", "--no-verify", "-m", &message])?;
    // (over the branch's head as the remote has it right before this push - one made in between isn't overwritten)
    let lease = match git(&["ls-remote", "origin", &format!("refs/heads/{release_branch}")]) {
        Ok(l) => format!("--force-with-lease=refs/heads/{release_branch}:{}", l.split_whitespace().next().unwrap_or("")),
        Err(_) => format!("--force-with-lease=refs/heads/{release_branch}:"),
    };
    git(&["push", "-q", &lease, "origin", &format!("HEAD:refs/heads/{release_branch}")]).map_err(|e| anyhow!("pushing the release branch {release_branch}: {e:#} (the job's token needs contents: write)"))?;
    println!(" {} {}  {}", st.green("✓"), st.bold(&format!("{release_branch}: {}", subject)), st.dim(&format!("{} file(s)", paths.len())));
    let sha = git(&["rev-parse", "HEAD"])?;
    Ok((planned, sha))
}

fn title(planned: &[Planned]) -> String {
    match planned.len() {
        0 => "release".into(),
        1..=3 => format!("release: {}", planned.iter().map(|p| format!("{} {}{}", p.id.rsplit('/').next().unwrap_or(&p.id), p.to, if p.removed { " (deleted)" } else { "" })).collect::<Vec<_>>().join(", ")),
        n => format!("release: {n} components"),
    }
}

/// The release pull request's title and description: each version, its bump and its API change.
fn describe(planned: &[Planned], sum: &Summary, default: &str) -> (String, String) {
    let mut md = format!("{MARKER}\n### 🚀 Release\n\nMerging this pull request tags and exports these versions (`bitx ci run` on `{default}`):\n\n| component | version | change |\n|---|---|---|\n");
    for p in planned {
        let from = if p.from.is_empty() { "new".to_string() } else { format!("`{}`", p.from) };
        // (a deletion's API change is its whole API gone: said as the deletion)
        let api = sum.api.get(&p.id).filter(|_| !p.removed).map(|(_, line)| format!(" · {line}")).unwrap_or_default();
        md.push_str(&format!("| `{}` | {from} → **`{}`** | {}{api} |\n", p.id, p.to, p.why));
    }
    if planned.iter().any(|p| p.removed) {
        md.push_str("\nA deleted component's version records its deletion: its scope marks it deleted.\n");
        // (the deletions for the run on the default branch, as the commit's message lists them: a squash merge that
        // keeps the description keeps them)
        let deletes: Vec<String> = planned.iter().filter(|p| p.removed).map(|p| format!("{DELETE_TRAILER} {}@{}", p.id, p.to)).collect();
        md.push_str(&format!("\n<!--\n{}\n-->\n", deletes.join("\n")));
    }
    md.push_str(&format!("\n<sub>Regenerated by `bitx ci run` after every merge to `{default}` (edits here are replaced). To pick a version, run `bitx tag --soft <id>@<version>` in a pull request.</sub>\n"));
    (title(planned), md)
}

/// Nothing to release: the open release pull request (from an earlier head) closed, its branch deleted.
fn close_open(st: &Style, opts: &super::RunOptions, release_branch: &str, default: &str) -> Result<()> {
    if opts.dry_run {
        return Ok(());
    }
    let Ok(host) = report::pr_host() else { return Ok(()) };
    if let Some(n) = host.find_pull(release_branch, default)? {
        host.close_pull(n)?;
        let _ = git(&["push", "-q", "origin", "--delete", release_branch]);
        println!(" {} {} closed: nothing left to release", st.green("✓"), host.pull_label(n));
    }
    Ok(())
}
