//! `bitx worktree …` (subagent mode, behind `BITX_WORKTREES=1`; without it `worktree` stays git's): child worktrees
//! through the `cocycles.workspace/worktree` capability, and the refusal of head-moving commands in a child.
//!
//! Every subcommand takes `--json` and never prompts. A failure with `--json` prints `{"ok": false, "error": {code,
//! message, reason, hint, details}}` on stdout; the exit code is the error code's (harmony-2 D3: 1, 2 for invalid
//! input). An apply conflict prints the whole report (`ok: false`, `error`, `conflicts`) and exits 1.

use anyhow::Result;
use bitx_capabilities::worktree::apply::{ApplyInput, DiffInput, Report};
use bitx_capabilities::worktree::child::{to_json, AddInput, PruneInput, RemoveInput};
use bitx_capabilities::worktree::guard;
use bitx_capabilities::worktree::merge::FileChange;
use bitx_capabilities::worktree::Worktrees;
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "worktree",
    about = "child worktrees of this workspace (subagent mode, BITX_WORKTREES=1)",
    after_help = "A child is a copy of this workspace's working state (unsnapped edits included) sharing its scope. \
Builders edit, create, install, compile and test there; snap, tag, export and lane changes are refused in a child. \
The parent applies the child's changes back as unsnapped edits, all or nothing.

Examples (every subcommand takes --json; exit 1 on a conflict, with error.reason):
  bitx worktree add ui-button --from-current [--path /abs/dir]
  bitx worktree diff ui-button [--patch]
  bitx worktree apply ui-button --dry-run      # same JSON as apply, nothing written
  bitx worktree apply ui-button [--no-install]
  bitx worktree list
  bitx worktree remove ui-button               # refused with unapplied changes unless --force
  bitx worktree prune

Docs: docs/worktrees.md"
)]
struct WorktreeCli {
    #[command(subcommand)]
    cmd: WorktreeCmd,
}

