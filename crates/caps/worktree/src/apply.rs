//! `worktree diff` and `worktree apply` (run in the parent): the merge's plan ([`crate::merge`]) as one JSON shape,
//! and its all-or-nothing, journaled write.
//!
//! Apply: (1) the child's workspace lock (the caller holds the parent's); (2) read B, P and C and plan in memory; (3)
//! any conflict stops it, nothing written; (4) every new file staged next to its target; (5) under the scope write
//! lock, P and C read again - changed since (2): `changed-during-apply`, the temps removed; (6) one journaled
//! `Transaction` swaps them in; (7) the apply record, then install when the dependencies changed.

use crate::base::{self, Applied, Base, LaneRef};
use crate::child::{self, err, Child, Here, ParentInfo, WorktreeRef};
use crate::files::{self, Files, Rules, StatCache};
use crate::merge::{self, ComponentChange, Content, Plan, WorkspaceChanges};
use anyhow::{Context, Result};
use bit_core::repo::Repository;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Deserialize, JsonSchema, Default, Clone)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct ApplyInput {
    /// the worktree's name or path
    pub target: String,
    /// the plan only: the same JSON, nothing written
    pub dry_run: bool,
    /// don't run install when the dependencies changed (`installRequired` says it's needed)
    pub no_install: bool,
}

#[derive(Deserialize, JsonSchema, Default, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct DiffInput {
    /// the worktree's name or path
    pub target: String,
    /// unified diffs in the file changes
    pub patch: bool,
}

#[derive(Serialize, JsonSchema, Debug, Clone, Default)]
pub struct Summary {
    pub components: usize,
    pub files: usize,
    pub additions: usize,
    pub deletions: usize,
    pub conflicts: usize,
}

#[derive(Serialize, JsonSchema, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ApplyTimings {
    pub read_ms: u64,
    pub plan_ms: u64,
    pub write_ms: u64,
    pub install_ms: u64,
    pub total_ms: u64,
}

/// One document for `apply`, `apply --dry-run` and `diff` (see the design's "JSON shapes").
#[derive(Serialize, JsonSchema, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub ok: bool,
    /// true for a dry run, false for an apply; absent for diff
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    pub already_applied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Value>")]
    pub error: Option<Value>,
    pub worktree: WorktreeRef,
    pub parent: ParentInfo,
    #[schemars(with = "Vec<Value>")]
    pub components: Vec<ComponentChange>,
    #[schemars(with = "Value")]
    pub workspace: WorkspaceChanges,
    pub install_required: bool,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_error: Option<String>,
    #[schemars(with = "Vec<Value>")]
    pub conflicts: Vec<Value>,
    pub summary: Summary,
    pub timings: ApplyTimings,
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

/// The parent's and a child's tracked files under the same rules (the component roots of the three `.bitmap`s), the
/// parent's from its stat cache (`<scope>/cache/worktree-stat-cache.json`).
fn sides_files(cx: &Here, c: &Child, b: &Base) -> Result<(Files, Files)> {
    let (pb, _) = base::parsed_config(&cx.ws.root);
    let (cb, _) = base::parsed_config(&c.info.path);
    let rules = Rules::from_bitmaps([&pb, &cb, &b.bitmap]);
    let mut pc = StatCache::load(&cx.ws.scope_path.join("cache").join("worktree-stat-cache.json"));
    let p = files::tracked(&cx.ws.root, &rules, &mut pc)?;
    let _ = pc.save();
    let mut cc = StatCache::load(&c.state.join(base::STAT_CACHE));
    let cf = files::tracked(&c.info.path, &rules, &mut cc)?;
    let _ = cc.save();
    Ok((p, cf))
}

/// The child named by `target`, from the parent at `cwd` (refused in a child: `nested-child`).
fn open(cwd: &Path, target: &str) -> Result<(Here, Child)> {
    let cx = child::context(cwd)?;
    if cx.is_child {
        return Err(err(harmony::Code::PreconditionFailed, "nested-child", format!("this is a child worktree: run it in its parent {}", cx.parent_root.display())).into());
    }
    // (opened first: an apply interrupted mid-commit is rolled forward before the parent's files are read)
    Repository::open(&cx.ws.scope_path)?;
    let c = child::find(&cx, target)?;
    if !c.present() {
        return Err(err(harmony::Code::NotFound, "worktree-not-found", format!("{}'s folder {} is gone (bitx worktree prune drops it)", c.name, c.info.path.display())).into());
    }
    Ok((cx, c))
}

