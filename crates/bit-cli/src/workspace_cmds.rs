use bit_core::program::BIT;
use std::collections::HashSet;

use anyhow::{Context, Result};
use bit_core::models::{ComponentId, ModelComponent, Version};
use bit_core::repo::Repository;
use bit_core::status::{status as compute_status, ComponentStatus, FileChange};
use bit_core::workspace::Workspace;
use serde_json::json;

fn workspace() -> Result<Workspace> {
    Workspace::find(&std::env::current_dir()?)
}

/// Exit with code 1 once the output is printed when status found what --strict / --fail-on-error fail on.
fn exit_for_issues(fail: bool) -> Result<()> {
    if fail {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        bit_core::diag::exit(1);
    }
    Ok(())
}

/// Windows (no background refresh yet): whether `bitx status` shows itself at once and the API verdicts the
/// workspace's TypeScript gives once they're ready (a terminal), or everything together (redirected, `--json`).
/// `BITX_STATUS_LIVE=1`/`0` forces it on or off.
#[cfg(windows)]
fn live_status() -> bool {
    use std::io::IsTerminal;
    match std::env::var("BITX_STATUS_LIVE").ok().as_deref() {
        Some("1") => true,
        Some("0") => false,
        _ => std::io::stdout().is_terminal() && std::env::var("TERM").map_or(true, |t| t != "dumb"),
    }
}

/// What replaces the status a terminal was shown before TypeScript judged `judging` (`before`) with the complete one
/// (`after`): redrawn in place when all of it is still on screen - moved up over it and cleared - else the verdicts
/// as rows below it. Nothing when they didn't change it.
#[cfg(windows)]
fn redraw(
    before: &str,
    after: &str,
    report: &bit_core::status::StatusReport,
    judging: &std::collections::BTreeSet<ComponentId>,
    st: &crate::pretty::Style,
) -> String {
    if before == after {
        return String::new();
    }
    let lines = before.matches('\n').count();
    // (every line within the terminal's width - none wrapped - and all of them below its top)
    let fits = terminal_size::terminal_size()
        .is_some_and(|(w, h)| w.0 as usize >= st.width && lines < h.0 as usize);
    if fits && lines > 0 {
        return format!("\x1b[{lines}A\x1b[J{after}");
    }
    crate::pretty::judged_rows(report, judging, st)
}

