//! `bitx lane list | show | current | remove`: lanes at a glance. `--json` is legacy's output.

use bit_core::program::BIT;
use std::io::IsTerminal;
use std::time::Instant;

use anyhow::{bail, Result};
use bit_core::lanes::LaneInfo;
use bit_core::workspace::Workspace;
use serde_json::json;

use crate::list_view::vlen;
use crate::pretty::Style;

fn workspace() -> Result<Workspace> {
    Workspace::find(&std::env::current_dir()?)
}

pub fn list(
    details: bool,
    json_out: bool,
    remote: Option<&str>,
    merged: bool,
    not_merged: bool,
) -> Result<()> {
    let started = Instant::now();
    let ws = workspace()?;
    let (lanes, current) = match remote {
        Some(scope) => (
            bit_core::lanes::list_remote(&bit_core::remote::Remote::new(), scope, None)?,
            None,
        ),
        None => bit_core::lanes::list(&ws, merged || not_merged)?,
    };
    let lanes: Vec<&LaneInfo> = lanes
        .iter()
        .filter(|l| !(merged && l.merged != Some(true)) && !(not_merged && l.merged == Some(true)))
        .collect();
    if json_out {
        // the lane's local name: its alias when it has one (switch --alias)
        let current = current
            .as_ref()
            .map(|c| {
                lanes
                    .iter()
                    .find(|l| l.id.as_ref() == Some(c))
                    .and_then(|l| l.alias.clone())
                    .unwrap_or_else(|| c.name.clone())
            })
            .unwrap_or_else(|| "main".into());
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({ "lanes": lanes.iter().map(|l| l.to_json()).collect::<Vec<_>>(), "currentLane": current })
            )?
        );
        return Ok(());
    }
    let st = Style::detect();
    let where_ = remote.map(String::from).unwrap_or_else(|| {
        ws.root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    });
    let left = format!(
        " {} {} {}",
        st.bold(bit_core::cmds!("{BIT} lane list")),
        st.dim("·"),
        st.cyan(&where_)
    );
    let n = lanes.iter().filter(|l| l.id.is_some()).count();
    let right = st.dim(&format!(
        "{n} {} · {} ms",
        if n == 1 { "lane" } else { "lanes" },
        started.elapsed().as_millis()
    ));
    let pad = st
        .width
        .saturating_sub(vlen(&left) + vlen(&right) + 1)
        .max(2);
    println!("{left}{}{right}\n", " ".repeat(pad));
    if lanes.is_empty() {
        println!(
            " {}",
            st.dim(if merged {
                "none of the lanes is merged"
            } else if not_merged {
                "all lanes are merged"
            } else {
                "no lanes"
            })
        );
        return Ok(());
    }
    let width = lanes
        .iter()
        .map(|l| display_name(l).len())
        .max()
        .unwrap_or(4);
    for l in &lanes {
        let is_current = remote.is_none() && l.id == current;
        let mark = if is_current {
            st.green("●")
        } else {
            " ".into()
        };
        let name = display_name(l);
        let painted = if is_current {
            st.bold(&st.green(&name))
        } else if l.id.is_none() {
            st.bold(&name)
        } else {
            name.clone()
        };
        let mut facts = vec![format!(
            "{} {}",
            l.components.len(),
            if l.components.len() == 1 {
                "component"
            } else {
                "components"
            }
        )];
        if l.id.is_some() && !l.exported {
            facts.push(st.yellow("not exported"));
        }
        match l.merged {
            Some(true) => facts.push(st.green("merged")),
            Some(false) => facts.push("not merged".into()),
            None => {}
        }
        if let Some(who) = author_and_age(&l.log) {
            facts.push(who);
        }
        println!(
            " {mark} {painted}{}  {}",
            " ".repeat(width.saturating_sub(name.len())),
            st.dim(&facts.join(" · "))
        );
        if details {
            let mut comps: Vec<_> = l.components.iter().collect();
            comps.sort_by_key(|(id, _)| id.to_string());
            for (id, head) in comps {
                println!("       {} {}", id, st.dim(&short(head)));
            }
        }
    }
    let hint = if remote.is_some() {
        bit_core::cmds!("{BIT} lane import <lane>")
    } else {
        bit_core::cmds!("{BIT} switch <lane> · {BIT} lane show <lane> · {BIT} lane create <name>")
    };
    println!("\n {} {}", st.dim("next ›"), st.dim(hint));
    Ok(())
}