struct Computed {
    plan: Plan,
    base: Base,
    parent: Files,
    child: Files,
    already: bool,
    read: Duration,
    planned: Duration,
}

fn compute(cx: &Here, c: &Child, patches: bool) -> Result<Computed> {
    let t = Instant::now();
    let b = c.merge_base()?;
    let (p, cf) = sides_files(cx, c, &b)?;
    let read = t.elapsed();
    // the parent moved to another lane (or main): its files aren't what the child's work was made against
    let (pb, _) = base::parsed_config(&cx.ws.root);
    let parent_lane = LaneRef::of(&pb);
    if parent_lane != c.base.lane {
        return Err(err(
            harmony::Code::PreconditionFailed,
            "parent-lane-changed",
            format!(
                "{} was made on {}; the parent is on {} now: switch back to apply it",
                c.name,
                LaneRef::display(&c.base.lane).unwrap_or_else(|| "main".into()),
                LaneRef::display(&parent_lane).unwrap_or_else(|| "main".into())
            ),
        )
        .into());
    }
    let already = c.base.applied.last().is_some_and(|a| a.child_state == files::files_hash(&cf));
    let t = Instant::now();
    let repo = Repository::open(&cx.ws.scope_path)?;
    let plan = if already {
        Plan::default()
    } else {
        merge::plan(&merge::Sides { repo: &repo, base: &b, parent_root: &cx.ws.root, parent: &p, child_root: &c.info.path, child: &cf, patches })?
    };
    Ok(Computed { plan, base: b, parent: p, child: cf, already, read, planned: t.elapsed() })
}

fn report(cx: &Here, c: &Child, comp: &Computed, dry_run: Option<bool>, patches: bool) -> Report {
    let plan = &comp.plan;
    let mut summary = Summary { components: plan.components.len(), conflicts: plan.conflicts.len(), ..Default::default() };
    for f in plan.components.iter().flat_map(|c| c.files.iter()).chain(plan.workspace.files.iter()) {
        summary.files += 1;
        summary.additions += f.additions.unwrap_or(0);
        summary.deletions += f.deletions.unwrap_or(0);
    }
    let _ = patches;
    let error = (!plan.conflicts.is_empty()).then(|| {
        let what: Vec<String> = plan
            .conflicts
            .iter()
            .take(3)
            .map(|c| match c["reason"].as_str() {
                Some("dependency-conflict") => format!("{} {} vs {}", c["package"].as_str().unwrap_or_default(), c["parent"], c["child"]),
                _ => format!("{} ({})", c["path"].as_str().or(c["component"].as_str()).unwrap_or_default(), c["reason"].as_str().unwrap_or_default()),
            })
            .collect();
        json!({
            "code": "conflict",
            "reason": "apply-conflict",
            "message": format!("{} conflict{}: {}", plan.conflicts.len(), if plan.conflicts.len() == 1 { "" } else { "s" }, what.join("; ")),
            "hint": "resolve in the parent or the child, then apply again",
        })
    });
    Report {
        ok: plan.conflicts.is_empty(),
        dry_run,
        already_applied: comp.already,
        error,
        worktree: WorktreeRef { name: c.name.clone(), path: c.info.path.clone(), base: comp.base.id.clone(), mode: None },
        parent: ParentInfo { path: cx.ws.root.clone(), lane: LaneRef::display(&c.base.lane) },
        components: plan.components.clone(),
        workspace: plan.workspace.clone(),
        install_required: plan.install_required,
        installed: false,
        install_error: None,
        conflicts: plan.conflicts.clone(),
        summary,
        timings: ApplyTimings { read_ms: ms(comp.read), plan_ms: ms(comp.planned), ..Default::default() },
    }
}

/// `worktree diff`: what `apply` would change in the parent now - the plan of a dry run, with line counts and, with
/// `patch`, unified diffs. A read: nothing locked or written.
pub fn diff(cwd: &Path, input: &DiffInput) -> Result<Report> {
    let started = Instant::now();
    let (cx, c) = open(cwd, &input.target)?;
    let comp = compute(&cx, &c, input.patch)?;
    let mut r = report(&cx, &c, &comp, None, input.patch);
    r.timings.total_ms = ms(started.elapsed());
    Ok(r)
}