/// legacy's default lane id (consumer.getDefaultLaneId: `LaneId.from('main', scope.name)`): the local scope's
/// scope.json name, then `/main`; a bare `main` when there's no name (LaneId.toString without a scope).
fn default_lane_id(ws: &Workspace) -> String {
    let name = bit_core::repo::Repository::open(&ws.scope_path)
        .ok()
        .and_then(|r| r.scope_json().ok().flatten())
        .and_then(|sj| {
            sj["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .map(String::from)
        });
    match name {
        Some(n) => format!("{n}/main"),
        None => "main".into(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn status(
    as_json: bool,
    verbose: bool,
    expand: bool,
    warnings: bool,
    classic: bool,
    updates: bool,
    strict: bool,
    fail_on_error: bool,
    quick: bool,
) -> Result<()> {
    if quick {
        return quick_status(as_json, classic);
    }
    let ws = workspace()?;
    let started = std::time::Instant::now();
    let mut report = compute_status(&ws)?;
    let mut forked_updates: Option<Vec<bit_core::lane_merge::PendingUpdate>> = None;
    // --updates (legacy --lanes): what main has that the lane doesn't (fetches main)
    if updates {
        let prog = crate::progress_view::Progress::start("status");
        let remote = bit_core::remote::Remote::new();
        let r = bit_core::lane_merge::updates_from_main(&ws, &remote);
        let forked = bit_core::lane_merge::updates_from_forked(&ws, &remote);
        prog.finish();
        report.updates_from_main = Some(r?);
        forked_updates = Some(forked?);
    }
    // legacy sorts ids (with version) by localeCompare
    report.components.sort_by(|a, b| {
        let key = |s: &ComponentStatus| {
            if s.version.is_empty() {
                s.id.to_string()
            } else {
                format!("{}@{}", s.id, s.version)
            }
        };
        bit_core::collate::locale_compare(&key(a), &key(b))
    });
    report
        .staged
        .sort_by(|a, b| bit_core::collate::locale_compare(&a.id.to_string(), &b.id.to_string()));
    let name = ws
        .root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let opts = crate::pretty::Options {
        verbose,
        all: expand,
        warnings,
    };
    // what each changed component's API change means for its consumers (the classic legacy text has no room for it):
    // TypeScript's verdicts from the cache, syntax's where it has none - status never waits for TypeScript - and those
    // judged in the background for the next status (`api_refresh`)
    let mut pending = std::collections::BTreeSet::new();
    // (where the background refresh isn't supported yet - Windows: TypeScript judges here, as before - a terminal
    // shown the status at once, the verdicts added when they're ready)
    #[cfg(windows)]
    let mut shown: Option<(String, std::collections::BTreeSet<ComponentId>)> = None;
    if !classic && crate::api_refresh::SUPPORTED {
        let (r, p) = report.with_cached_api(&ws);
        report = r;
        pending = p;
    } else if !classic {
        #[cfg(windows)]
        {
            if !as_json && !ws.is_manifest_mode() && live_status() {
                let st = crate::pretty::Style::detect();
                report = report.with_judged_api_live(&ws, &mut |standing, judging| {
                    use std::io::Write;
                    let unchecked = crate::pretty::Unchecked {
                        ids: judging,
                        refresh: None,
                        judging: true,
                    };
                    let text = crate::pretty::render_unchecked(
                        standing,
                        &name,
                        started.elapsed(),
                        &opts,
                        &st,
                        &unchecked,
                    );
                    print!("{text}");
                    let _ = std::io::stdout().flush();
                    shown = Some((text, judging.clone()));
                });
            } else {
                report = report.with_judged_api(&ws);
            }
        }
        #[cfg(not(windows))]
        {
            report = report.with_judged_api(&ws);
        }
    }
    let refresh = crate::api_refresh::spawn(&ws, &pending);
    let elapsed = started.elapsed();
    // --strict: any component with issues or warnings fails; --fail-on-error: only snap/tag blockers (legacy)
    let fail = (strict
        && report
            .components
            .iter()
            .any(|s| !s.issue_list().is_empty() || !s.warnings.is_empty()))
        || (fail_on_error && report.components.iter().any(|s| !s.issue_list().is_empty()));
    // a manifest-mode workspace (a plain package-manager or Cargo repo): its units, not Bit's workflow
    let units = if ws.is_manifest_mode() && !classic {
        Some(bit_core::units::units(&ws, &report)?)
    } else {
        None
    };
    let elapsed = if units.is_some() {
        started.elapsed()
    } else {
        elapsed
    };
    if !as_json && !classic {
        let st = crate::pretty::Style::detect();
        if let Some(view) = &units {
            print!(
                "{}",
                crate::units_view::render(&report, view, &name, elapsed, &opts, &st)
            );
            return exit_for_issues(fail);
        }
        let unchecked = crate::pretty::Unchecked {
            ids: &pending,
            refresh: refresh.as_ref(),
            judging: false,
        };
        let text = crate::pretty::render_unchecked(&report, &name, elapsed, &opts, &st, &unchecked);
        #[cfg(windows)]
        if let Some((before, judging)) = shown {
            print!("{}", redraw(&before, &text, &report, &judging, &st));
            return exit_for_issues(fail);
        }
        print!("{text}");
        return exit_for_issues(fail);
    }
    let c = &report.components;
    let lane = report.lane.as_ref().map(|l| l.to_string());

    let ids = |f: &dyn Fn(&ComponentStatus) -> bool| -> Vec<String> {
        c.iter()
            .filter(|s| f(s))
            .map(|s| s.id.to_string())
            .collect()
    };
    // ids without versions, as legacy prints every status --json field (toStringWithoutVersion)
    let with_ver = |s: &ComponentStatus| s.id.to_string();
    // snaps as legacy's divergeData serializes them (Ref objects)
    let refs = |snaps: &[String]| {
        snaps
            .iter()
            .map(|h| json!({ "hash": h }))
            .collect::<Vec<_>>()
    };
    if as_json {
        let out = json!({
            "newComponents": ids(&|s| s.is_new && !s.is_invalid()),
            "modifiedComponents": c.iter().filter(|s| s.is_modified()).map(with_ver).collect::<Vec<_>>(),
            "changedComponents": c.iter().filter(|s| s.has_own_changes()).map(with_ver).collect::<Vec<_>>(),
            "dependencyUpdateComponents": c.iter().filter(|s| s.is_dependency_update_only()).map(with_ver).collect::<Vec<_>>(),
            "stagedComponents": report.staged.iter().map(|s| json!({"id": s.id.to_string(), "versions": s.versions})).collect::<Vec<_>>(),
            "unavailableOnMain": ids(&|s| s.unavailable_on_main),
            "componentsWithIssues": c.iter().filter(|s| !s.issue_list().is_empty() || !s.warnings.is_empty()).map(|s| json!({
                "id": with_ver(s),
                "issues": s.issue_list().into_iter().map(|(t, d)| {
                    // legacy's shape for relative imports: { file: [{ importSource, componentId, relativePath }] }
                    let data = if t == "RelativeComponentsAuthored" && !s.issues.relative_imports.is_empty() {
                        json!(s.issues.relative_imports.iter().map(|(f, list)| (f.clone(), json!(list.iter().map(|(spec, c)| json!({ "importSource": spec, "componentId": c, "relativePath": spec })).collect::<Vec<_>>()))).collect::<serde_json::Map<String, serde_json::Value>>())
                    } else if t == "MissingPackagesDependenciesOnFs" {
                        json!(missing_packages_by_file(&s.issues))
                    } else {
                        json!(d)
                    };
                    issue_json(t, data, true)
                })
                    .chain(s.warnings.iter().map(|t| {
                        // (legacy: ImportFromDirectory's data is file -> imports; the link/dist warnings' is `true`)
                        let data = if *t == "ImportFromDirectory" { json!(s.issues.import_from_directory) } else { json!(true) };
                        issue_json(t, data, false)
                    }))
                    .collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "importPendingComponents": ids(&|s| s.import_pending),
            "autoTagPendingComponents": ids(&|s| s.auto_tag_pending),
            "invalidComponents": c.iter().filter(|s| s.is_invalid()).map(|s| json!({"id": with_ver(s), "error": {"name": s.invalid_error_name(), "message": invalid_label(s)}})).collect::<Vec<_>>(),
            "locallySoftRemoved": ids(&|s| s.locally_removed && s.pending_delete),
            "remotelySoftRemoved": ids(&|s| s.remotely_removed),
            "outdatedComponents": c.iter().filter_map(|s| s.outdated_to.as_ref().map(|h| json!({"id": with_ver(s), "headVersion": h, "latestVersion": s.outdated_latest_tag}))).collect::<Vec<_>>(),
            "mergePendingComponents": c.iter().filter_map(|s| s.merge_pending.map(|(a, b)| json!({"id": s.id.to_string(), "divergeData": {"snapsOnSourceOnly": a, "snapsOnTargetOnly": b}}))).collect::<Vec<_>>(),
            "componentsDuringMergeState": report.during_merge.iter().map(|i| i.to_string()).collect::<Vec<_>>(),
            "softTaggedComponents": ids(&|s| s.soft_tagged),
            "snappedComponents": c.iter().filter_map(|s| s.snapped_head.as_ref().map(|h| format!("{}@{h}", s.id))).collect::<Vec<_>>(),
            "localOnly": ids(&|s| s.local_only),
            // legacy: on main, the default lane id `<local scope name>/main` (consumer.getDefaultLaneId)
            "currentLaneId": lane.clone().unwrap_or_else(|| default_lane_id(&ws)),
            "pendingUpdateDependents": report.pending_update_dependents.iter().map(|i| i.to_string()).collect::<Vec<_>>(),
            "pendingUpdatesFromMain": report.updates_from_main.iter().flatten().map(|u| json!({"id": u.id.to_string(), "divergeData": {"snapsOnSourceOnly": refs(&u.lane_snaps), "snapsOnTargetOnly": refs(&u.main_snaps), "commonSnapBeforeDiverge": u.common, "err": u.error.as_ref().map(|e| json!({"name": if e == bit_core::lane_merge::NO_COMMON_SNAP { e.as_str() } else { "Error" }, "message": e}))}})).collect::<Vec<_>>(),
            "updatesFromForked": forked_updates.iter().flatten().map(|u| json!({"id": u.id.to_string(), "divergeData": {"snapsOnSourceOnly": refs(&u.lane_snaps), "snapsOnTargetOnly": refs(&u.main_snaps), "commonSnapBeforeDiverge": u.common, "err": u.error.as_ref().map(|e| json!({"name": if e == bit_core::lane_merge::NO_COMMON_SNAP { e.as_str() } else { "Error" }, "message": e}))}})).collect::<Vec<_>>(),
            // legacy's workspace issues: workspace.jsonc config-merge conflicts and aspects that failed to load (as
            // messages); bitx has neither (no config-merge file for the workspace, no aspect loading)
            "workspaceIssues": Vec::<String>::new(),
            "circularDependencies": report.circular.iter().map(|cy| cy.iter().map(|i| i.to_string()).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "allowedCycles": report.allowed_cycles.iter().map(|cy| cy.iter().map(|i| i.to_string()).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "modifiedDetails": c.iter().filter(|s| s.is_modified()).map(|s| {
                let mut d = json!({"id": s.id.to_string(), "files": s.file_changes.iter().map(change_str).collect::<Vec<_>>(), "reasons": s.modified_reasons});
                // the API change: its bump and each change with its verdict
                if let Some(api) = report.api.as_ref().and_then(|a| a.get(&s.id)) {
                    d["api"] = json!({ "bump": bit_core::api::bump(api), "changes": api });
                    // (typesChecked false: syntax's verdicts, TypeScript yet to judge them - they may change; not on
                    // Windows yet, where status judges them itself, as before)
                    if crate::api_refresh::SUPPORTED {
                        d["api"]["typesChecked"] = json!(!pending.contains(&s.id));
                    }
                }
                d
            }).collect::<Vec<_>>(),
        });
        let mut out = out;
        if let Some(e) = &report.api_error {
            out["apiError"] = json!(e);
        }
        // manifest mode: each unit, as the units view lists it
        if let Some(view) = &units {
            out["units"] = crate::units_view::units_json(view);
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return exit_for_issues(fail);
    }

    // text output, following legacy status-formatter.ts
    let bold = |t: &str| format!("\x1b[1m{t}\x1b[0m");
    let dim = |t: &str| format!("\x1b[2m{t}\x1b[0m");
    let yellow = |t: &str| format!("\x1b[33m{t}\x1b[0m");
    let red = |t: &str| format!("\x1b[31m{t}\x1b[0m");
    let cyan = |t: &str| format!("\x1b[36m{t}\x1b[0m");
    let bullet = dim("›");
    let warn = yellow("⚠");
    let err = red("✖");
    let item = |sym: &str, text: String| format!("   {sym} {text}");
    let has_issues = |s: &ComponentStatus| !s.issue_list().is_empty();
    let row = |s: &ComponentStatus| -> String {
        let has_warnings = !s.warnings.is_empty();
        let sym = if has_issues(s) {
            err.clone()
        } else if has_warnings {
            warn.clone()
        } else {
            bullet.clone()
        };
        let mut t = cyan(&s.id.to_string());
        if has_issues(s) {
            t.push_str(&red(" ... issues found"));
        } else if has_warnings {
            t.push_str(&yellow(" ... warnings found"));
        } else if s.soft_tagged {
            t.push_str(&format!(" \x1b[32m(soft-tagged)\x1b[0m"));
        }
        item(&sym, t)
    };
    let section = |title: &str, desc: &[&str], items: Vec<String>| -> Option<String> {
        if items.is_empty() {
            return None;
        }
        let desc: Vec<String> = desc.iter().map(|d| dim(&format!("  {d}"))).collect();
        let mut out = bold(&format!("{title} ({})", items.len()));
        if !desc.is_empty() {
            out.push('\n');
            out.push_str(&desc.join("\n"));
        }
        out.push('\n');
        out.push_str(&items.join("\n"));
        Some(out)
    };
    // collapse long dependent lists by scope unless --expand
    let collapse = |title: &str, desc: &str, list: Vec<&ComponentId>| -> Option<String> {
        if list.is_empty() {
            return None;
        }
        if expand {
            return section(
                title,
                &[desc],
                list.iter()
                    .map(|i| item(&bullet, cyan(&i.to_string())))
                    .collect(),
            );
        }
        let mut by_scope: Vec<(String, usize)> = Vec::new();
        for i in &list {
            match by_scope.iter_mut().find(|(s, _)| *s == i.scope) {
                Some((_, n)) => *n += 1,
                None => by_scope.push((i.scope.clone(), 1)),
            }
        }
        by_scope.sort_by(|a, b| b.1.cmp(&a.1));
        let mut line: Vec<String> = by_scope
            .iter()
            .take(4)
            .map(|(s, n)| format!("{s} ({n})"))
            .collect();
        if by_scope.len() > 4 {
            line.push(format!("+ {} more scopes", by_scope.len() - 4));
        }
        Some(format!(
            "{}\n{}\n   {}  {}",
            bold(&format!("{title} ({})", list.len())),
            dim(&format!("  {desc}")),
            line.join(" · "),
            dim("— use --expand to list")
        ))
    };

    let mut sections: Vec<String> = Vec::new();
    let import_pending = c.iter().filter(|s| s.import_pending).count();
    let mut out_prefix = String::new();
    if import_pending > 0 {
        out_prefix = yellow("your workspace has outdated objects. please use \"bit import\" to pull the latest objects from the remote scope.\n");
    }
    sections.extend(section(
        "pending updates",
        &[
            "(use \"bit checkout head\" to merge changes)",
            "(use \"bit diff [component_id] [new_version]\" to compare changes)",
            "(use \"bit log [component_id]\" to list all available versions)",
        ],
        c.iter()
            .filter_map(|s| {
                s.outdated_to.as_ref().map(|h| {
                    let latest = match &s.outdated_latest_tag {
                        Some(l) if l != h => format!(" latest: {l}"),
                        _ => String::new(),
                    };
                    item(
                        &warn,
                        format!(
                            "{} current: {} head: {h}{latest}",
                            cyan(&s.id.to_string()),
                            s.version
                        ),
                    )
                })
            })
            .collect(),
    ));
    sections.extend(section(
        "pending merge",
        &["(use \"bit reset\" to discard local tags/snaps, and bit checkout head to re-merge with the remote.", "alternatively, to keep local tags/snaps history, use \"bit merge [component-id]\")"],
        c.iter().filter_map(|s| s.merge_pending.map(|(a, b)| item(&warn, format!("{} local and remote have diverged and have {a} and {b} uncommon snaps respectively", cyan(&s.id.to_string()))))).collect(),
    ));
    sections.extend(section(
        "pending updates from main",
        &["(use \"bit lane merge main\" to merge the changes)"],
        report
            .updates_from_main
            .iter()
            .flatten()
            .map(|u| {
                let msg = match &u.error {
                    Some(e) => e.clone(),
                    None => format!("main is ahead by {} snaps", u.main_ahead),
                };
                item(&warn, format!("{} {msg}", cyan(&u.id.to_string())))
            })
            .collect(),
    ));
    sections.extend(section(
        "components in merge state",
        &["(use \"bit snap/tag [--unmerged]\" to complete the merge process.", "to cancel the merge operation, use either \"bit lane merge-abort\" (for prior \"bit lane merge\" command)", "or use \"bit merge [component-id] --abort\" (for prior \"bit merge\" command)"],
        report.during_merge.iter().map(|i| item(&warn, cyan(&i.to_string()))).collect(),
    ));
    sections.extend(section(
        "local-only components",
        &["(these components are excluded from tag/snap/export commands)"],
        c.iter()
            .filter(|s| s.local_only)
            .map(|s| item(&bullet, cyan(&s.id.to_string())))
            .collect(),
    ));
    let mut new_rows: Vec<&ComponentStatus> =
        c.iter().filter(|s| s.is_new && !s.is_invalid()).collect();
    new_rows.sort_by_key(|s| has_issues(s));
    sections.extend(section(
        "new components",
        &["(use \"bit snap/tag\" to lock a version with all your changes)"],
        new_rows.into_iter().map(row).collect(),
    ));
    sections.extend(section(
        "modified components",
        &["(use \"bit diff\" to compare changes)"],
        c.iter()
            .filter(|s| s.is_modified())
            .map(|s| {
                let mut r = row(s);
                if verbose {
                    for f in &s.file_changes {
                        r.push_str(&format!("\n       {}", change_str(f)));
                    }
                    for reason in &s.modified_reasons {
                        r.push_str(&format!("\n       {reason}"));
                    }
                }
                r
            })
            .collect(),
    ));
    sections.extend(section(
        "snapped components (tag pending)",
        &["(use \"bit tag\" or \"bit tag --snapped\" to lock a semver version)"],
        c.iter()
            .filter(|s| s.snapped_head.is_some())
            .map(row)
            .collect(),
    ));
    sections.extend(section(
        "staged components",
        &["(use \"bit export\" to push these component versions to the remote scope)"],
        report
            .staged
            .iter()
            .map(|s| {
                let versions = if verbose || s.versions.len() <= 3 {
                    s.versions.join(", ")
                } else {
                    let tags: Vec<&String> = s
                        .versions
                        .iter()
                        .filter(|v| !bit_core::hash::is_hash(v))
                        .collect();
                    let snaps = s.versions.len() - tags.len();
                    let mut parts: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
                    if snaps > 0 {
                        parts.push(format!("{snaps} snap(s)"));
                    }
                    parts.join(", ")
                };
                item(
                    &bullet,
                    format!("{} - versions: {versions}", cyan(&s.id.to_string())),
                )
            })
            .collect(),
    ));
    sections.extend(collapse(
        "pending update-dependents",
        "(use \"bit export\" to push these updates to the remote scope)",
        report.pending_update_dependents.iter().collect(),
    ));
    sections.extend(section(
        "soft-tagged components",
        &["(use \"bit tag --persist\" to complete the tag)"],
        c.iter()
            .filter(|s| s.soft_tagged)
            .map(|s| item(&bullet, cyan(&s.id.to_string())))
            .collect(),
    ));
    sections.extend(section(
        "components unavailable on main",
        &["(use \"bit checkout reset <id>\" to remove them from the workspace)"],
        c.iter()
            .filter(|s| s.unavailable_on_main)
            .map(|s| item(&warn, cyan(&s.id.to_string())))
            .collect(),
    ));
    sections.extend(collapse(
        "components pending auto-tag",
        "(these will be auto-tagged when their modified dependencies are tagged)",
        c.iter()
            .filter(|s| s.auto_tag_pending)
            .map(|s| &s.id)
            .collect(),
    ));
    let mut issue_rows: Vec<String> = Vec::new();
    for s in c
        .iter()
        .filter(|s| has_issues(s) || (warnings && !s.warnings.is_empty()))
    {
        let mut r = if has_issues(s) {
            item(
                &err,
                format!("{}{}", cyan(&s.id.to_string()), red(" ... issues found")),
            )
        } else {
            item(
                &warn,
                format!(
                    "{}{}",
                    cyan(&s.id.to_string()),
                    yellow(" ... warnings found")
                ),
            )
        };
        if warnings {
            for w in &s.warnings {
                let (desc, solution) = issue_text(w);
                r.push_str(&yellow(&format!("\n       {desc}  ({solution})")));
            }
        }
        for (t, details) in s.issue_list() {
            let (desc, solution) = issue_text(t);
            if details.is_empty() {
                r.push_str(&yellow(&format!("\n       {desc}  ({solution})")));
            } else {
                r.push_str(&yellow(&format!("\n       {desc}  ({solution}): ")));
                for d in details {
                    r.push_str(&format!("\n          {d}"));
                }
            }
        }
        issue_rows.push(r);
    }
    if !report.circular.is_empty() {
        for cy in &report.circular {
            issue_rows.push(item(
                &err,
                format!(
                    "circular dependencies: {}",
                    cy.iter()
                        .map(|i| i.to_string())
                        .collect::<Vec<_>>()
                        .join(" -> ")
                ),
            ));
        }
    }
    sections.extend(section(
        "components with issues",
        &["(fix the issues according to the suggested solution)"],
        issue_rows,
    ));
    sections.extend(section(
        "invalid components",
        &["these components failed to load"],
        c.iter()
            .filter(|s| s.is_invalid())
            .map(|s| {
                item(
                    &warn,
                    format!("{} ... {}", cyan(&s.id.to_string()), invalid_label(s)),
                )
            })
            .collect(),
    ));
    sections.extend(section(
        "soft-removed components locally",
        &[
            "(use \"bit snap/tag\" to persist the soft-removed components)",
            "(use \"bit recover\" to undo the soft-remove)",
        ],
        c.iter()
            .filter(|s| s.locally_removed && s.pending_delete)
            .map(|s| item(&bullet, cyan(&s.id.to_string())))
            .collect(),
    ));
    sections.extend(section(
        "components deleted on the remote",
        &[
            "(use \"bit remove\" to remove them from the workspace)",
            "(use \"bit recover\" to undo the soft-remove)",
        ],
        c.iter()
            .filter(|s| s.remotely_removed)
            .map(|s| item(&warn, cyan(&s.id.to_string())))
            .collect(),
    ));

    let hidden_warnings = !warnings && c.iter().any(|s| !s.warnings.is_empty());
    let shown_issues =
        c.iter().any(|s| has_issues(s)) || (warnings && c.iter().any(|s| !s.warnings.is_empty()));
    let mut out = out_prefix;
    if sections.is_empty() {
        out.push_str(&format!("\x1b[32m✔\x1b[0m {}", yellow("nothing to tag or export (use \"bit create <template> <component>\" to generate a new component)")));
    } else {
        out.push_str(&sections.join("\n\n"));
    }
    if hidden_warnings {
        out.push_str(&format!(
            "\n\n{}",
            yellow("to view the warnings, use --warnings flag.")
        ));
    }
    if shown_issues {
        out.push_str(&format!("\n\n{}", yellow("learn more about Bit components: https://bit.dev/reference/components/component-anatomy")));
    }
    if let Some(l) = lane {
        out.push_str(&format!("\n\ncurrent lane {}", bold(&l)));
    }
    println!("{out}");
    exit_for_issues(fail)
}

pub(crate) use bit_core::status::{issue_text, legacy_issue_text};

fn invalid_label(s: &ComponentStatus) -> &'static str {
    if s.missing_dir {
        "component files were deleted (use \"bit remove [component_id]\") or moved (use \"bit move <old-dir> <new-dir>\"). to restore use \"bit checkout reset [component_id]\""
    } else if s.import_pending {
        "component objects are missing from the scope (use \"bit import [component_id] --objects\" to get them back)"
    } else if s.ignored_dir {
        "component files or directory were ignored (probably by .gitignore)"
    } else {
        "main-file was removed (use \"bit add\" with \"--main\" and \"--id\" flags to add a main file)"
    }
}

/// An issue in status --json, in legacy's shape (IssuesList.toObjectIncludeDataAsString): type, description, solution,
/// isTagBlocker, data, dataAsString. Bit Cloud's WorkspaceStatus decides whether the workspace can be tagged by
/// `issue.isTagBlocker` (canTag, listBlockingIssues), so the flag must be there under legacy's name.
fn issue_json(t: &str, data: serde_json::Value, blocker: bool) -> serde_json::Value {
    let (description, solution) = legacy_issue_text(t).unwrap_or_else(|| issue_text(t));
    json!({ "type": t, "description": description, "solution": solution, "isTagBlocker": blocker, "data": data, "dataAsString": issue_data_string(t, &data) })
}

/// Legacy's dataAsString: each issue's dataToString, `ISSUE_FORMAT_SPACE` (10 spaces) indented.
fn issue_data_string(t: &str, data: &serde_json::Value) -> String {
    const SPACE: &str = "          ";
    let join = |v: &serde_json::Value| match v {
        serde_json::Value::Array(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| x.to_string())
            })
            .collect::<Vec<_>>()
            .join(", "),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    match (t, data) {
        ("MissingPackagesDependenciesOnFs", serde_json::Value::Array(files)) => files
            .iter()
            .map(|f| {
                format!(
                    "{SPACE}{} -> {}",
                    f["filePath"].as_str().unwrap_or_default(),
                    join(&f["missingPackages"])
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        (
            "MissingManuallyConfiguredPackages"
            | "MultipleEnvs"
            | "RemovedDependencies"
            | "DeprecatedDependencies"
            | "PinnedDependencies"
            | "DuplicateComponentAndPackage"
            | "NonLoadedEnv"
            | "RemovedEnv",
            d,
        ) => {
            format!("{SPACE}{}", join(d))
        }
        // (bitx keeps these lists as `file -> imports` lines already)
        (_, serde_json::Value::Array(lines)) => lines
            .iter()
            .map(|l| format!("{SPACE}{}", join(l)))
            .collect::<Vec<_>>()
            .join("\n"),
        // legacy's default: each key of the data object, `key -> value`
        (_, serde_json::Value::Object(m)) => m
            .iter()
            .map(|(k, v)| format!("{SPACE}{k} -> {}", join(v)))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A component's history as `log` reads it: its versions newest first by date.
pub(crate) struct LogData {
    pub model: ModelComponent,
    pub repo: Repository,
    pub versions: Vec<Version>,
}

/// `one_line`: legacy's `log --one-line` (hash, tag, username, date, message in aligned columns). With it or
/// `parents`, hashes are cut to 9 characters and messages to their first line unless `full_hash` / `full_message`.
pub fn log(
    id: &str,
    limit: Option<usize>,
    json_out: bool,
    parents: bool,
    one_line: bool,
    full_hash: bool,
    full_message: bool,
) -> Result<()> {
    let ws = workspace()?;
    let Some(d) = log_data(&ws, id)? else {
        // a new component: no history (legacy's log is empty)
        if json_out {
            println!("[]");
        }
        return Ok(());
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&log_entries(&ws, id, &d, limit))?
        );
        return Ok(());
    }
    let (model, out) = (&d.model, &d.versions);
    let short = |h: &str| {
        if full_hash {
            h.to_string()
        } else {
            h.chars().take(9).collect::<String>()
        }
    };
    let message = |v: &Version| {
        if full_message {
            v.message().to_string()
        } else {
            v.message().lines().next().unwrap_or("").to_string()
        }
    };
    // --parents: a line per version, short hashes and the first line of the message (legacy stringifyLogInfoOneLine)
    if parents {
        for v in out.iter().take(limit.unwrap_or(usize::MAX)) {
            let ps: Vec<String> = v.parents().iter().map(|p| short(p)).collect();
            let ps = if ps.is_empty() {
                "<N/A>".to_string()
            } else {
                format!("Parent(s): {}", ps.join(", "))
            };
            let date = v.date_ms().map(fmt_date).unwrap_or_default();
            println!(
                "\x1b[33m{}\x1b[0m {} {date} {}, {ps}",
                short(&v.hash),
                v.author(),
                message(v)
            );
        }
        return Ok(());
    }
    // --one-line: legacy's borderless table, a column each, padded to its widest cell and joined by a space
    if one_line {
        let rows: Vec<[String; 5]> = out
            .iter()
            .take(limit.unwrap_or(usize::MAX))
            .map(|v| {
                let username = v.value["log"]["username"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                [
                    short(&v.hash),
                    model.tag_of(&v.hash).unwrap_or_default(),
                    username,
                    v.date_ms().map(fmt_date).unwrap_or_default(),
                    message(v),
                ]
            })
            .collect();
        let widths: Vec<usize> = (0..5)
            .map(|i| {
                rows.iter()
                    .map(|r| r[i].lines().map(|l| l.chars().count()).max().unwrap_or(0))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        for r in &rows {
            let line: Vec<String> = r
                .iter()
                .zip(&widths)
                .map(|(c, w)| format!("{c:<w$}"))
                .collect();
            println!("{}", line.join(" ").trim_end());
        }
        return Ok(());
    }
    for v in out.iter().take(limit.unwrap_or(usize::MAX)) {
        let tag = model.tag_of(&v.hash);
        match tag {
            Some(t) => println!("\x1b[33mtag {t}\x1b[0m ({})", v.hash),
            None => println!("\x1b[33msnap {}\x1b[0m", v.hash),
        }
        if !v.author().is_empty() {
            println!("author: {}", v.author());
        }
        if let Some(ms) = v.date_ms() {
            println!("date:   {}", fmt_date(ms));
        }
        if !v.message().is_empty() {
            println!("\n    {}\n", v.message());
        } else {
            println!();
        }
    }
    Ok(())
}

/// `log --remote` (legacy's `bit log <id> --remote`): the history the component's scope has, asked of the scope -
/// its `scope { getLogs(id) }`, or a scope directory read directly. As legacy prints it: the entries as the scope
/// returns them (the date in epoch ms, the hash and message whole), newest first; `--json` oldest first.
pub fn log_remote(
    id: &str,
    limit: Option<usize>,
    json_out: bool,
    parents: bool,
    one_line: bool,
    full_hash: bool,
    full_message: bool,
) -> Result<()> {
    let ws = workspace().ok();
    let cid = ws
        .as_ref()
        .and_then(|w| w.bitmap().ok())
        .and_then(|b| b.find(id).map(|e| e.id()))
        .filter(|c| !c.scope.is_empty())
        .unwrap_or_else(|| bit_core::models::ComponentId::parse_scoped(id).0);
    if cid.scope.is_empty() {
        anyhow::bail!("{id}: log --remote needs the component's scope (scope/name)");
    }
    let mut logs = remote_logs(&bit_core::remote::Remote::new(), &cid)?;
    if logs.is_empty() {
        anyhow::bail!("no history on {} for {cid}", cid.scope);
    }
    if let Some(n) = limit {
        // (the newest n)
        logs.drain(..logs.len().saturating_sub(n));
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&logs)?);
        return Ok(());
    }
    let st = crate::pretty::Style::detect();
    let text = |e: &serde_json::Value, k: &str| {
        e[k].as_str()
            .map(String::from)
            .or_else(|| e[k].as_i64().map(|n| n.to_string()))
            .unwrap_or_default()
    };
    // --one-line / --parents: the hash cut to 9 characters and the message to its first line, unless --full-hash /
    // --full-message (as the local log; the default view shows both whole)
    let hash = |e: &serde_json::Value| {
        if full_hash {
            text(e, "hash")
        } else {
            text(e, "hash").chars().take(9).collect()
        }
    };
    let message = |e: &serde_json::Value| {
        if full_message {
            text(e, "message")
        } else {
            text(e, "message").lines().next().unwrap_or("").to_string()
        }
    };
    if parents {
        for e in logs.iter().rev() {
            println!(
                "{} {} {} {}, <N/A>",
                st.yellow(&hash(e)),
                text(e, "username"),
                text(e, "date"),
                message(e)
            );
        }
        return Ok(());
    }
    if one_line {
        let rows: Vec<[String; 5]> = logs
            .iter()
            .rev()
            .map(|e| {
                [
                    hash(e),
                    text(e, "tag"),
                    text(e, "username"),
                    text(e, "date"),
                    message(e),
                ]
            })
            .collect();
        let widths: Vec<usize> = (0..5)
            .map(|i| {
                rows.iter()
                    .map(|r| r[i].lines().map(|l| l.chars().count()).max().unwrap_or(0))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        for r in &rows {
            let line: Vec<String> = r
                .iter()
                .zip(&widths)
                .map(|(c, w)| format!("{c:<w$}"))
                .collect();
            println!("{}", line.join(" ").trim_end());
        }
        return Ok(());
    }
    let painted: Vec<String> = logs
        .iter()
        .rev()
        .map(|e| {
            paint_remote_log(
                &st,
                &text(e, "tag"),
                &text(e, "hash"),
                &text(e, "username"),
                &text(e, "email"),
                &text(e, "date"),
                &text(e, "message"),
            )
        })
        .collect();
    println!("{}", painted.join("\n"));
    Ok(())
}

/// Legacy's paintLog for one entry of a remote log: the title, then the author, the date and the message as given.
fn paint_remote_log(
    st: &crate::pretty::Style,
    tag: &str,
    hash: &str,
    username: &str,
    email: &str,
    date: &str,
    message: &str,
) -> String {
    let title = if tag.is_empty() {
        format!("snap {hash}")
    } else {
        format!("tag {tag} ({hash})")
    };
    let author = match (email.is_empty(), username.is_empty()) {
        (false, false) => format!("author: {username} <{email}>\n"),
        (false, true) => format!("author: <{email}>\n"),
        (true, false) => format!("author: {username}\n"),
        (true, true) => String::new(),
    };
    let date = if date.is_empty() {
        String::new()
    } else {
        format!("date: {date}\n")
    };
    let message = if message.is_empty() {
        String::new()
    } else {
        format!("\n      {message}\n")
    };
    format!("{}\n{author}{date}{message}", st.yellow(&title))
}

/// A component's log as its scope has it, oldest first: { message, username, email, date (epoch ms), hash, tag }.
fn remote_logs(
    remote: &bit_core::remote::Remote,
    cid: &bit_core::models::ComponentId,
) -> Result<Vec<serde_json::Value>> {
    if let Some(dir) = remote.file_remote_dir(&cid.scope) {
        let repo = Repository::open(&dir)?;
        let Some(model) = ModelComponent::load(&repo, cid)? else {
            return Ok(Vec::new());
        };
        let mut versions = Vec::new();
        let mut seen = HashSet::new();
        let mut frontier: Vec<String> = model.head().into_iter().collect();
        while let Some(h) = frontier.pop() {
            if !seen.insert(h.clone()) {
                continue;
            }
            let Some(v) = Version::load(&repo, &h)? else {
                continue;
            };
            frontier.extend(v.parents());
            versions.push(v);
        }
        versions.sort_by_key(|v| v.date_ms().unwrap_or(0));
        return Ok(versions
            .iter()
            .map(|v| {
                let log = &v.value["log"];
                json!({
                    "message": v.message(),
                    "username": log["username"].as_str(),
                    "email": log["email"].as_str(),
                    "date": v.date_ms().map(|d| d.to_string()),
                    "hash": v.hash,
                    "tag": model.tag_of(&v.hash),
                })
            })
            .collect());
    }
    let data = remote.graphql(&cid.scope, "query getLogs($id: String!) { scope { getLogs(id: $id) { message username email date hash tag } } }", json!({ "id": cid.to_string() }), "read")?;
    Ok(data["scope"]["getLogs"]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

/// The versions `log` lists for `id` (None: a new component, no history yet). On a lane, the lane's head (its
/// snaps, then main's history below them); history the local scope lacks is fetched first.
pub(crate) fn log_data(ws: &Workspace, id: &str) -> Result<Option<LogData>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let cid = bitmap
        .find(id)
        .map(|e| e.id())
        .unwrap_or_else(|| bit_core::models::ComponentId::parse(id).0);
    // not in the workspace (deleted from it, say): the local scope's component by that name or full id (a dotless
    // scope parses as part of the name)
    let cid = match ModelComponent::load(&repo, &cid)? {
        Some(_) => cid,
        None => {
            let by_full = cid
                .name
                .split_once('/')
                .map(|(s, n)| bit_core::models::ComponentId::new(s, n))
                .filter(|c| {
                    cid.scope.is_empty() && ModelComponent::load(&repo, c).ok().flatten().is_some()
                });
            let by_default = ws
                .default_scope()?
                .map(|s| bit_core::models::ComponentId::new(&s, &cid.name))
                .filter(|c| {
                    cid.scope.is_empty() && ModelComponent::load(&repo, c).ok().flatten().is_some()
                });
            let by_index = repo.read_index().ok().and_then(|i| {
                i.find_component(id).map(|c| {
                    bit_core::models::ComponentId::new(
                        c.scope.as_deref().unwrap_or_default(),
                        &c.name,
                    )
                })
            });
            by_full.or(by_default).or(by_index).unwrap_or(cid)
        }
    };
    if bitmap.find(id).is_some_and(|e| e.version().is_empty())
        && ModelComponent::load(&repo, &cid)?.is_none()
    {
        return Ok(None);
    }
    let model = ModelComponent::load(&repo, &cid)?
        .with_context(|| format!("component {cid} not found in the local scope"))?;
    // on a lane, the lane's head (its snaps, then main's history below them)
    let lane_head = bitmap
        .lane_id()
        .and_then(|l| bit_core::heads::LaneId::parse(&l))
        .and_then(|l| bit_core::heads::Lane::load(&repo, &l).ok().flatten())
        .and_then(|l| l.components.get(&cid).cloned());
    // a lane whose object isn't in the scope (new, not exported): the workspace's version is the lane's head
    let on_lane = bitmap.lane_id().is_some();
    let workspace_version = bitmap
        .find(id)
        .map(|e| e.version().to_string())
        .filter(|v| on_lane && !v.is_empty())
        .and_then(|v| {
            if bit_core::hash::is_hash(&v) && repo.has(&v) {
                Some(v)
            } else {
                model.resolve(&v)
            }
        });
    let head = match lane_head.or(workspace_version) {
        Some(h) => h,
        None => model
            .resolve("latest")
            .with_context(|| format!("{cid} has no versions"))?,
    };

    // history the local scope lacks (a fresh import brings the head only; a lean lane scope lacks main's): fetched
    // first, like legacy's log (not for a component that was never exported)
    if !cid.scope.is_empty()
        && model.value["remotes"]
            .as_array()
            .is_some_and(|r| !r.is_empty())
        || lane_id_of(&bitmap).is_some()
    {
        let lane = lane_id_of(&bitmap);
        let _ = bit_core::import::fetch_missing_history(
            &repo,
            &bit_core::remote::Remote::new(),
            &cid,
            &head,
            lane.as_ref(),
        );
    }
    // walk the parents DAG newest-first by date
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut frontier = vec![head];
    while let Some(h) = frontier.pop() {
        if !seen.insert(h.clone()) {
            continue;
        }
        let Some(v) = Version::load(&repo, &h)? else {
            continue;
        };
        frontier.extend(v.parents());
        out.push(v);
    }
    out.sort_by_key(|v| std::cmp::Reverse(v.date_ms().unwrap_or(0)));
    Ok(Some(LogData {
        model,
        repo,
        versions: out,
    }))
}

/// Legacy's `log --json` (ComponentLogMain.getLogs): oldest first, the date in local time, the author as the
/// Version records it, `onLane` for versions outside main's history; `deprecated` and `deleted` as the head
/// component's config says.
pub(crate) fn log_entries(
    ws: &Workspace,
    id: &str,
    d: &LogData,
    limit: Option<usize>,
) -> Vec<serde_json::Value> {
    let (repo, model) = (&d.repo, &d.model);
    let bitmap = ws.bitmap().ok();
    // deprecation as the head component has it (the workspace's unsnapped config first): deprecated, or a tag in
    // its range
    let dep_cfg = bitmap
        .as_ref()
        .and_then(|b| b.find(id))
        .and_then(|e| e.config())
        .and_then(|c| c.get("teambit.component/deprecation").cloned())
        .or_else(|| {
            model
                .head()
                .and_then(|h| Version::load(repo, &h).ok().flatten())
                .and_then(|v| {
                    v.value["extensions"].as_array().and_then(|a| {
                        a.iter()
                            .find(|e| {
                                bit_core::models::ext_id(e).as_deref()
                                    == Some("teambit.component/deprecation")
                            })
                            .map(|e| e["config"].clone())
                    })
                })
        });
    let range = dep_cfg
        .as_ref()
        .and_then(|c| c["range"].as_str())
        .and_then(bit_core::install::range::Range::parse);
    let all_deprecated = dep_cfg.as_ref().is_some_and(|c| c["deprecate"] == true);
    // deleted versions (delete --range / --snaps) as the head records them (legacy collectLogs)
    let rm_cfg = model
        .head()
        .and_then(|h| Version::load(repo, &h).ok().flatten())
        .and_then(|v| {
            v.value["extensions"].as_array().and_then(|a| {
                a.iter()
                    .find(|e| {
                        bit_core::models::ext_id(e).as_deref() == Some("teambit.component/remove")
                    })
                    .map(|e| e["config"].clone())
            })
        });
    let rm_range = rm_cfg
        .as_ref()
        .and_then(|c| c["range"].as_str())
        .and_then(bit_core::install::range::Range::parse);
    let rm_snaps: Vec<String> = rm_cfg
        .as_ref()
        .and_then(|c| c["snaps"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();
    // main's history (legacy getAllVersionsInfo's onLane: what main's head doesn't reach)
    let parents_of: std::collections::HashMap<&str, Vec<String>> = d
        .versions
        .iter()
        .map(|v| (v.hash.as_str(), v.parents()))
        .collect();
    let mut on_main: HashSet<String> = HashSet::new();
    let mut frontier: Vec<String> = model.head().into_iter().collect();
    while let Some(h) = frontier.pop() {
        if on_main.insert(h.clone()) {
            frontier.extend(parents_of.get(h.as_str()).cloned().unwrap_or_default());
        }
    }
    // oldest first (legacy getLogs)
    d.versions
        .iter()
        .take(limit.unwrap_or(usize::MAX))
        .rev()
        .map(|v| {
            let tag = model.tag_of(&v.hash);
            let in_range = tag
                .as_deref()
                .and_then(bit_core::semver::Semver::parse)
                .zip(range.as_ref())
                .is_some_and(|(t, r)| r.satisfies(&t));
            let deleted = match tag.as_deref() {
                Some(t) => bit_core::semver::Semver::parse(t)
                    .zip(rm_range.as_ref())
                    .is_some_and(|(t, r)| r.satisfies(&t)),
                None => rm_snaps.contains(&v.hash),
            };
            let log = &v.value["log"];
            let mut e = json!({
                "message": v.message(),
                "date": v.date_ms().map(bit_core::ripple::format_local_datetime),
                "username": log["username"].as_str().unwrap_or("unknown"),
                "email": log["email"].as_str().unwrap_or("unknown"),
            });
            if let Some(t) = tag {
                e["tag"] = json!(t);
            }
            e["hash"] = json!(v.hash);
            e["parents"] = json!(v.parents());
            e["onLane"] = json!(!on_main.contains(&v.hash));
            e["deleted"] = json!(deleted);
            e["deprecated"] = json!(all_deprecated || in_range);
            e
        })
        .collect()
}

pub(crate) fn fmt_date(ms: i64) -> String {
    // civil-from-days (UTC), avoids pulling in a date crate
    let secs = ms / 1000;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn change_str(f: &FileChange) -> String {
    match f {
        FileChange::Added(p) => format!("+ {p}"),
        FileChange::Removed(p) => format!("- {p}"),
        FileChange::Modified(p) => format!("~ {p}"),
    }
}

pub fn debug_deps(verbose: bool) -> Result<()> {
    use bit_core::deps::detect::{detect, WorkspaceComponents};
    use bit_core::workspace::files::{component_files, WorkspaceIgnore};
    use std::collections::{BTreeMap, BTreeSet};

    let ws = workspace()?;
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let entries: Vec<_> = bitmap
        .entries
        .iter()
        .filter(|e| e.root_dir() != "." && !e.is_new())
        .collect();
    let mut wc = WorkspaceComponents::new(
        bitmap
            .entries
            .iter()
            .map(|e| (e.id(), e.root_dir().to_string())),
    );

    // stored auto-detected deps per component, and custom package names seen anywhere
    let mut stored: Vec<(&bit_core::workspace::BitMapEntry, BTreeSet<String>)> = Vec::new();
    for e in &entries {
        let Some(model) = ModelComponent::load(&repo, &e.id())? else {
            continue;
        };
        let Some(h) = model.resolve(e.version()) else {
            continue;
        };
        let Some(v) = Version::load(&repo, &h)? else {
            continue;
        };
        let mut names = BTreeSet::new();
        for ext in v.value["extensions"].as_array().into_iter().flatten() {
            if bit_core::models::ext_id(ext).as_deref()
                != Some("teambit.dependencies/dependency-resolver")
            {
                continue;
            }
            for d in ext["data"]["dependencies"].as_array().into_iter().flatten() {
                if d["source"].as_str() != Some("auto") {
                    continue;
                }
                if d["__type"] == "component" {
                    let cid = &d["componentId"];
                    let id = bit_core::models::ComponentId::new(
                        cid["scope"].as_str().unwrap_or_default(),
                        cid["name"].as_str().unwrap_or_default(),
                    );
                    if let Some(p) = d["packageName"].as_str() {
                        wc.add_package(p.to_string(), id.clone());
                    }
                    names.insert(format!("component:{id}"));
                } else if let Some(id) = d["id"].as_str() {
                    names.insert(format!("package:{id}"));
                }
            }
        }
        stored.push((e, names));
    }

    let (mut same, mut differ) = (0, 0);
    let mut missing_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut extra_counts: BTreeMap<String, usize> = BTreeMap::new();
    for (e, want) in stored {
        let prefix = format!("{}/", e.root_dir());
        let nested: Vec<String> = bitmap
            .entries
            .iter()
            .map(|x| x.root_dir().to_string())
            .filter(|d| d.starts_with(&prefix))
            .collect();
        let files = component_files(&ignore, e.root_dir(), &nested)?;
        let det = detect(&ws.root, e.root_dir(), &e.id(), &files, &wc)?;
        let got: BTreeSet<String> = det
            .components
            .iter()
            .map(|c| format!("component:{c}"))
            .chain(det.packages.iter().map(|p| format!("package:{p}")))
            .collect();
        if got == want {
            same += 1;
            continue;
        }
        differ += 1;
        let missing: Vec<_> = want.difference(&got).collect();
        let extra: Vec<_> = got.difference(&want).collect();
        for m in &missing {
            *missing_counts.entry((*m).clone()).or_default() += 1;
        }
        for x in &extra {
            *extra_counts.entry((*x).clone()).or_default() += 1;
        }
        if verbose {
            println!("{}", e.id());
            for m in missing {
                println!("    stored, not detected: {m}");
            }
            for x in extra {
                println!("    detected, not stored: {x}");
            }
        }
    }
    println!("components: {} identical, {} differ", same, differ);
    let top = |m: &BTreeMap<String, usize>| {
        let mut v: Vec<_> = m.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        v.into_iter()
            .take(12)
            .map(|(k, n)| format!("{n:>4}  {k}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    if !missing_counts.is_empty() {
        println!(
            "most common stored-but-not-detected:\n{}",
            top(&missing_counts)
        );
    }
    if !extra_counts.is_empty() {
        println!(
            "most common detected-but-not-stored:\n{}",
            top(&extra_counts)
        );
    }
    Ok(())
}

pub fn debug_component(id: &str) -> Result<()> {
    use bit_core::fs_version::{from_filesystem, Comparable, WorkspaceContext};
    use bit_core::workspace::files::{component_files, file_hash, WorkspaceIgnore};

    let ws = workspace()?;
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let entry = bitmap
        .find(id)
        .with_context(|| format!("{id} is not in .bitmap"))?;
    let model = ModelComponent::load(&repo, &entry.id())?.context("no model component")?;
    let hash = model
        .resolve(entry.version())
        .context("version not found")?;
    let version = Version::load(&repo, &hash)?.context("Version object missing")?;
    let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .filter(|d| d.starts_with(&prefix))
        .collect();
    let files = component_files(&ignore, entry.root_dir(), &nested)?;
    let mut hashes = std::collections::BTreeMap::new();
    for f in &files {
        hashes.insert(f.relative_path.clone(), file_hash(&f.abs)?);
    }
    let stored = Comparable::from_version(&version);
    let (fs, issues) = from_filesystem(&ctx, entry, &files, &hashes, &version)?;
    println!(
        "{}@{} ({})  env: {:?}",
        entry.id(),
        entry.version(),
        hash,
        version.env()
    );
    println!("\nimports:");
    for (file, spec, class) in &issues.trace {
        println!("  {file:<40} {spec:<50} {class}");
    }
    println!("\nstored:     {:#?}", stored);
    println!("\nfilesystem: {:#?}", fs);
    println!("\ndifferences:");
    for d in stored.diff(&fs) {
        println!("  {d}");
    }
    let peers: Vec<String> = version.value["peerDependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            format!(
                "{}/{}@{}",
                d["id"]["scope"].as_str().unwrap_or(""),
                d["id"]["name"].as_str().unwrap_or(""),
                d["id"]["version"].as_str().unwrap_or("")
            )
        })
        .collect();
    println!("\nstored component peerDependencies (not hashed): {peers:?}");
    Ok(())
}

/// legacy's MissingPackagesDependenciesOnFs data: per file that imports them (in import order), `{ filePath, isDevFile,
/// missingPackages }`; a missing package no file imports goes with the first file (a `+` policy entry not installed
/// is MissingManuallyConfiguredPackages instead).
fn missing_packages_by_file(issues: &bit_core::fs_version::FsIssues) -> Vec<serde_json::Value> {
    let mut files: Vec<(String, bool, Vec<String>)> = Vec::new();
    let mut placed = std::collections::BTreeSet::new();
    let missing = issues.missing_on_fs();
    for (file, spec, class) in &issues.trace {
        let Some(pkg) = missing
            .iter()
            .find(|p| spec == *p || spec.starts_with(&format!("{p}/")))
        else {
            continue;
        };
        let at = match files.iter().position(|(f, _, _)| f == file) {
            Some(i) => i,
            None => {
                files.push((file.clone(), class.starts_with("dev "), Vec::new()));
                files.len() - 1
            }
        };
        if !files[at].2.contains(pkg) {
            files[at].2.push(pkg.clone());
        }
        placed.insert(pkg.clone());
    }
    let rest: Vec<String> = missing
        .iter()
        .filter(|p| !placed.contains(*p))
        .cloned()
        .collect();
    if !rest.is_empty() {
        match files.first_mut() {
            Some(first) => first.2.extend(rest),
            None => files.push((String::new(), false, rest)),
        }
    }
    files
        .into_iter()
        .map(|(f, dev, pkgs)| json!({ "filePath": f, "isDevFile": dev, "missingPackages": pkgs }))
        .collect()
}

/// `bitx add`: in a .bitmap workspace, directories become components; anywhere else it's `git add`.
pub fn add(
    paths: Vec<String>,
    id: Option<String>,
    main: Option<String>,
    namespace: Option<String>,
    scope: Option<String>,
    env: Option<String>,
    json_out: bool,
    root: bool,
) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let ws = Workspace::find(&cwd)
        .ok()
        .filter(|ws| !ws.is_manifest_mode());
    let Some(ws) = ws else {
        let status = std::process::Command::new("git")
            .arg("add")
            .args(&paths)
            .status()
            .context("running git add")?;
        bit_core::diag::exit(status.code().unwrap_or(1));
    };
    let st = crate::pretty::Style::detect();
    let added = bit_core::add::add(
        &ws,
        &bit_core::add::AddOptions {
            paths,
            cwd,
            id,
            main,
            namespace,
            scope,
            env,
            root,
        },
    )?;
    if json_out {
        let v: Vec<serde_json::Value> = added.iter().map(|a| json!({ "id": a.id, "rootDir": a.root_dir, "mainFile": a.main_file, "files": a.files, "existed": a.existed })).collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    for a in &added {
        let what = if a.existed {
            "tracked again"
        } else {
            "tracking"
        };
        println!(
            " {} {} {}  {}",
            st.green("✓"),
            what,
            st.bold(&a.id),
            st.dim(&format!(
                "{} · {} file{} · main {}",
                a.root_dir,
                a.files.len(),
                if a.files.len() == 1 { "" } else { "s" },
                a.main_file
            ))
        );
    }
    if added.iter().any(|a| !a.existed) {
        println!(
            "   {}",
            st.dim(bit_core::cmds!(
                "next › {BIT} install (links the new components), {BIT} status"
            ))
        );
    }
    warn_about_remote_id_collisions(&ws, &added, &st);
    Ok(())
}

/// Best-effort early warning (legacy warnAboutRemoteIdCollisions): a newly added, never exported component whose id
/// the remote scope already has - an unrelated component the export would clash with. Never fails the add: an
/// unreachable remote is skipped, and a slow one after 5 seconds.
fn warn_about_remote_id_collisions(
    ws: &Workspace,
    added: &[bit_core::add::Added],
    st: &crate::pretty::Style,
) {
    let Ok(bitmap) = ws.bitmap() else { return };
    let mut new_ids: Vec<bit_core::models::ComponentId> = bitmap
        .entries
        .iter()
        .filter(|e| e.scope().is_empty() && added.iter().any(|a| a.id == e.id().to_string()))
        .map(|e| e.id())
        .filter(|id| !id.scope.is_empty())
        .collect();
    // BITX_BIT_CLOUD=off: a check the add can do without - only against the workspace's own remotes (file:// or
    // http:// in scope.json), never bit.cloud
    if bit_core::remote::bit_cloud_off() {
        let remote = bit_core::remote::Remote::new();
        new_ids.retain(|id| {
            id.scope
                .split('/')
                .next()
                .is_some_and(|s| remote.is_configured_remote(s))
        });
    }
    if new_ids.is_empty() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let remote = bit_core::remote::Remote::new();
        let opts = json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true });
        let on_remote: Vec<bit_core::models::ComponentId> = new_ids
            .into_iter()
            .filter(|id| {
                remote
                    .fetch(&id.scope, &[id.object_hash()], opts.clone())
                    .is_ok_and(|f| {
                        f.iter()
                            .any(|o| o.object.kind == bit_core::object::ObjectType::Component)
                    })
            })
            .collect();
        let _ = tx.send(on_remote);
    });
    let Ok(on_remote) = rx.recv_timeout(std::time::Duration::from_secs(5)) else {
        return;
    };
    let Some(example) = on_remote.first() else {
        return;
    };
    let list: Vec<String> = on_remote.iter().map(|id| format!("   - {id}")).collect();
    eprintln!(
        " {} the following newly added component(s) already exist on the remote scope with the same id:\n{}\n   if you meant to work on the existing component, remove your local one and run \"{BIT} import {example}\".\n   if this is a new, unrelated component, rename yours to avoid the clash, e.g. \"{BIT} rename {} <new-name>\" (or \"{BIT} rename {} {} --scope <other-scope>\" to change only the scope).",
        st.yellow("⚠"),
        list.join("\n"),
        example.name,
        example.name,
        example.name
    );
}

/// `bitx move <from> <to>`
pub fn move_component(from: &str, to: &str) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let ws = Workspace::find(&cwd)?;
    let st = crate::pretty::Style::detect();
    for m in bit_core::move_component::move_component(&ws, &cwd, from, to)? {
        println!(
            " {} moved {}  {}",
            st.green("✓"),
            st.bold(&m.id),
            st.dim(&format!("{} → {}", m.from, m.to))
        );
    }
    Ok(())
}

/// `bitx start [pattern]`: the workspace UI.
pub fn start_native(port: Option<u16>, no_browser: bool, skip_compilation: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = crate::pretty::Style::detect();
    // the preview servers the last start warmed load their envs while this compiles and loads the workspace
    bit_core::ui::preview::prewarm(&ws.root);
    // previews load the components' compiled output: whatever changed since the last compile first. Crates and
    // Python projects aside - no preview reads their build, and a `cargo build` of the workspace could take minutes
    // (all of them - no filter - in a workspace without crates: a long id list makes compile's selection slow)
    let bitmap = ws.bitmap()?;
    let (crates, previewed): (Vec<_>, Vec<_>) = bitmap
        .available_on_lane()
        .filter(|e| e.root_dir() != ".")
        .partition(|e| {
            bit_core::toolchain::Toolchain::of(&ws.root, &ws.root.join(e.root_dir())).is_some()
        });
    let only: Vec<String> = if crates.is_empty() {
        Vec::new()
    } else {
        previewed.iter().map(|e| e.id().to_string()).collect()
    };
    // (a progress line until the UI prints: compiling and loading a big workspace take a while)
    let prog = crate::progress_view::Progress::start(bit_core::cmds!("{BIT} start"));
    let mut compile_errors = Vec::new();
    if !skip_compilation && !previewed.is_empty() {
        bit_core::progress::phase(format!("compiling {} components", previewed.len()), 0);
        compile_errors = bit_core::compile::compile(&ws, &only, false)?.errors;
    }
    let mut prog = Some(prog);
    let ready = move || {
        if let Some(p) = prog.take() {
            p.finish();
        }
        for (id, err) in &compile_errors {
            eprintln!(
                " {} {id} failed to compile: {}",
                st.red("✗"),
                err.lines().next().unwrap_or(err)
            );
        }
    };
    bit_core::ui::start(ws, port, ready, |url| {
        if !no_browser {
            crate::account_cmds::open_browser(url);
        }
    })
}

/// The exported lane the workspace is on, if any.
fn lane_id_of(bitmap: &bit_core::workspace::BitMap) -> Option<bit_core::heads::LaneId> {
    bitmap
        .lane
        .as_ref()
        .filter(|l| l["exported"] != false)
        .and_then(|_| bitmap.lane_id())
        .and_then(|l| bit_core::heads::LaneId::parse(&l))
}

/// `status --quick` (legacy's): the new components and those whose files changed, from their files alone - no
/// dependency, config or API check. `--json` is legacy's `{ modified, newComponents }`.
fn quick_status(as_json: bool, classic: bool) -> Result<()> {
    let ws = workspace()?;
    let started = std::time::Instant::now();
    let (modified, new) = bit_core::status::quick_status(&ws)?;
    if as_json {
        let ids = |l: &[ComponentId]| l.iter().map(|i| i.to_string()).collect::<Vec<_>>();
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({ "modified": ids(&modified), "newComponents": ids(&new) })
            )?
        );
        return Ok(());
    }
    let st = crate::pretty::Style::detect();
    if classic {
        // legacy's reportQuick
        let section = |title: &str, ids: &[ComponentId]| -> Option<String> {
            (!ids.is_empty()).then(|| {
                let mut out = st.bold(&format!("{title} ({})", ids.len()));
                for i in ids {
                    out.push_str(&format!("\n   {} {}", st.dim("›"), st.cyan(&i.to_string())));
                }
                out
            })
        };
        let sections: Vec<String> = [
            section("modified components (files only)", &modified),
            section("new components", &new),
        ]
        .into_iter()
        .flatten()
        .collect();
        if sections.is_empty() {
            println!("{} {}", st.green("✔"), st.green("no new or modified components (based on file changes only, use \"bit status\" for full check)"));
        } else {
            println!("{}", sections.join("\n\n"));
        }
        return Ok(());
    }
    let name = ws
        .root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut out = format!(
        " {} {} {}  {}\n",
        st.bold(bit_core::cmds!("{BIT} status --quick")),
        st.dim("·"),
        st.cyan(&name),
        st.dim(&format!("{} ms", started.elapsed().as_millis()))
    );
    if modified.is_empty() && new.is_empty() {
        out.push_str(&format!(
            "\n {} {}\n",
            st.green("✓"),
            st.bold("no new or modified components")
        ));
    }
    for (title, sym, ids) in [
        ("MODIFIED", st.yellow("●"), &modified),
        ("NEW", st.green("+"), &new),
    ] {
        if ids.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "\n {} {}\n",
            st.bold(title),
            st.dim(&ids.len().to_string())
        ));
        for i in ids {
            out.push_str(&format!("   {sym} {i}\n"));
        }
    }
    out.push_str(&format!("\n {}\n", st.dim(bit_core::cmds!("files only: dependency, config and API changes aren't checked · {BIT} status checks everything"))));
    print!("{out}");
    Ok(())
}
