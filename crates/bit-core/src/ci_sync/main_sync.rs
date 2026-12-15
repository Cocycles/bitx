//! The main scope against the repository's default branch (legacy main-sync-executor). Stateless: `checkout head`
//! writes the latest exported versions, so an empty `git status` is convergence and any diff is the drift. Under
//! `mainSync: "pr"` the drift goes onto `mainSyncBranch`; under `"direct-push"` straight onto the default branch.

use std::path::Path;

use anyhow::Result;

use super::config::{MainSync, SyncConfig};
use super::git::Git;
use super::{warn, HALT, SYNC_COMMIT_MARKER};
use crate::models::ComponentId;
use crate::remote::Remote;
use crate::repo::Repository;
use crate::workspace::Workspace;

pub const CONVERGED_SUMMARY: &str = "main -> converged (checkout head produced no changes)";

pub struct MainSyncExecutor<'a> {
    pub root: &'a Path,
    pub git: &'a Git,
    pub cfg: &'a SyncConfig,
    pub default_branch: &'a str,
    pub default_scope: &'a str,
}

fn raced(branch: &str) -> String {
    format!("main -> {branch} was updated by a concurrent run — deferring to it")
}

fn commit_message(drift: usize) -> String {
    format!("chore(bit-sync): sync git to latest main scope versions ({drift} file(s))\n\n{SYNC_COMMIT_MARKER}")
}

enum Refork {
    Reforked,
    Raced,
    HumanOwned,
}

