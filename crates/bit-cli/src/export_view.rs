//! `bitx export [patterns]`: the export, its result, and legacy's output options (--json, --verbose,
//! --open-browser, --eject).

use std::time::Instant;

use anyhow::Result;
use bit_core::export::{ExportOptions, ExportReport, Target};
use bit_core::remote::Remote;
use bit_core::workspace::Workspace;
use serde_json::json;

use crate::pretty::Style;

pub struct Flags {
    pub verbose: bool,
    pub json: bool,
    pub open_browser: bool,
    pub eject: bool,
}

pub fn export(opts: &ExportOptions, f: &Flags) -> Result<()> {
    // through the units capability (docs/harmony-2.md): the same bit-core export, under the workspace's write lock
    // (`--check` writes nothing: no lock). Only the dispatch calls this: the lock is taken once - and --eject's
    // eject below runs under it (pkg_view::eject takes none itself)
    let app = crate::cap_cmd::app()?;
    let progress = harmony::Progress::silent();
    let _lock = if opts.check { None } else { Some(app.lock_writes("units.export", &progress)?) };
    let ws_cap = app.get::<bitx_capabilities::units::Workspace>()?;
    let ws = ws_cap.core();
    let units = app.get::<bitx_capabilities::units::Units>()?;
    if opts.check {
        return check(&units, opts);
    }
    let st = Style::detect();
    let started = Instant::now();
    let remote = Remote::new();
    // in CI: the export's output in a group (not with --json: stdout is the document)
    let _group = (!f.json).then(|| bit_core::ci_format::Group::open(bit_core::cmds!("{BIT} export")));
    let prog = (!f.json).then(|| crate::progress_view::Progress::start("export"));
    let r = units.export(input(opts), &progress);
    if let Some(p) = prog {
        p.finish();
    }
    let r = r?.report;
    // like legacy: the exported components' packages in node_modules written again (their scope and version now)
    if !opts.dry_run && !r.nothing_to_export {
        let ids: Vec<String> = r.by_scope.values().flatten().map(|c| c.id.to_string()).collect();
        if let Err(e) = bit_core::install::link(&ws, &ids, None) {
            bit_core::progress::log(&format!("export: linking: {e:#}"));
        }
    }
    let ripple_urls: Vec<String> = r.ripple_jobs.iter().map(|j| bit_core::export::ripple_job_url(r.lane.as_ref(), j)).collect();
    if f.json {
        // --eject's results in the same JSON (one document on stdout, like legacy's ejectResults)
        let ejected = if f.eject && !opts.dry_run && !r.nothing_to_export {
            let ids: Vec<String> = r.by_scope.values().flatten().map(|c| c.id.to_string()).collect();
            let e = bit_core::eject::eject(&ws, &ids.join(","), false, false, false)?;
            if !e.ejected.is_empty() {
                let report = bit_core::install::install(&ws, &remote, false, false, false, false)?;
                crate::remote_cmds::install_warnings_to_stderr(&report);
                if !report.failures.is_empty() {
                    eprintln!("install: {}", report.failures.join("; "));
                }
            }
            Some(json!({ "ejectedComponents": e.ejected.iter().map(|(i, _)| i.to_string()).collect::<Vec<_>>(), "failedComponents": { "modifiedComponents": e.modified.iter().map(|i| i.to_string()).collect::<Vec<_>>(), "stagedComponents": e.staged.iter().map(|i| i.to_string()).collect::<Vec<_>>(), "notExportedComponents": e.not_exported.iter().map(|i| i.to_string()).collect::<Vec<_>>() } }))
        } else {
            None
        };
        print_json(&r, &ripple_urls, ejected)?;
        return Ok(());
    } else {
        print_human(&ws, &st, &r, opts.dry_run, f.verbose, &ripple_urls, started);
    }
    if opts.dry_run || r.nothing_to_export {
        return Ok(());
    }
    // like legacy: the Ripple job in the browser (not in CI)
    if f.open_browser && std::env::var_os("CI").is_none() {
        if let Some(url) = ripple_urls.first() {
            crate::account_cmds::open_browser(url);
        }
    }
    if f.eject {
        let ids: Vec<String> = r.by_scope.values().flatten().map(|c| c.id.to_string()).collect();
        println!();
        crate::pkg_view::eject(&ids.join(","), false, false, false, false)?;
    }
    Ok(())
}