#[derive(Subcommand)]
enum WorktreeCmd {
    /// make a child of this workspace: its working state (unsnapped edits included) in a folder of its own, sharing
    /// its scope
    Add {
        name: String,
        /// a child of the current workspace (subagent mode)
        #[arg(long)]
        from_current: bool,
        /// where (default ../<workspace>-<name>)
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// what `apply` would change in this workspace: the child's changes since its base (or its last apply)
    Diff {
        target: String,
        /// unified diffs of the changed files
        #[arg(long)]
        patch: bool,
        #[arg(long)]
        json: bool,
    },
    /// the child's changes into this workspace as unsnapped edits, all or nothing (a conflict: nothing written, exit 1)
    Apply {
        target: String,
        /// the plan only, in the same JSON; nothing written
        #[arg(long)]
        dry_run: bool,
        /// don't run install when the dependencies changed
        #[arg(long)]
        no_install: bool,
        #[arg(long)]
        json: bool,
    },
    /// the children of this workspace (in a child: its parent's)
    List {
        #[arg(long)]
        json: bool,
    },
    /// delete a child's folder and state (refused with changes that weren't applied, unless --force)
    Remove {
        target: String,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// remove the children that are applied and unchanged since, or whose folder is gone
    Prune {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
}

/// Whether `bitx worktree …` is this module's (the flag is on); else it's git's.
pub fn handles(first: &str) -> bool {
    first == "worktree" && guard::enabled()
}

/// The arguments after the program name with the global flags bitx takes before a command removed.
fn command_words(args: &[OsString]) -> Vec<String> {
    let all: Vec<String> = args.iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < all.len() {
        if all[i] == "--token" && out.is_empty() {
            i += 2;
            continue;
        }
        out.push(all[i].clone());
        i += 1;
    }
    out
}

/// In a child worktree, a command that would move heads: refused before any work (exit 1; with `--json`, the JSON
/// error on stdout). Elsewhere: nothing.
pub fn refuse_in_child(args: &[OsString]) {
    let words = command_words(args);
    let Some(what) = guard::refused_command(&words) else { return };
    let Ok(cwd) = std::env::current_dir() else { return };
    let Some(peek) = bit_core::workspace::Workspace::peek(&cwd) else { return };
    if peek.root.join(".bit").is_dir() {
        return;
    }
    let Some(r) = guard::refusal(&peek.root, Some(what)) else { return };
    let e = harmony::Error::precondition_failed(r.to_string())
        .hint(format!("run it in the parent {}", r.parent.display()))
        .details(json!({ "reason": guard::CHILD_WORKTREE, "parent": r.parent }));
    fail(&e, words.iter().any(|w| w == "--json"))
}

/// Print `e` (JSON on stdout with `--json`, else on stderr) and exit with its code's exit code.
fn fail(e: &harmony::Error, json: bool) -> ! {
    if json {
        let reason = e.details.as_ref().and_then(|d| d.get("reason")).cloned().unwrap_or(Value::Null);
        let mut err = json!({ "code": e.code, "reason": reason, "message": e.message });
        if let Some(h) = &e.hint {
            err["hint"] = json!(h);
        }
        // (the shape of #318's reasoned errors: {code, message, reason, details})
        if let Some(d) = &e.details {
            let rest: serde_json::Map<String, Value> = d.as_object().into_iter().flatten().filter(|(k, _)| *k != "reason").map(|(k, v)| (k.clone(), v.clone())).collect();
            if !rest.is_empty() {
                err["details"] = Value::Object(rest);
            }
        }
        println!("{}", serde_json::to_string_pretty(&json!({ "ok": false, "error": err })).unwrap_or_default());
    } else {
        eprintln!("error: {}", e.message);
        if let Some(h) = &e.hint {
            eprintln!("  {h}");
        }
    }
    bit_core::diag::exit(e.code.exit_code())
}

/// `e` as a typed error (its code and reason), for [`fail`].
fn typed(e: anyhow::Error) -> harmony::Error {
    harmony::Error::from_anyhow(e, None)
}

fn print_json(v: Value) {
    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Print a diff/apply report (the JSON document with `--json`, else a summary); a conflict exits 1 after printing.
fn finish_report(r: &Report, json: bool, st: &crate::pretty::Style, patch: bool) {
    if json {
        print_json(to_json(r));
    } else {
        let line = |f: &FileChange| {
            let counts = match (f.additions, f.deletions) {
                (Some(a), Some(d)) => format!(" +{a} -{d}"),
                _ if f.binary => " (binary)".to_string(),
                _ => String::new(),
            };
            let to = f.to.as_ref().map(|t| format!(" → {t}")).unwrap_or_default();
            println!("      {:<9} {}{to}{counts}", f.change, f.path);
            if patch {
                if let Some(p) = &f.patch {
                    for l in p.lines() {
                        println!("        {l}");
                    }
                }
            }
        };
        for c in &r.components {
            println!("   {} {}", c.change, c.id);
            c.files.iter().for_each(line);
            for k in &c.config {
                println!("      config {} {}", k.change, k.key);
            }
        }
        if !r.workspace.files.is_empty() || !r.workspace.dependencies.is_empty() || !r.workspace.config.is_empty() {
            println!("   workspace");
            r.workspace.files.iter().for_each(line);
            for d in &r.workspace.dependencies {
                println!("      {} {} {} {}", d.change, d.kind, d.package, d.to.clone().unwrap_or_default());
            }
            for k in &r.workspace.config {
                println!("      config {} {}", k.change, k.key);
            }
        }
        for c in &r.conflicts {
            let what = c["path"].as_str().or(c["component"].as_str()).or(c["package"].as_str()).unwrap_or_default();
            println!("   {} {} ({})", st.red("✗"), what, c["reason"].as_str().unwrap_or_default());
        }
        let s = &r.summary;
        let verb = match r.dry_run {
            _ if r.already_applied => "already applied: nothing to do".to_string(),
            _ if !r.ok => format!("{} conflict(s): nothing written", s.conflicts),
            Some(false) => format!("applied {} file(s), +{} -{}", s.files, s.additions, s.deletions),
            Some(true) => format!("would apply {} file(s), +{} -{}", s.files, s.additions, s.deletions),
            None => format!("{} file(s), +{} -{}", s.files, s.additions, s.deletions),
        };
        let mark = if r.ok { st.green("✓") } else { st.red("✗") };
        println!(" {mark} {}: {verb} ({:.1}s)", r.worktree.name, r.timings.total_ms as f64 / 1000.0);
        if r.ok && r.install_required && !r.installed && !r.already_applied {
            match (&r.install_error, r.dry_run) {
                (Some(e), _) => println!("   install failed: {e}\n   next: fix it, then run {} install here", bit_core::program::BIT),
                (None, Some(false)) => println!("   next: {} install (new components or changed dependencies)", bit_core::program::BIT),
                _ => println!("   apply will run install (new components or changed dependencies; --no-install skips it)"),
            }
        }
    }
    if !r.ok {
        bit_core::diag::exit(1);
    }
}

/// `bitx worktree <args>` (args: from `worktree` on).
pub fn run(args: Vec<OsString>) -> Result<()> {
    let cli = match WorktreeCli::try_parse_from(args) {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            bit_core::diag::exit(e.exit_code());
        }
    };
    let json = match &cli.cmd {
        WorktreeCmd::Add { json, .. }
        | WorktreeCmd::Diff { json, .. }
        | WorktreeCmd::Apply { json, .. }
        | WorktreeCmd::List { json }
        | WorktreeCmd::Remove { json, .. }
        | WorktreeCmd::Prune { json, .. } => *json,
    };
    match dispatch(cli.cmd) {
        Ok(()) => Ok(()),
        Err(e) => fail(&typed(e), json),
    }
}

fn dispatch(cmd: WorktreeCmd) -> Result<()> {
    let app = crate::cap_cmd::app()?;
    let progress = harmony::Progress::silent();
    let st = crate::pretty::Style::detect();
    let wt = || -> Result<std::sync::Arc<Worktrees>> { Ok(app.get::<Worktrees>()?) };
    match cmd {
        WorktreeCmd::Add { name, from_current, path, json } => {
            let _lock = app.lock_writes("workspace.worktree.add", &progress)?;
            let r = wt()?.add(AddInput { name, from_current, path }, &progress)?;
            if json {
                print_json(to_json(&r));
            } else {
                let lane = r.parent.lane.clone().unwrap_or_else(|| "main".into());
                println!(
                    " {} {} · child of {} on {} · {} files · ready in {:.1}s",
                    st.green("✓"),
                    r.worktree.path.display(),
                    r.parent.path.display(),
                    lane,
                    r.files,
                    r.timings.total_ms as f64 / 1000.0
                );
                println!("   next: cd {} && edit, build, test; then from here: {} worktree apply {}", r.worktree.path.display(), bit_core::program::BIT, r.worktree.name);
            }
        }
        WorktreeCmd::Diff { target, patch, json } => {
            let r = wt()?.diff(DiffInput { target, patch }, &progress)?;
            finish_report(&r, json, &st, patch);
        }
        WorktreeCmd::Apply { target, dry_run, no_install, json } => {
            let r = if dry_run {
                wt()?.apply(ApplyInput { target, dry_run, no_install }, &progress)?
            } else {
                let _lock = app.lock_writes("workspace.worktree.apply", &progress)?;
                wt()?.apply(ApplyInput { target, dry_run, no_install }, &progress)?
            };
            finish_report(&r, json, &st, false);
        }
        WorktreeCmd::List { json } => {
            let l =wt()?.list(Default::default(), &progress)?;
            if json {
                print_json(to_json(&l.worktrees));
            } else if l.worktrees.is_empty() {
                println!("no worktrees (make one: {} worktree add <name> --from-current)", bit_core::program::BIT);
            } else {
                for w in &l.worktrees {
                    let mark = if w.current { "●" } else { " " };
                    println!("  {mark} {:<16} {:<50} {}", w.name, w.path.display(), w.state);
                }
            }
        }
        WorktreeCmd::Remove { target, force, json } => {
            let _lock = app.lock_writes("workspace.worktree.remove", &progress)?;
            let r = wt()?.remove(RemoveInput { target, force }, &progress)?;
            if json {
                print_json(to_json(&r));
            } else {
                for w in &r.removed {
                    println!(" {} removed {} ({})", st.green("✓"), w.name, w.path.display());
                }
            }
        }
        WorktreeCmd::Prune { dry_run, json } => {
            let _lock = app.lock_writes("workspace.worktree.prune", &progress)?;
            let r = wt()?.prune(PruneInput { dry_run }, &progress)?;
            if json {
                print_json(to_json(&r));
            } else {
                let verb = if dry_run { "would remove" } else { "removed" };
                for w in &r.removed {
                    println!(" {} {verb} {} ({}, {})", st.green("✓"), w.name, w.path.display(), w.state);
                }
                for w in &r.kept {
                    println!("   kept {} ({}): {}", w.name, w.state, w.why);
                }
                if r.removed.is_empty() && r.kept.is_empty() {
                    println!("no worktrees");
                }
            }
        }
    }
    Ok(())
}