impl MainSyncExecutor<'_> {
    /// A summary line, HALTED-prefixed on failure; never an error, so the lane results before it survive.
    pub fn run(&self, dry_run: bool) -> String {
        let out = self
            .sync(dry_run)
            .unwrap_or_else(|e| format!("{HALT} main -> {e:#}"));
        if let Err(e) = self.restore() {
            warn(&format!(
                "Could not restore the workspace after the main sync: {e:#}"
            ));
        }
        out
    }

    fn sync(&self, dry_run: bool) -> Result<String> {
        let direct = self.cfg.main_sync == MainSync::DirectPush;
        let db = self.default_branch;
        let branch = if direct {
            db
        } else {
            self.cfg.main_sync_branch.as_str()
        };
        if self.cfg.auto_merge_main_sync_pr && !direct {
            warn("sync.autoMergeMainSyncPr is enabled in the config, but enabling auto-merge is not implemented yet — the sync PR is opened without it. Use a repository auto-merge rule instead.");
        }
        self.git.fetch_all()?;
        let sync_branch_exists = !direct && self.git.remote_branch_exists(branch);
        let start = if sync_branch_exists {
            format!("origin/{branch}")
        } else {
            format!("origin/{db}")
        };
        if direct {
            println!("main -> checking the main scope against {db} (direct-push)");
        } else {
            println!("main -> checking the main scope against {db} (sync branch {branch})");
        }
        self.git.checkout_pristine(branch, Some(&start))?;

        if sync_branch_exists {
            if let Some(err) = self.catch_up(branch)? {
                match self.refork_if_machine_owned(branch)? {
                    Refork::HumanOwned => return Ok(format!("{HALT} main -> {err}")),
                    Refork::Raced => return Ok(raced(branch)),
                    Refork::Reforked => {}
                }
            }
        }

        let ws = Workspace::find(self.root)?;
        let bitmap = ws.bitmap()?;
        if let Some(lane) = bitmap.lane_id() {
            return Ok(format!("{HALT} main -> the .bitmap on {start} points at lane \"{lane}\" rather than main, so the main-scope drift cannot be computed"));
        }

        let remote = Remote::new();
        heal_missing_main_files(&ws, &remote)?;

        // the scope's truth: theirs (unexported source drift would otherwise stop the checkout), and components
        // on the scope's main this repository never tracked
        let ws = Workspace::find(self.root)?;
        crate::checkout::checkout(
            &ws,
            &remote,
            &crate::checkout::Options {
                to: crate::checkout::To::Head,
                patterns: Vec::new(),
                all: false,
                strategy: crate::checkout::Strategy::Theirs,
                workspace_only: false,
            },
        )?;
        let added = self.include_new_from_scope(&ws, &remote)?;
        if !added.is_empty() {
            println!(
                "Added {} component(s) that exist on {}'s main but not in this workspace: {}",
                added.len(),
                self.default_scope,
                added.join(", ")
            );
        }

        let mut drift = self.git.dirty_files()?;
        drift.dedup();
        if drift.is_empty() {
            return Ok(CONVERGED_SUMMARY.into());
        }
        warn(&format!(
            "main -> drift in {} file(s): {}",
            drift.len(),
            drift
                .iter()
                .take(20)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
        if dry_run {
            if direct {
                warn(&format!(
                    "Dry-run: main -> would push the drift directly onto {branch}"
                ));
                return Ok(format!(
                    "main -> drift detected in {} file(s) — would push {branch} directly",
                    drift.len()
                ));
            }
            warn(&format!(
                "Dry-run: main -> would push {branch} and open a sync PR"
            ));
            return Ok(format!(
                "main -> drift detected in {} file(s) — would open sync PR",
                drift.len()
            ));
        }

        self.git.add_all()?;
        self.git.commit(&commit_message(drift.len()))?;
        let base = self.git.rev(&format!("origin/{branch}"));
        let push = self
            .git
            .run(&["push", "origin", &format!("HEAD:refs/heads/{branch}")])?;
        if !push.ok {
            let message = push.stderr.trim().to_string();
            if direct || !self.confirm_push_race(branch, base.as_deref()) {
                anyhow::bail!("git push origin HEAD:refs/heads/{branch} failed: {message}");
            }
            if let Err(e) = self
                .git
                .ok(&["reset", "--hard", &format!("origin/{branch}")])
            {
                warn(&format!(
                    "Could not drop the unpushed sync commit on {branch}: {e:#}"
                ));
            }
            warn(&format!(
                "main -> push to {branch} lost to a concurrent run: {message}"
            ));
            return Ok(raced(branch));
        }
        println!("Pushed {branch}");
        if direct {
            let short = self.git.ok(&["rev-parse", "--short", "HEAD"])?;
            return Ok(format!("main -> direct-push (pushed {branch} @ {short})"));
        }
        warn("No configured git host provider (for GitHub: BIT_GITHUB_TOKEN or GITHUB_TOKEN, plus a repository) — pushed sync branch, skipping PR operations");
        Ok(format!("main -> pushed sync commit to {branch}"))
    }

    /// The default branch merged into the sync branch; the reason when it can't be.
    fn catch_up(&self, branch: &str) -> Result<Option<String>> {
        let db = self.default_branch;
        let msg = format!("merge origin/{db} into {branch}\n\n{SYNC_COMMIT_MARKER}");
        let out = self
            .git
            .run(&["merge", "--no-edit", "-m", &msg, &format!("origin/{db}")])?;
        let conflicted = self
            .git
            .run(&["diff", "--name-only", "--diff-filter=U"])?
            .stdout;
        let conflicted: Vec<&str> = conflicted.lines().filter(|l| !l.is_empty()).collect();
        if out.ok && conflicted.is_empty() {
            println!(
                "Brought {branch} up to date with origin/{db}: {}",
                out.stdout.trim()
            );
            return Ok(None);
        }
        let _ = self.git.run(&["merge", "--abort"]);
        let why = if conflicted.is_empty() {
            out.stderr.trim().to_string()
        } else {
            format!("merge conflicts in: {}", conflicted.join(", "))
        };
        Ok(Some(format!(
            "could not bring the sync branch {branch} up to date with origin/{db}: {why}. Resolve or delete {branch} (a deleted sync branch is re-forked from {db} on the next run)"
        )))
    }

    /// Re-fork the sync branch from the default branch when every commit beyond it is sync-authored, under a lease
    /// on the tip the ownership was read from.
    fn refork_if_machine_owned(&self, branch: &str) -> Result<Refork> {
        let db = self.default_branch;
        let stale = self.git.ok(&["rev-parse", &format!("origin/{branch}")])?;
        let log = self
            .git
            .ok(&["log", &format!("origin/{db}..{stale}"), "--format=%B%x1e"])?;
        let messages: Vec<&str> = log
            .split('\x1e')
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .collect();
        if messages.is_empty() || !messages.iter().all(|m| super::is_sync_authored_message(m)) {
            return Ok(Refork::HumanOwned);
        }
        warn(&format!("main -> {branch} conflicts with {db} and carries only {SYNC_COMMIT_MARKER} commits — re-forking it from origin/{db}"));
        self.git
            .checkout_pristine(branch, Some(&format!("origin/{db}")))?;
        let push = self.git.run(&[
            "push",
            &format!("--force-with-lease=refs/heads/{branch}:{stale}"),
            "origin",
            &format!("HEAD:refs/heads/{branch}"),
        ])?;
        if !push.ok {
            if super::git::is_stale_lease_rejection(&push.stderr) {
                warn(&format!(
                    "main -> {branch} moved while re-forking — another run owns it now"
                ));
                return Ok(Refork::Raced);
            }
            anyhow::bail!(
                "git push --force-with-lease origin {branch} failed: {}",
                push.stderr.trim()
            );
        }
        Ok(Refork::Reforked)
    }

    /// A rejected push lost to a concurrent run: the remote tip moved past the base this run built on.
    fn confirm_push_race(&self, branch: &str, base: Option<&str>) -> bool {
        let _ = self.git.run(&[
            "fetch",
            "origin",
            &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}"),
        ]);
        match (self.git.rev(&format!("origin/{branch}")), base) {
            (Some(now), Some(base)) => now != base,
            (Some(_), None) => true,
            _ => false,
        }
    }

    /// Components on the default scope's main that this workspace's `.bitmap` doesn't have, imported.
    fn include_new_from_scope(&self, ws: &Workspace, remote: &Remote) -> Result<Vec<String>> {
        let bitmap = ws.bitmap()?;
        let listed = remote.list(self.default_scope, None)?;
        let ids: Vec<ComponentId> = listed
            .into_iter()
            .filter(|(id, deprecated)| !deprecated && !bitmap.entries.iter().any(|e| e.id() == *id))
            .map(|(id, _)| id)
            .collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let repo = Repository::open(&ws.scope_path)?;
        crate::import::fetch_main_heads(&repo, remote, &ids)?;
        // deleted on main: not something to bring in
        let wanted: Vec<String> = ids
            .iter()
            .filter(|id| {
                crate::models::ModelComponent::load(&repo, id)
                    .ok()
                    .flatten()
                    .is_some_and(|m| m.head().is_some() || m.latest_tag().is_some())
            })
            .map(|id| id.to_string())
            .collect();
        if wanted.is_empty() {
            return Ok(wanted);
        }
        let imported = crate::import::import(
            ws,
            remote,
            &wanted,
            &crate::import::ImportOptions::default(),
        )?;
        Ok(imported
            .into_iter()
            .filter(|i| !i.deleted)
            .map(|i| i.id.to_string())
            .collect())
    }

    /// git back on the default branch.
    fn restore(&self) -> Result<()> {
        let db = self.default_branch;
        let start = if self.git.local_branch_exists(db) {
            None
        } else {
            Some(format!("origin/{db}"))
        };
        self.git.checkout_pristine(db, start.as_deref())
    }
}