/// `export --check`: the Versions the export would send, validated as bit.cloud validates a Version it stores - no
/// remote contacted, nothing written. `RESULT: ok, N versions checked`, else each failure and an error.
fn check(units: &bitx_capabilities::units::Units, opts: &ExportOptions) -> Result<()> {
    let r = units.export(input(opts), &harmony::Progress::silent())?.report;
    let check = r.version_check.unwrap_or_default();
    if check.invalid.is_empty() {
        println!("RESULT: ok, {} {} checked", check.checked, if check.checked == 1 { "version" } else { "versions" });
        return Ok(());
    }
    println!("{}", check.message("the export would be refused"));
    anyhow::bail!("RESULT: failed, {} of {} versions invalid", check.invalid.len(), check.checked)
}

/// The units capability's input for a terminal's export options (the dispatch sets only these).
fn input(opts: &ExportOptions) -> bitx_capabilities::units::ExportInput {
    bitx_capabilities::units::ExportInput {
        patterns: opts.patterns.clone(),
        dry_run: opts.dry_run,
        all_versions: opts.all_versions,
        head_only: opts.head_only,
        fork_lane_new_scope: opts.fork_lane_new_scope,
        origin_directly: opts.origin_directly,
        resume: opts.resume.clone(),
        create_scopes: opts.create_scopes,
        check: opts.check,
        ask_create_scope: opts.ask_create_scope,
        ..Default::default()
    }
}