pub fn show(name: Option<&str>, json_out: bool, remote: bool) -> Result<()> {
    let ws = workspace()?;
    let lane = if remote {
        let Some(id) = name.and_then(bit_core::heads::LaneId::parse) else {
            bail!("--remote needs the lane's full id (scope/name)")
        };
        bit_core::lanes::list_remote(&bit_core::remote::Remote::new(), &id.scope, Some(&id.name))?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("lane {id} wasn't found on {}", id.scope))?
    } else {
        bit_core::lanes::get(&ws, name)?
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&lane.to_json())?);
        return Ok(());
    }
    let st = Style::detect();
    let label = |l: &str| st.dim(&format!("{l:<12}"));
    let mut flags = Vec::new();
    if lane.id.is_some() && !lane.exported {
        flags.push(st.yellow("not exported"));
    }
    println!(" {} {}", st.bold(&display_name(&lane)), flags.join(" "));
    if let Some(who) = author_and_age(&lane.log) {
        println!(" {}", st.dim(&format!("created {who}")));
    }
    println!();
    if let Some(f) = &lane.forked_from {
        println!("   {} {f}", label("forked from"));
    }
    if let Some(id) = &lane.id {
        if lane.exported {
            println!(
                "   {} {}",
                label("link"),
                st.cyan(&format!(
                    "https://bit.cloud/{}/~lane/{}",
                    id.scope.replacen('.', "/", 1),
                    id.name
                ))
            );
        }
    }
    if let Some((id, head)) = &lane.readme {
        println!(
            "   {} {id} {}",
            label("readme"),
            st.dim(
                &head
                    .as_deref()
                    .map(short)
                    .unwrap_or_else(|| "not snapped".into())
            )
        );
    }
    let n = lane.components.len();
    println!(
        "   {} {n}",
        label(if n == 1 { "component" } else { "components" })
    );
    let mut comps: Vec<&(bit_core::models::ComponentId, String)> = lane.components.iter().collect();
    comps.sort_by_key(|(id, _)| id.to_string());
    let width = comps
        .iter()
        .map(|(id, _)| id.to_string().len())
        .max()
        .unwrap_or(0);
    for (id, head) in comps {
        let s = id.to_string();
        println!(
            "{}{s}{}  {}",
            " ".repeat(16),
            " ".repeat(width - s.len()),
            st.dim(&short(head))
        );
    }
    if !lane.update_dependents.is_empty() {
        println!(
            "   {} {}",
            label("dependents"),
            st.dim(&format!(
                "{} updated on the lane (not in the workspace)",
                lane.update_dependents.len()
            ))
        );
    }
    Ok(())
}

pub fn current(json_out: bool) -> Result<()> {
    let ws = workspace()?;
    // the lane .bitmap records, even when its object isn't in the local scope (legacy reads only the name)
    let lane = match bit_core::lanes::get(&ws, None) {
        Ok(l) => l,
        Err(e) => match ws
            .bitmap()?
            .lane_id()
            .and_then(|l| bit_core::heads::LaneId::parse(&l))
        {
            Some(id) => {
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(
                            &json!({ "name": id.name, "scope": id.scope, "id": id.to_string(), "isDefault": false, "alias": null })
                        )?
                    );
                } else {
                    println!("{}", id.name);
                }
                return Ok(());
            }
            None => return Err(e),
        },
    };
    if json_out {
        let v = match &lane.id {
            None => {
                json!({ "name": "main", "scope": null, "id": "main", "isDefault": true, "alias": null })
            }
            Some(id) => {
                json!({ "name": id.name, "scope": id.scope, "id": id.to_string(), "isDefault": false, "alias": lane.alias })
            }
        };
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!("{}", display_name(&lane));
    }
    Ok(())
}

pub fn remove(names: &[String], force: bool, silent: bool, remote: bool) -> Result<()> {
    let st = Style::detect();
    if remote {
        return remove_remote(names, force, silent, &st);
    }
    let ws = workspace()?;
    if !silent {
        if !std::io::stdin().is_terminal() {
            bail!("removing lanes asks for confirmation: run it in a terminal, or pass --silent");
        }
        eprint!(
            " remove {} {}? [y/N] ",
            if names.len() == 1 { "lane" } else { "lanes" },
            names.join(", ")
        );
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!(" {}", st.dim("nothing removed"));
            return Ok(());
        }
    }
    let r = bit_core::lanes::remove(&ws, names, force)?;
    for (id, exported) in &r.removed {
        let note = if *exported {
            "local only; the remote lane stays"
        } else {
            "it was never exported"
        };
        println!(
            " {} {} {}",
            st.green("✓"),
            st.bold(&format!("removed {id}")),
            st.dim(&format!("({note})"))
        );
    }
    Ok(())
}