/// `.bitmap` entries whose main file is gone (legacy heal-missing-main-files): repointed at the main file the
/// scope's head records when that file is here, else untracked so the scope's version is imported in their place.
/// An entry is only untracked on a positive read of the scope's head.
fn heal_missing_main_files(ws: &Workspace, remote: &Remote) -> Result<()> {
    let mut bitmap = ws.bitmap()?;
    let on_disk = |root: &str, file: &str| ws.root.join(root).join(file).exists();
    let stale: Vec<ComponentId> = bitmap
        .entries
        .iter()
        .filter(|e| {
            !e.root_dir().is_empty()
                && !e.main_file().is_empty()
                && !on_disk(e.root_dir(), e.main_file())
        })
        .map(|e| e.id())
        .collect();
    if stale.is_empty() {
        return Ok(());
    }
    let repo = Repository::open(&ws.scope_path)?;
    let fetch_err = crate::import::fetch_main_heads(&repo, remote, &stale).err();
    let mut retargeted: Vec<String> = Vec::new();
    let mut untracked: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for id in &stale {
        let read = (|| -> Result<std::result::Result<String, String>> {
            let Some(model) = crate::models::ModelComponent::load(&repo, id)? else {
                return Ok(Err("not on the scope".into()));
            };
            let Some(head) = model
                .head()
                .or_else(|| model.latest_tag().map(|(_, h)| h))
                .map(String::from)
            else {
                return Ok(Err("no head on the scope".into()));
            };
            if !repo.has(&head) {
                crate::import::fetch_objects_into(
                    &repo,
                    remote,
                    &id.scope,
                    None,
                    std::slice::from_ref(&head),
                )?;
            }
            let Some(ver) = crate::models::Version::load(&repo, &head)? else {
                return Ok(Err("no head on the scope".into()));
            };
            Ok(ver
                .main_file()
                .map(String::from)
                .ok_or_else(|| "the head records no main file".to_string()))
        })();
        let name = id.to_string();
        match read {
            Ok(Ok(main)) => {
                let Some(e) = bitmap.entries.iter_mut().find(|e| e.id() == *id) else {
                    continue;
                };
                if on_disk(e.root_dir(), &main) {
                    e.value["mainFile"] = main.clone().into();
                    retargeted.push(format!("{name} -> {main}"));
                } else {
                    bitmap.entries.retain(|e| e.id() != *id);
                    untracked.push(name);
                }
            }
            Ok(Err(reason)) => skipped.push(format!("{name} ({reason})")),
            Err(e) => skipped.push(format!("{name} (unreadable: {e:#})")),
        }
    }
    if !retargeted.is_empty() || !untracked.is_empty() {
        ws.write_bitmap(&bitmap)?;
    }
    if !skipped.is_empty() {
        let fetch = fetch_err
            .map(|e| format!(". Fetching their heads failed first: {e:#}"))
            .unwrap_or_default();
        warn(&format!(
            "Left {} .bitmap entr(ies) with a missing main file untouched — the scope could not confirm what to repair them to: {}{fetch}",
            skipped.len(),
            skipped.join(", ")
        ));
    }
    if !retargeted.is_empty() {
        warn(&format!("Repointed {} .bitmap entr(ies) at the main file the scope's current version records: {}", retargeted.len(), retargeted.join(", ")));
    }
    if !untracked.is_empty() {
        warn(&format!(
            "Untracked {} component(s) whose recorded main file is gone from this repository, so the scope's current version can be written in their place: {}",
            untracked.len(),
            untracked.join(", ")
        ));
    }
    Ok(())
}
