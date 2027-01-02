//! `bitx worktree …` (subagent mode, behind `BITX_WORKTREES=1`; without it `worktree` stays git's): child worktrees
//! through the `cocycles.workspace/worktree` capability, and the refusal of head-moving commands in a child.
//!
//! Every subcommand takes `--json` and never prompts. A failure with `--json` prints `{"ok": false, "error": {code,
//! reason, message, hint}}` on stdout; the exit code is the error code's (harmony-2 D3: 1, 2 for invalid input).

use anyhow::Result;
use bitx_capabilities::worktree::child::{to_json, AddInput, PruneInput, RemoveInput};
use bitx_capabilities::worktree::Worktrees;
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "worktree", about = "child worktrees of this workspace (subagent mode)")]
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
    first == "worktree" && bit_core::worktree::enabled()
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
    let Some(what) = bit_core::worktree::refused_command(&words) else { return };
    let Ok(cwd) = std::env::current_dir() else { return };
    let Some(peek) = bit_core::workspace::Workspace::peek(&cwd) else { return };
    if peek.root.join(".bit").is_dir() {
        return;
    }
    let Some(r) = bit_core::worktree::refusal(&peek.root, Some(what)) else { return };
    let e = harmony::Error::precondition_failed(r.to_string())
        .hint(format!("run it in the parent {}", r.parent.display()))
        .details(json!({ "reason": bit_core::worktree::CHILD_WORKTREE, "parent": r.parent }));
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
        if let Some(d) = &e.details {
            for (k, v) in d.as_object().into_iter().flatten() {
                if k != "reason" {
                    err[k] = v.clone();
                }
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
        WorktreeCmd::Add { json, .. } | WorktreeCmd::List { json } | WorktreeCmd::Remove { json, .. } | WorktreeCmd::Prune { json, .. } => *json,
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
        WorktreeCmd::List { json } => {
            let l = wt()?.list(Default::default(), &progress)?;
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