fn display_name(l: &LaneInfo) -> String {
    match (&l.id, &l.alias) {
        (Some(id), Some(a)) => format!("{id} ({a})"),
        _ => l.name(),
    }
}

fn short(h: &str) -> String {
    if h.len() == 40 && h.chars().all(|c| c.is_ascii_hexdigit()) {
        h[..7].to_string()
    } else {
        h.to_string()
    }
}

/// "by ran · 2 days ago", from a lane log
fn author_and_age(log: &serde_json::Value) -> Option<String> {
    let ms: u128 = log["date"].as_str().and_then(|d| d.parse().ok())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    let s = (now.saturating_sub(ms) / 1000) as u64;
    let age = match s {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        86_400..=172_799 => "1 day ago".to_string(),
        172_800..=2_591_999 => format!("{} days ago", s / 86_400),
        _ => format!("{} months ago", s / 2_592_000),
    };
    Some(match log["username"].as_str() {
        Some(u) => format!("by {u} · {age}"),
        None => age,
    })
}

/// `bitx lane merge <lane> [pattern]`
#[allow(clippy::too_many_arguments)]
pub fn merge(
    lane: &str,
    pattern: Option<&str>,
    strategy: Option<&str>,
    manual: bool,
    workspace_only: bool,
    no_snap: bool,
    no_auto_snap: bool,
    message: Option<&str>,
    skip_fetch: bool,
    squash: Option<bool>,
    ignore_config_changes: bool,
    skip_install: bool,
    detach_head: bool,
    resolve_unrelated: Option<bit_core::merge::Strategy>,
    tag: bool,
    include_deps: bool,
    exclude_non_lane_comps: bool,
    build: bool,
) -> Result<()> {
    let st = Style::detect();
    let ws = workspace()?;
    let remote = bit_core::remote::Remote::new();
    if no_snap && message.is_some() {
        bail!("unable to use \"noSnap\" and \"message\" flags together");
    }
    let strategy = match (strategy, manual) {
        (Some(s), _) => Some(bit_core::merge::Strategy::parse(s)?),
        (None, true) => Some(bit_core::merge::Strategy::Manual),
        _ => None,
    };
    // any `<scope>/main` is main (legacy LaneId.isDefault)
    let lane = if lane
        .rsplit_once('/')
        .is_some_and(|(_, n)| n == bit_core::heads::DEFAULT_LANE)
    {
        bit_core::heads::DEFAULT_LANE
    } else {
        lane
    };
    if tag && ws.bitmap()?.lane_id().is_some() {
        bail!("--tag only possible when on main. switch to main to merge {lane} with --tag");
    }
    let opts = bit_core::lane_merge::LaneMergeOptions {
        lane: lane.to_string(),
        pattern: pattern.map(String::from),
        workspace_only,
        strategy,
        no_snap,
        no_auto_snap,
        message: message.map(String::from),
        skip_fetch,
        squash,
        ignore_config_changes,
        defer_snap: true,
        detach_head,
        resolve_unrelated,
        include_deps,
        exclude_non_lane_comps,
    };
    let prog = crate::progress_view::Progress::start("lane merge");
    let r = bit_core::lane_merge::merge_lane(&ws, &remote, &opts);
    prog.finish();
    let mut r = r?;
    let n = r.components.len() + r.added.len() + r.removed.len();
    println!(
        " {} {}",
        st.bold(&format!("{} → {}", r.other, r.current)),
        st.dim(&format!(
            "{n} {}",
            if n == 1 { "component" } else { "components" }
        ))
    );
    if r.components
        .iter()
        .all(|c| matches!(c.outcome, bit_core::merge::Outcome::AlreadyMerged))
        && r.added.is_empty()
        && r.removed.is_empty()
    {
        println!(
            " {} {}",
            st.green("✓"),
            st.bold(&format!(
                "nothing to merge: {} already has {}'s changes",
                r.current, r.other
            ))
        );
        return Ok(());
    }
    // what merged, then the install, then the merge snaps
    let changed: Vec<_> = r
        .components
        .iter()
        .filter(|c| !matches!(c.outcome, bit_core::merge::Outcome::AlreadyMerged))
        .cloned()
        .collect();
    let unchanged = r.components.len() - changed.len();
    crate::component_cmds::print_workspace_deps(&st, &r.workspace_deps);
    for id in &r.added {
        println!(
            " {} {} {}",
            st.green("+"),
            st.bold(&id.to_string()),
            st.dim("added to the workspace")
        );
    }
    for id in &r.removed {
        println!(
            " {} {} {}",
            st.red("−"),
            st.bold(&id.to_string()),
            st.dim(&format!(
                "deleted on {}: removed from the workspace",
                r.other
            ))
        );
    }
    crate::component_cmds::print_merge(&st, &changed, &[], None, strategy);
    if unchanged > 0 {
        println!("   {}", st.dim(&format!("{unchanged} already up to date")));
    }
    if r.squashed > 0 {
        println!(
            " {}",
            st.dim(&format!(
                "{} squashed (--no-squash keeps {}'s snaps history)",
                r.squashed, r.other
            ))
        );
    }
    // like legacy: dependencies installed before the merge snaps, so they record what the merge brought in
    if r.changed_workspace && !skip_install && r.snap_skipped.is_none() {
        install_brief(&ws, &remote, &st)?;
    }
    if !r.pending_snap.is_empty() {
        let prog = crate::progress_view::Progress::start("snap");
        // --tag (on main): the merge versions are tags (legacy)
        let s = if tag {
            bit_core::snap::tag(
                &ws,
                message.unwrap_or(""),
                &r.pending_snap,
                &bit_core::snap::TagOpts::default(),
            )
        } else if detach_head {
            bit_core::snap::snap_detached(&ws, message.unwrap_or(""), &r.pending_snap)
        } else {
            bit_core::snap::snap(&ws, message.unwrap_or(""), &r.pending_snap)
        };
        prog.finish();
        let s = s?;
        r.snapped = s
            .snapped
            .iter()
            .map(|x| {
                (
                    x.id.clone(),
                    x.hash.clone(),
                    r.pending_snap.contains(&x.id.to_string()),
                )
            })
            .collect();
        // --build (legacy's: the merge snaps get the build pipeline, as `snap --build`); a failed build resets them
        if build {
            let deploy = if tag {
                bit_core::build_pipeline::Deploy::Tag
            } else {
                bit_core::build_pipeline::Deploy::Snap
            };
            crate::remote_cmds::build_new_versions(
                &ws,
                &st,
                &s.snapped,
                &crate::remote_cmds::LocalBuild {
                    build: true,
                    ..Default::default()
                },
                deploy,
            )?;
        }
    } else if build && r.snap_skipped.is_none() && !no_snap {
        println!(
            " {} {}",
            st.dim("·"),
            st.dim("--build: no merge snaps to build")
        );
    }
    if !r.snapped.is_empty() {
        // the merge snaps are the components listed above; their dependents are snapped along (bitx status lists them)
        let merges = r.snapped.iter().filter(|(_, _, m)| *m).count();
        let deps = r.snapped.len() - merges;
        let mut what = vec![format!(
            "{merges} merge {}",
            if merges == 1 { "snap" } else { "snaps" }
        )];
        if deps > 0 {
            what.push(format!(
                "{deps} {} (dependencies updated)",
                if deps == 1 { "dependent" } else { "dependents" }
            ));
        }
        println!(
            " {} {} {}",
            st.green("◆"),
            st.bold(&format!("snapped {}", r.snapped.len())),
            st.dim(&format!("· {}", what.join(" · ")))
        );
        println!(
            "\n {} {}",
            st.dim("next ›"),
            st.dim(bit_core::cmds!(
                "{BIT} export · undo: {BIT} lane merge-abort"
            ))
        );
        return Ok(());
    }
    crate::component_cmds::print_merge(&st, &[], &r.snapped, r.snap_skipped.as_deref(), strategy);
    if r.snap_skipped.is_some() {
        println!(
            " {} {}",
            st.dim("undo  ›"),
            st.dim(bit_core::cmds!("{BIT} lane merge-abort"))
        );
    } else if r.snapped.is_empty() {
        println!(
            "\n {} {}",
            st.dim("next ›"),
            st.dim(bit_core::cmds!(
                "{BIT} export · undo: {BIT} lane merge-abort"
            ))
        );
    }
    Ok(())
}