/// A temp name next to `target` for staging (excluded from the tracked files: [`files::Rules::excludes_file`]).
fn temp_for(target: &Path, tag: &str) -> PathBuf {
    target.with_file_name(format!(".{}{}{tag}", target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), files::STAGING_MARK))
}

/// Stage every write of the plan next to its target; Err: the temps made so far removed.
fn stage(plan: &Plan, parent: &Path, child: &Path, tag: &str) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let r = (|| -> Result<()> {
        for w in &plan.writes {
            let target = parent.join(&w.path);
            let tmp = temp_for(&target, tag);
            if let Some(d) = tmp.parent() {
                fs::create_dir_all(d)?;
            }
            // (a directory where the file goes: the plan's delete of what was there comes with it)
            match &w.content {
                Content::Bytes(b) => fs::write(&tmp, b)?,
                Content::Link(t) => files::make_link(t, &tmp)?,
                Content::FromChild { hash, mode } => {
                    let bytes = fs::read(child.join(&w.path)).with_context(|| format!("reading the child's {}", w.path))?;
                    if bit_core::hash::sha1_hex(&bytes) != *hash {
                        return Err(changed_during_apply(&w.path).into());
                    }
                    fs::write(&tmp, &bytes)?;
                    files::set_mode(&tmp, *mode)?;
                }
            }
            staged.push((tmp, target));
        }
        Ok(())
    })();
    if let Err(e) = r {
        for (t, _) in &staged {
            let _ = fs::remove_file(t);
        }
        return Err(e);
    }
    Ok(staged)
}

fn changed_during_apply(what: &str) -> harmony::Error {
    err(harmony::Code::Conflict, "changed-during-apply", format!("{what} changed while applying: nothing was written; apply again")).hint("retry: it's safe")
}

/// Whether the file system at `dir` tells names apart by case only.
fn case_insensitive(dir: &Path) -> bool {
    let probe = dir.join(format!(".bitx-case-{}", std::process::id()));
    if fs::write(&probe, b"").is_err() {
        return false;
    }
    let upper = dir.join(format!(".BITX-CASE-{}", std::process::id()));
    let r = upper.exists();
    let _ = fs::remove_file(&probe);
    r
}