fn print_json(r: &ExportReport, ripple_urls: &[String], ejected: Option<serde_json::Value>) -> Result<()> {
    let comps: Vec<&bit_core::export::ExportedComponent> = r.by_scope.values().flatten().collect();
    let out = json!({
        "componentsIds": comps.iter().map(|c| format!("{}@{}", c.id, c.version_names.last().cloned().unwrap_or_else(|| c.head.clone()))).collect::<Vec<_>>(),
        "newIdsOnRemote": comps.iter().flat_map(|c| c.version_names.iter().map(move |v| format!("{}@{v}", c.id))).collect::<Vec<_>>(),
        "exportedLanes": r.lane.iter().map(|l| l.to_string()).collect::<Vec<_>>(),
        "rippleJobs": r.ripple_jobs,
        "rippleJobUrls": ripple_urls,
        "objects": r.objects,
        "bytes": r.bytes,
        "nothingToExport": r.nothing_to_export,
        "createdScopes": r.created_scopes,
        "customPackages": r.custom_packages.iter().map(|(id, c)| json!({ "id": id.to_string(), "name": c.name, "registry": c.registry, "note": c.note() })).collect::<Vec<_>>(),
        "ejectResults": ejected,
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

fn print_human(ws: &Workspace, st: &Style, r: &ExportReport, dry_run: bool, verbose: bool, ripple_urls: &[String], started: Instant) {
    if r.nothing_to_export {
        println!(" {} nothing to export", st.dim("·"));
        return;
    }
    let total: usize = r.by_scope.values().map(|v| v.len()).sum();
    let new = r.by_scope.values().flatten().filter(|c| c.new_component).count();
    let on = r.lane.as_ref().map(|l| format!(" on lane {l}")).unwrap_or_default();
    let mut per_scope: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for c in r.by_scope.values().flatten() {
        *per_scope.entry(c.id.scope.as_str()).or_default() += 1;
    }
    let mut per_scope: Vec<(&str, usize)> = per_scope.into_iter().collect();
    per_scope.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    // one scope fits the headline's details; several get their own line
    let one_scope = match per_scope.as_slice() {
        [(s, _)] if !dry_run => format!("{s} · "),
        _ => String::new(),
    };
    println!(
        " {} {}{}  {}",
        if dry_run { st.cyan("◌") } else { st.green("✓") },
        st.bold(&format!("{} {} component{}", if dry_run { "would export" } else { "exported" }, total, if total == 1 { "" } else { "s" })),
        on,
        st.dim(&format!("{one_scope}{}{} objects · {}", if new > 0 { format!("{new} new · ") } else { String::new() }, r.objects, crate::progress_view::duration(started.elapsed())))
    );
    let component_line = |c: &bit_core::export::ExportedComponent| {
        let detail = if verbose {
            c.version_names.iter().map(|v| if bit_core::hash::is_hash(v) { v[..7.min(v.len())].to_string() } else { v.clone() }).collect::<Vec<_>>().join(", ")
        } else {
            format!("{} · {} version{}", &c.head[..7.min(c.head.len())], c.versions, if c.versions == 1 { "" } else { "s" })
        };
        println!("     {} {}  {}{}", st.cyan("↑"), c.id, st.dim(&detail), if c.new_component { st.green("  new") } else { String::new() });
    };
    if !dry_run {
        let hub = r.by_scope.keys().any(|s| matches!(bit_core::export::resolve_target(ws, s), Ok(Target::Hub)));
        if let (Some(l), true) = (&r.lane, hub) {
            let (org, name) = l.scope.split_once('.').unwrap_or((&l.scope, &l.scope));
            println!("   {} {}", st.dim("lane  "), st.cyan(&format!("https://bit.cloud/{org}/{name}/~lane/{}", l.name)));
        }
        if per_scope.len() > 1 {
            let shown: Vec<String> = per_scope.iter().take(5).map(|(s, n)| format!("{s} {n}")).collect();
            let more = per_scope.len().saturating_sub(5);
            println!("   {} {}{}", st.dim("scopes"), shown.join(&st.dim(" · ")), if more > 0 { st.dim(&format!(" · +{more} more")) } else { String::new() });
        }
        // --verbose: each component and the versions sent (legacy: id - versions)
        if verbose {
            for c in r.by_scope.values().flatten() {
                component_line(c);
            }
        }
        if !r.created_scopes.is_empty() {
            println!("   {} {}", st.dim("created"), r.created_scopes.join(&st.dim(" · ")));
        }
        // what bit.cloud started for it (legacy prints the same links)
        for (i, url) in ripple_urls.iter().enumerate() {
            let label = if i == 0 { "ripple" } else { "      " };
            println!("   {} {}  {}", st.dim(label), st.cyan(url), st.dim("building"));
        }
        // (language components Ripple won't build: what does)
        if !ripple_urls.is_empty() {
            let languages = crate::remote_cmds::language_components(ws, r.by_scope.values().flatten().map(|c| &c.id));
            if !languages.is_empty() {
                println!("   {}", st.dim(&crate::remote_cmds::language_build_hint(&languages)));
            }
            let scripted = crate::remote_cmds::own_build_components(ws, r.by_scope.values().flatten().map(|c| &c.id));
            if !scripted.is_empty() {
                println!("   {}", st.dim(&crate::remote_cmds::own_build_hint(&scripted)));
            }
        }
        if let Some(n) = crate::remote_cmds::left_out_env_note(ws, st) {
            println!("   {n}");
        }
        print_custom_packages(st, r);
        return;
    }
    for (scope, comps) in &r.by_scope {
        let target = bit_core::export::resolve_target(ws, scope)
            .map(|t| match t {
                Target::File(p) => format!("file://{}", p.display()),
                Target::Direct(u) => u,
                Target::Hub => "bit.cloud".into(),
            })
            .unwrap_or_default();
        println!("   {} {}", st.bold(scope), st.dim(&format!("→ {target}")));
        for c in comps {
            component_line(c);
        }
    }
    print_custom_packages(st, r);
}

/// Components hosted on Bit Cloud whose packages it doesn't serve: where they're published (information only)
fn print_custom_packages(st: &Style, r: &ExportReport) {
    for (id, c) in &r.custom_packages {
        println!("   {} {}", st.dim("·"), st.dim(&format!("{id}: {} {}", c.name, c.note())));
    }
}

/// The question for an admin whose export needs a missing scope - only in an interactive terminal (not in CI, not
/// with stdin or stdout redirected): elsewhere `--create-scopes` says yes.
pub fn create_scope_question() -> Option<fn(&str) -> bool> {
    use std::io::IsTerminal;
    if std::env::var_os("CI").is_some() || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return None;
    }
    Some(|question| {
        // (the progress line would draw over the question)
        crate::progress_view::pause(true);
        eprint!("\r\x1b[2K {} {question} ", Style::detect().yellow("?"));
        let mut line = String::new();
        let read = std::io::stdin().read_line(&mut line);
        crate::progress_view::pause(false);
        read.is_ok() && matches!(line.trim().to_ascii_lowercase().as_str(), "" | "y" | "yes")
    })
}
