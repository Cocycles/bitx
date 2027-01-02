//! `bitx switch --json` and `--branch` (the rest of switch's output is remote_cmds::switch).

use anyhow::Result;
use bit_core::remote::Remote;
use bit_core::workspace::Workspace;
use serde_json::json;

use crate::pretty::Style;

pub fn switch(opts: &bit_core::switch::SwitchOptions, verbose: bool, skip_install: bool, as_json: bool, branch: bool) -> Result<()> {
    if branch {
        git_branch_for_lane(&opts.lane, as_json)?;
    }
    if !as_json {
        return crate::remote_cmds::switch(opts, verbose, skip_install);
    }
    // through the lanes capability (docs/harmony-2.md): the same bit-core switch
    let app = crate::cap_cmd::app()?;
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    // a refusal (unsnapped changes that don't carry over) is a JSON error with its reason, exit 1
    let r = match app.get::<bitx_capabilities::units::Lanes>()?.switch(opts.into(), &harmony::Progress::silent()) {
        Ok(r) => r.report,
        Err(e) => {
            crate::plan_view::exit_json_if_reasoned(&e);
            return Err(e);
        }
    };
    let c = &r.checkout;
    let target = r.lane.as_ref().map(|l| l.to_string()).unwrap_or_else(|| "main".into());
    if c.dry_run {
        let mut out = crate::plan_view::plan_json(c);
        out["target"] = json!(target);
        out["restoredStash"] = json!(r.restored_stash);
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    // (legacy's keys first, as legacy's `switch --json` has them)
    let mut out = json!({
        "components": c.checked.iter().map(|x| json!({ "id": format!("{}@{}", x.id, x.to), "filesWritten": x.written, "filesRemoved": x.removed, "merged": x.merged, "conflicts": x.conflicts })).collect::<Vec<_>>(),
        "failedComponents": c.skipped.iter().map(|(id, why)| json!({ "id": id.to_string(), "unchangedMessage": why })).collect::<Vec<_>>(),
    });
    out["target"] = json!(target);
    out["plan"] = json!(c.plan);
    out["safetyStash"] = json!(c.safety_stash);
    out["restoredStash"] = json!(r.restored_stash);
    println!("{}", serde_json::to_string_pretty(&out)?);
    if !c.checked.is_empty() && !skip_install && c.checked.iter().all(|x| x.conflicts.is_empty()) {
        // the install's own output goes to stderr's progress only; the JSON stays the whole stdout
        let report = bit_core::install::install(&ws, &Remote::new(), false, false, false, false)?;
        if !report.failures.is_empty() {
            eprintln!("install: {}", report.failures.join("; "));
        }
    }
    Ok(())
}

/// Legacy's createGitBranchForLane: `git checkout -b <lane>` (the lane as given, `scope/name` too) before switching;
/// a failure is a warning.
pub(crate) fn git_branch_for_lane(name: &str, quiet: bool) -> Result<()> {
    let st = Style::detect();
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let warn = |w: String| {
        if quiet {
            eprintln!("warning: {w}");
        } else {
            println!(" {} {}", st.yellow("⚠"), w);
        }
    };
    if !ws.root.join(".git").exists() {
        warn("Git repository not found. Skipping git branch creation.".into());
        return Ok(());
    }
    let out = std::process::Command::new("git").args(["checkout", "-b", name]).current_dir(&ws.root).output()?;
    if !out.status.success() {
        warn(format!("Failed to create git branch \"{name}\": {}", String::from_utf8_lossy(&out.stderr).trim()));
    } else if !quiet {
        println!(" {} created and checked out git branch {name}", st.green("✓"));
    }
    Ok(())
}