/// `worktree apply` (the caller holds the parent's workspace write lock): see the module docs.
pub fn apply(cwd: &Path, input: &ApplyInput) -> Result<Report> {
    let started = Instant::now();
    let (cx, c) = open(cwd, &input.target)?;
    let _child_lock = if input.dry_run { None } else { Some(child::lock_child(&c, Duration::from_secs(60))?) };
    let comp = compute(&cx, &c, false)?;
    let mut r = report(&cx, &c, &comp, Some(input.dry_run), false);
    if input.dry_run || !r.ok || comp.already {
        r.timings.total_ms = ms(started.elapsed());
        return Ok(r);
    }
    if comp.plan.changes() == 0 {
        // nothing to write - the parent already has the child's state (made the same edits, or an apply killed after
        // its commit and rolled forward): recorded as applied, so remove and prune see it, unless it's the base
        if files::files_hash(&comp.child) != files::files_hash(&comp.base.files) {
            let repo = Repository::open(&cx.ws.scope_path)?;
            record(&cx, &c, &repo, &comp)?;
        }
        r.timings.total_ms = ms(started.elapsed());
        return Ok(r);
    }
    let t = Instant::now();
    let root = &cx.ws.root;
    let tag = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
    let staged = stage(&comp.plan, root, &c.info.path, &tag)?;
    let cleanup = |staged: &[(PathBuf, PathBuf)]| {
        for (t, _) in staged {
            let _ = fs::remove_file(t);
        }
    };
    let repo = Repository::open(&cx.ws.scope_path)?;
    // case-only renames on a case-insensitive file system: the write lands in the same file, which the delete mustn't
    // remove (its name is fixed after the commit)
    let lower = |p: &str| p.to_lowercase();
    let insensitive = comp.plan.writes.iter().any(|w| comp.plan.deletes.iter().any(|d| d != &w.path && lower(d) == lower(&w.path))) && case_insensitive(root);
    let committed = (|| -> Result<()> {
        let _writing = bit_core::scope_write::lock(&cx.ws.scope_path)?;
        // (5) nothing moved under us since the plan was made
        let (p_now, c_now) = sides_files(&cx, &c, &comp.base)?;
        if files::files_hash(&p_now) != files::files_hash(&comp.parent) {
            return Err(changed_during_apply("the parent").into());
        }
        if files::files_hash(&c_now) != files::files_hash(&comp.child) {
            return Err(changed_during_apply(&format!("the child {}", c.name)).into());
        }
        let mut txn = bit_core::repo::Transaction::new();
        for (tmp, target) in &staged {
            txn.staged_file(tmp, target);
        }
        for d in &comp.plan.deletes {
            if insensitive && comp.plan.writes.iter().any(|w| lower(&w.path) == lower(d)) {
                continue;
            }
            txn.remove_file(root.join(d));
        }
        txn.commit(&repo)
    })();
    if let Err(e) = committed {
        cleanup(&staged);
        return Err(e);
    }
    // what the commit left behind: directories its deletes emptied, the case of a case-only rename
    for d in &comp.plan.deletes {
        let mut dir = root.join(d).parent().map(Path::to_path_buf);
        while let Some(p) = dir.filter(|p| p != root && p.starts_with(root)) {
            if fs::remove_dir(&p).is_err() {
                break;
            }
            dir = p.parent().map(Path::to_path_buf);
        }
    }
    if insensitive {
        for w in &comp.plan.writes {
            let target = root.join(&w.path);
            if let Some(name) = target.file_name().map(|n| n.to_string_lossy().to_string()) {
                let on_disk = fs::read_dir(target.parent().unwrap_or(root)).ok().and_then(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).find(|n| n.to_lowercase() == name.to_lowercase() && *n != name));
                if let Some(old) = on_disk {
                    let _ = fs::rename(target.with_file_name(&old), &target);
                }
            }
        }
    }
    // (7) the apply record: the child as applied is the next apply's base
    record(&cx, &c, &repo, &comp)?;
    r.timings.write_ms = ms(t.elapsed());
    if comp.plan.install_required && !input.no_install {
        let ti = Instant::now();
        match install(&cx) {
            Ok(()) => r.installed = true,
            Err(e) => r.install_error = Some(format!("{e:#}")),
        }
        r.timings.install_ms = ms(ti.elapsed());
    }
    r.timings.total_ms = ms(started.elapsed());
    Ok(r)
}

fn record(cx: &Here, c: &Child, repo: &Repository, comp: &Computed) -> Result<()> {
    base::store_contents(repo, &c.info.path, &comp.child)?;
    let (bitmap, ws_config) = base::parsed_config(&c.info.path);
    let applied_base = Base {
        schema: 1,
        id: String::new(),
        created_at: base::now(),
        parent: c.base.parent.clone(),
        lane: c.base.lane.clone(),
        heads: base::heads_of(&bitmap),
        bitmap,
        workspace_config: ws_config,
        files: comp.child.clone(),
        excluded: files::excluded_rules(),
        applied: Vec::new(),
    }
    .with_id()?;
    applied_base.save(&c.state.join(base::APPLIED_FILE))?;
    let (p_after, _) = sides_files(cx, c, &comp.base)?;
    let mut b = c.base.clone();
    b.applied.push(Applied { at: base::now(), child_state: files::files_hash(&comp.child), parent_after: files::files_hash(&p_after), changes: comp.plan.changes() });
    b.save(&c.state.join(base::BASE_FILE))
}

/// The parent's install (its lockfile regenerated for the merged policy): `bitx install` in the parent, part of
/// this write (the parent's write lock passed down).
fn install(cx: &Here) -> Result<()> {
    let exe = std::env::current_exe()?;
    let lock = cx.ws.scope_path.join("bitx-write.lock");
    let held = fs::canonicalize(&lock).unwrap_or(lock);
    let out = std::process::Command::new(exe).arg("install").current_dir(&cx.ws.root).env("BITX_WRITE_LOCK_HELD", held).stdin(std::process::Stdio::null()).output()?;
    if !out.status.success() {
        anyhow::bail!("install failed: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
    Ok(())
}