/// The install a merge runs, in one line (failures, new vulnerable packages and compile errors in full); `bitx
/// install` shows the whole report.
fn install_brief(ws: &Workspace, remote: &bit_core::remote::Remote, st: &Style) -> Result<()> {
    let started = Instant::now();
    let prog = crate::progress_view::Progress::start("install");
    let r = bit_core::install::install(ws, remote, false, false, false, false);
    prog.finish();
    let r = r?;
    let mut parts: Vec<String> = Vec::new();
    if r.resolved > 0 {
        parts.push(format!(
            "{} new {}",
            r.resolved,
            if r.resolved == 1 {
                "package"
            } else {
                "packages"
            }
        ));
    }
    if r.lock_written {
        parts.push("bit.lock updated".into());
    }
    if parts.is_empty() {
        parts.push("no package changes".into());
    }
    let mark = if r.failures.is_empty() {
        st.green("✓")
    } else {
        st.yellow("⚠")
    };
    println!(
        " {mark} {} {}",
        st.bold("installed"),
        st.dim(&format!(
            "· {} · {:.1}s",
            parts.join(" · "),
            started.elapsed().as_secs_f32()
        ))
    );
    for f in &r.failures {
        println!("   {}", st.red(f));
    }
    if !r.vulnerable.is_empty() {
        println!(
            "   {}",
            st.yellow(&format!(
                "{} new {} with known vulnerabilities · {BIT} audit",
                r.vulnerable.len(),
                if r.vulnerable.len() == 1 {
                    "package"
                } else {
                    "packages"
                }
            ))
        );
    }
    // the merged components compiled and the workspace's config files written, like after `bitx install`
    let prog = crate::progress_view::Progress::start("compile");
    let c = bit_core::compile::compile(ws, &[], false);
    prog.finish();
    let c = c?;
    if !c.errors.is_empty() {
        println!(
            "   {}",
            st.red(&format!(
                "{} failed to compile ({BIT} compile)",
                c.errors.len()
            ))
        );
    }
    if bit_core::ws_config::enabled(ws) {
        let _ = bit_core::ws_config::write(ws, &bit_core::ws_config::WsConfigOptions::default());
    }
    Ok(())
}

/// `bitx lane merge-abort`
pub fn merge_abort() -> Result<()> {
    let st = Style::detect();
    let ws = workspace()?;
    let removed = bit_core::lane_merge::merge_abort(&ws, &bit_core::remote::Remote::new())?;
    println!(
        " {} {} {}",
        st.green("✓"),
        st.bold("lane merge aborted"),
        st.dim("workspace, .bitmap and lane back to before the merge")
    );
    for d in &removed {
        println!(
            "   {} {}",
            st.dim("-"),
            st.dim(&format!("{d} (added by the merge)"))
        );
    }
    Ok(())
}

/// `bitx lane rename <new-name> [--lane-name <lane>]`
pub fn rename(new_name: &str, lane_name: Option<&str>) -> Result<()> {
    let st = Style::detect();
    let ws = workspace()?;
    let old = bit_core::lane::rename(&ws, new_name, lane_name)?;
    println!(
        " {} {} {}",
        st.green("✓"),
        st.bold(&format!("lane {old} renamed to {new_name}")),
        st.dim(bit_core::cmds!(
            "the remote lane is renamed by the next {BIT} export"
        ))
    );
    Ok(())
}

/// `bitx lane diff [from] [to]`
pub fn diff(values: &[String], pattern: Option<&str>, stat: bool, no_pager: bool) -> Result<()> {
    let st = Style::detect();
    // inside a bare scope (a remote's directory): the scope's lanes
    let cwd = std::env::current_dir()?;
    let r = if bit_core::workspace::Workspace::find(&cwd).is_err()
        && cwd.join("scope.json").is_file()
        && cwd.join("objects").is_dir()
    {
        bit_core::lane_diff::lane_diff_in_scope(
            &cwd,
            &bit_core::remote::Remote::new(),
            values,
            pattern,
        )?
    } else {
        bit_core::lane_diff::lane_diff(
            &workspace()?,
            &bit_core::remote::Remote::new(),
            values,
            pattern,
        )?
    };
    render_lane_diff(&st, &r, stat, no_pager);
    Ok(())
}

/// `bitx lane history-diff [history-id] [to-history-id]`
pub fn history_diff(
    ids: &[String],
    lane: Option<&str>,
    pattern: Option<&str>,
    stat: bool,
    no_pager: bool,
) -> Result<()> {
    let st = Style::detect();
    let r = bit_core::lane_diff::history_diff(
        &workspace()?,
        &bit_core::remote::Remote::new(),
        lane,
        ids,
        pattern,
    )?;
    render_lane_diff(&st, &r, stat, no_pager);
    Ok(())
}

fn render_lane_diff(
    st: &Style,
    r: &bit_core::lane_diff::LaneDiffReport,
    stat: bool,
    no_pager: bool,
) {
    use std::fmt::Write as _;
    let flags = crate::diff_view::Flags {
        name_only: false,
        stat,
        files_only: false,
        configs_only: false,
        json: false,
        no_pager,
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        " {} {}",
        st.bold(&format!("{} → {}", r.from, r.to)),
        st.dim(&format!(
            "{} changed · {} unchanged",
            r.diffs.len(),
            r.unchanged.len()
        ))
    );
    for d in &r.diffs {
        out.push('\n');
        crate::diff_view::render(&mut out, st, d, &flags);
    }
    let list = |out: &mut String, title: String, ids: &[bit_core::models::ComponentId]| {
        if !ids.is_empty() {
            let _ = writeln!(out, "\n {}", st.bold(&title));
            for id in ids {
                let _ = writeln!(out, "   {} {id}", st.green("+"));
            }
        }
    };
    list(
        &mut out,
        format!("new on {} ({} has no version)", r.to, r.from),
        &r.new_in_to,
    );
    list(&mut out, format!("only on {}", r.from), &r.new_in_from);
    if !r.failures.is_empty() {
        let _ = writeln!(out, "\n {}", st.red("diff failed on:"));
        for (id, e) in &r.failures {
            let _ = writeln!(
                out,
                "   {} {id}  {}",
                st.red("✖"),
                st.dim(e.lines().next().unwrap_or(""))
            );
        }
    }
    if r.diffs.is_empty()
        && r.new_in_to.is_empty()
        && r.new_in_from.is_empty()
        && r.failures.is_empty()
    {
        let _ = writeln!(out, " {} {}", st.green("✓"), st.bold("no differences"));
    }
    crate::diff_view::page(&out, no_pager);
}

/// `bitx lane alias <lane> <alias>`
pub fn alias(lane: &str, alias: &str) -> Result<()> {
    let st = Style::detect();
    let id = bit_core::lane::alias(&workspace()?, lane, alias)?;
    println!(
        " {} {} {}",
        st.green("✓"),
        st.bold(&format!("{alias} → {id}")),
        st.dim("a local alias: it never reaches the remote")
    );
    Ok(())
}

/// `bitx lane history [lane] [--id <history-id>] [--json]`
pub fn history(lane: Option<&str>, id: Option<&str>, json_out: bool) -> Result<()> {
    let st = Style::detect();
    let (lane_id, items) =
        bit_core::lane::history(&workspace()?, &bit_core::remote::Remote::new(), lane)?;
    let to_json = |i: &bit_core::lane::HistoryItem| {
        let mut v = json!({ "id": i.id, "date": i.date, "username": i.username, "message": i.message, "components": i.components });
        if !i.update_dependents.is_empty() {
            v["updateDependents"] = json!(i.update_dependents);
        }
        v
    };
    if let Some(id) = id {
        let i = items
            .iter()
            .find(|i| i.id == id)
            .ok_or_else(|| anyhow::anyhow!("history id {id} was not found"))?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&to_json(i))?);
            return Ok(());
        }
        let age =
            author_and_age(&json!({ "date": i.date, "username": i.username })).unwrap_or_default();
        println!(" {} {}  {}", st.bold(&i.id), st.dim(&age), i.message);
        for c in &i.components {
            println!("   {c}");
        }
        if !i.update_dependents.is_empty() {
            println!("\n {}", st.dim("updateDependents"));
            for c in &i.update_dependents {
                println!("   {c}");
            }
        }
        return Ok(());
    }
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items.iter().map(to_json).collect::<Vec<_>>())?
        );
        return Ok(());
    }
    println!(
        " {} {}",
        st.bold(&lane_id.to_string()),
        st.dim(&format!("{} history entries, oldest first", items.len()))
    );
    for i in &items {
        let age =
            author_and_age(&json!({ "date": i.date, "username": i.username })).unwrap_or_default();
        let n = i.components.len();
        println!(
            "   {}  {}  {}  {}",
            st.dim(&i.id),
            if i.message.is_empty() {
                st.dim("(no message)")
            } else {
                i.message.clone()
            },
            st.dim(&age),
            st.dim(&format!(
                "{n} {}",
                if n == 1 { "component" } else { "components" }
            ))
        );
    }
    if let Some(last) = items.last() {
        println!(
            "\n {} {}",
            st.dim("next ›"),
            st.dim(&format!(
                "{BIT} lane history --id {} · {BIT} lane checkout <history-id>",
                last.id
            ))
        );
    }
    Ok(())
}

/// `bitx lane checkout <history-id>` / `bitx lane revert <history-id>`
pub fn checkout_history(
    history_id: &str,
    revert: bool,
    restore_deleted: bool,
    strategy: Option<&str>,
    skip_install: bool,
) -> Result<()> {
    let st = Style::detect();
    let ws = workspace()?;
    let strategy = match strategy {
        Some(s) => bit_core::checkout::Strategy::parse(s)?,
        None => bit_core::checkout::Strategy::None,
    };
    let r = bit_core::lane::checkout_history(
        &ws,
        &bit_core::remote::Remote::new(),
        history_id,
        revert,
        restore_deleted,
        strategy,
    )?;
    let what = if revert { "reverted" } else { "checked out" };
    let n = r.checked.len();
    println!(
        " {} {} {}",
        st.green("✓"),
        st.bold(&format!(
            "{what} {n} {} to history {history_id}",
            if n == 1 { "component" } else { "components" }
        )),
        st.dim(&format!("{} up to date", r.up_to_date))
    );
    let short = |v: &str| {
        if v.len() == 40 {
            v[..7].to_string()
        } else {
            v.to_string()
        }
    };
    for c in &r.checked {
        let versions = if c.from.is_empty() {
            format!("new · {}", short(&c.to))
        } else {
            format!("{} → {}", short(&c.from), short(&c.to))
        };
        let mark = if c.conflicts.is_empty() {
            st.magenta("↻")
        } else {
            st.yellow("!")
        };
        println!(
            "   {mark} {}  {}  {}",
            c.id,
            versions,
            st.dim(&format!("{} written", c.written))
        );
        for f in &c.conflicts {
            println!("       {} {f}", st.yellow("conflict"));
        }
    }
    for (id, why) in &r.skipped {
        println!("   {} {}  {}", st.dim("·"), id, st.dim(why));
    }
    if revert && n > 0 {
        println!("\n {} {}", st.dim("next ›"), st.dim(bit_core::cmds!("the versions stay: the components show as modified - {BIT} snap to keep the reverted code")));
    }
    if n > 0 && !skip_install {
        println!();
        crate::remote_cmds::install(false, false, false, false, false, false)?;
    }
    Ok(())
}

/// `bitx lane change-scope <scope> [--lane-name <lane>]`
pub fn change_scope(scope: &str, lane_name: Option<&str>) -> Result<()> {
    let st = Style::detect();
    let (name, before) = bit_core::lane::change_scope(&workspace()?, scope, lane_name)?;
    println!(
        " {} {} {}",
        st.green("✓"),
        st.bold(&format!("{name} will be exported to {scope}")),
        st.dim(&format!("was {before}"))
    );
    Ok(())
}

/// `bitx lane fetch [lane] [--all]`
pub fn fetch(lane: Option<&str>, all: bool) -> Result<()> {
    let st = Style::detect();
    for (id, n) in
        bit_core::lane::fetch(&workspace()?, &bit_core::remote::Remote::new(), lane, all)?
    {
        println!(
            " {} {} {}",
            st.green("✓"),
            st.bold(&id.to_string()),
            st.dim(&format!(
                "{n} components fetched · remote heads updated (the local lane is unchanged)"
            ))
        );
    }
    Ok(())
}

/// `bit fetch --lanes` with no lane ids: every remote-tracked lane merged with its remote, and main's heads.
/// `all_history`: then every version of the fetched components (legacy `--all-history`).
pub fn fetch_tracked(all_history: bool) -> Result<()> {
    let st = Style::detect();
    let ws = workspace()?;
    let (lanes, main) = bit_core::lane::fetch_tracked(&ws, &bit_core::remote::Remote::new())?;
    for (id, n) in &lanes {
        println!(" {} {} {}", st.green("✓"), st.bold(&id.to_string()), st.dim(&format!("{n} components fetched · the local lane is up to date with the remote where it was behind")));
    }
    println!(
        " {} {} {}",
        st.green("✓"),
        st.bold("main"),
        st.dim(&format!("{main} components' heads fetched"))
    );
    if all_history {
        let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
        let mut ids: Vec<String> = ws
            .bitmap()?
            .entries
            .iter()
            .filter(|e| !e.is_new() && !e.id().scope.is_empty())
            .map(|e| e.id().to_string())
            .collect();
        for (id, _) in &lanes {
            ids.extend(
                repo.remote_lane_heads(&id.scope, &id.name)?
                    .into_iter()
                    .map(|h| format!("{}/{}", h.scope, h.name)),
            );
        }
        ids.sort();
        ids.dedup();
        crate::remote_cmds::fetch_all_history(&ids)?;
    }
    Ok(())
}

/// `bitx lane updates [lane]`
pub fn updates(lane: Option<&str>, json_out: bool) -> Result<()> {
    let st = Style::detect();
    let (id, ids, source) =
        bit_core::lane::updates(&workspace()?, &bit_core::remote::Remote::new(), lane)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({ "laneId": id.to_string(), "updateDependents": ids })
            )?
        );
        return Ok(());
    }
    let hint = match &source {
        bit_core::lane::UpdatesSource::Remote => None,
        bit_core::lane::UpdatesSource::LocalOnly => {
            Some("the local lane object: the lane isn't on the remote".to_string())
        }
        bit_core::lane::UpdatesSource::RemoteUnavailable(e) => Some(format!(
            "the local lane object: the remote couldn't be reached ({})",
            e.lines().next().unwrap_or("")
        )),
    };
    if ids.is_empty() {
        println!(
            " {} {}",
            st.green("✓"),
            st.bold(&format!(
                "no dependents were cascaded onto lane {id} by Ripple CI"
            ))
        );
    } else {
        println!(
            " {} {}",
            st.bold(&format!("updates cascaded onto {id}")),
            st.dim(&format!(
                "{} · {BIT} lane updates --undo to remove them",
                ids.len()
            ))
        );
        for i in &ids {
            println!("   {} {i}", st.dim("↻"));
        }
    }
    if let Some(h) = hint {
        println!(" {}", st.dim(&h));
    }
    Ok(())
}

/// `bitx lane updates [lane] --undo`: the cascaded dependents removed from the lane, on the remote and locally.
pub fn undo_updates(lane: Option<&str>, json_out: bool) -> Result<()> {
    let st = Style::detect();
    let r = bit_core::lane::undo_updates(&workspace()?, &bit_core::remote::Remote::new(), lane)?;
    if json_out {
        let out = json!({ "laneId": r.id.to_string(), "removed": r.removed, "remoteChanged": r.remote_changed, "localChanged": r.local_changed, "remoteSkipped": r.remote_skipped });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if r.removed.is_empty() {
        let cleaned = if r.local_changed {
            " · stale entries were cleaned from the local lane"
        } else {
            ""
        };
        println!(
            " {} {}",
            st.green("✓"),
            st.bold(&format!(
                "no cascaded updates to remove from lane {}{cleaned}",
                r.id
            ))
        );
        return Ok(());
    }
    let noun = if r.removed.len() == 1 {
        "update"
    } else {
        "updates"
    };
    println!(
        " {} {}",
        st.green("✓"),
        st.bold(&format!(
            "removed {} cascaded {noun} from lane {}",
            r.removed.len(),
            r.id
        ))
    );
    for i in &r.removed {
        println!("   {} {i}", st.dim("−"));
    }
    if r.remote_skipped {
        println!(
            " {}",
            st.dim(
                "the lane was not found on the remote, so only the local lane object was changed"
            )
        );
    }
    Ok(())
}

/// `lane remove --remote`: delete (archive) lanes on their remote, by full id (`scope/name`).
fn remove_remote(names: &[String], force: bool, silent: bool, st: &Style) -> Result<()> {
    let ids = names
        .iter()
        .map(|n| {
            bit_core::heads::LaneId::parse(n)
                .filter(|l| !l.scope.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("\"{n}\": a remote lane is named by its full id, scope/name")
                })
        })
        .collect::<Result<Vec<_>>>()?;
    if !silent {
        if !std::io::stdin().is_terminal() {
            bail!("deleting remote lanes asks for confirmation: run it in a terminal, or pass --silent");
        }
        eprint!(
            " delete {} {} on the remote? [y/N] ",
            if names.len() == 1 { "lane" } else { "lanes" },
            names.join(", ")
        );
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!(" {}", st.dim("nothing deleted"));
            return Ok(());
        }
    }
    let removed = bit_core::remote::Remote::new().delete_lanes(&ids, force)?;
    for id in names {
        if removed.iter().any(|r| r == id) {
            println!(
                " {} {}",
                st.green("✓"),
                st.bold(&format!("deleted {id} on the remote"))
            );
        } else {
            println!(
                " {} {}",
                st.yellow("◌"),
                st.dim(&format!("{id}: the remote doesn't have it"))
            );
        }
    }
    Ok(())
}
