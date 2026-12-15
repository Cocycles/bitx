//! `bitx show <id>`: a component at a glance - identity, state, files, aspects, dependencies.
//! `--json` is legacy's output (show fragments); `--classic` its table.

use std::time::Instant;

use anyhow::Result;
use bit_core::show::ShowReport;
use bit_core::workspace::Workspace;
use serde_json::Value;

use crate::list_view::vlen;
use crate::pretty::Style;

pub fn show(id: &str, json: bool, remote: bool, classic: bool, legacy: bool) -> Result<()> {
    let started = Instant::now();
    let ws = Workspace::find(&std::env::current_dir()?)?;
    if legacy {
        if !json || remote {
            anyhow::bail!("--legacy is legacy's ConsumerComponent JSON of a workspace component: use it with --json (and without --remote)");
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&bit_core::show::show_legacy(&ws, id)?)?
        );
        return Ok(());
    }
    load_configured_aspects(&ws, json);
    let r = if remote {
        bit_core::show::show_remote(&ws, &bit_core::remote::Remote::new(), id)?
    } else {
        bit_core::show::show(&ws, id)?
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&r.to_json())?);
        return Ok(());
    }
    let st = Style::detect();
    if classic {
        print!("{}", classic_table(&st, &r.rows()));
        return Ok(());
    }
    render(&st, &r, started.elapsed().as_millis());
    Ok(())
}

/// Legacy loads the workspace's configured aspects (their main runtimes) before showing: what their providers
/// print comes first - on stderr with --json, keeping the JSON parseable. An aspect that fails to load is a warning,
/// as in legacy, and the component still shows.
fn load_configured_aspects(ws: &Workspace, json: bool) {
    match bit_core::aspect_runtime::load(ws, &bit_core::env_host::EnvHost::new()) {
        Ok(Some(loaded)) => {
            for line in loaded.logs {
                if json {
                    eprintln!("{line}");
                } else {
                    println!("{line}");
                }
            }
        }
        Ok(None) => {}
        Err(e) => eprintln!("warning: failed loading the workspace's configured aspects: {e:#}"),
    }
}

fn render(st: &Style, r: &ShowReport, ms: u128) {
    let label = |l: &str| st.dim(&format!("{l:<12}"));
    let indent = " ".repeat(16);
    let wrap_width = st.width.saturating_sub(16).max(40);

    // header: the id and its state, the package and env under it
    let mut flags: Vec<String> = Vec::new();
    if r.modified {
        flags.push(st.yellow("● modified"));
    }
    if r.removed["removed"].as_bool() == Some(true) {
        flags.push(st.red("removed"));
    }
    if r.deprecated["isDeprecate"].as_bool() == Some(true) {
        flags.push(st.yellow("deprecated"));
    }
    if r.internal {
        flags.push(st.dim("internal"));
    }
    let left = format!(" {} {}", st.bold(&short_hash(&r.id)), flags.join(" "));
    let right = st.dim(&format!("{ms} ms"));
    let pad = st
        .width
        .saturating_sub(vlen(&left) + vlen(&right) + 1)
        .max(2);
    println!("{left}{}{right}", " ".repeat(pad));
    let env = r
        .env
        .as_deref()
        .map(|e| format!(" · env {}", short_hash(&short_id(e))))
        .unwrap_or_default();
    println!(" {}{}", st.cyan(&r.package_name), st.dim(&env));
    println!();

    // why it's marked: deprecation's new id / ranges, origins
    if let Some(n) = r.deprecated["newId"].as_str() {
        println!(
            "   {} {}",
            label("deprecated"),
            format!("use {} instead", st.bold(n))
        );
    }
    for (what, v) in [
        ("deprecated", &r.deprecated["range"]),
        ("removed", &r.removed["range"]),
    ] {
        if let Some(range) = v.as_str() {
            println!(
                "   {} {}",
                label(what),
                st.dim(&format!("versions {range}"))
            );
        }
    }
    if let Some(f) = &r.renamed_from {
        println!("   {} {}", label("renamed"), st.dim(&format!("from {f}")));
    }
    if let Some(f) = &r.forked_from {
        println!("   {} {}", label("forked"), st.dim(&format!("from {f}")));
    }

    // files: the count and main file, then the files (dev files marked with what they're for)
    let dev_of: std::collections::HashMap<&str, &str> = r
        .dev_files
        .iter()
        .flat_map(|(a, fs)| fs.iter().map(move |f| (f.as_str(), short_aspect(a))))
        .collect();
    println!(
        "   {} {} {}",
        label("files"),
        r.files.len(),
        st.dim(&format!("· main {}", r.main_file))
    );
    let items: Vec<String> = r
        .files
        .iter()
        .map(|f| match dev_of.get(f.as_str()) {
            Some(a) => format!("{} {}", f, st.dim(&format!("({a})"))),
            None if *f == r.main_file => st.bold(f),
            None => f.clone(),
        })
        .collect();
    for line in wrap(&items, wrap_width) {
        println!("{indent}{line}");
    }

    // aspects: short names, the env first
    let mut aspects: Vec<String> = r
        .aspects
        .iter()
        .filter_map(|a| a["id"].as_str())
        .map(|a| short_hash(&short_id(a)))
        .collect();
    aspects.sort();
    println!("   {} {}", label("aspects"), aspects.len());
    for line in wrap(
        &aspects.iter().map(|a| st.dim(a)).collect::<Vec<_>>(),
        wrap_width,
    ) {
        println!("{indent}{line}");
    }

    // dependencies by lifecycle: packages, then components; name and version aligned
    for (title, lifecycle) in [
        ("dependencies", "runtime"),
        ("dev", "dev"),
        ("peer", "peer"),
    ] {
        // (hidden ones aren't shown, like legacy's getDependencies)
        let mut deps: Vec<&Value> = r
            .dependencies
            .iter()
            .filter(|d| d["lifecycle"].as_str() == Some(lifecycle) && d["hidden"] != true)
            .collect();
        if deps.is_empty() {
            continue;
        }
        deps.sort_by_key(|d| (d["__type"].as_str() == Some("component"), dep_name(d)));
        let comps = deps
            .iter()
            .filter(|d| d["__type"].as_str() == Some("component"))
            .count();
        let pkgs = deps.len() - comps;
        let mut counts = Vec::new();
        if pkgs > 0 {
            counts.push(format!(
                "{pkgs} {}",
                if pkgs == 1 { "package" } else { "packages" }
            ));
        }
        if comps > 0 {
            counts.push(format!(
                "{comps} {}",
                if comps == 1 {
                    "component"
                } else {
                    "components"
                }
            ));
        }
        println!();
        println!("   {} {}", label(title), st.dim(&counts.join(" · ")));
        let width = deps.iter().map(|d| dep_name(d).len()).max().unwrap_or(0);
        let short_ver = |d: &Value| -> String {
            let v = d["version"].as_str().unwrap_or_default();
            if v.len() == 40 && v.chars().all(|c| c.is_ascii_hexdigit()) {
                v[..7].to_string()
            } else {
                v.to_string()
            }
        };
        let vwidth = deps.iter().map(|d| short_ver(d).len()).max().unwrap_or(0);
        for d in deps {
            let name = dep_name(d);
            let version = short_ver(d);
            let mut notes = Vec::new();
            if d["__type"].as_str() == Some("component") {
                notes.push("component".to_string());
            }
            if d["optional"].as_bool() == Some(true) {
                notes.push("optional".into());
            }
            if let Some(src) = d["source"].as_str().filter(|s| *s != "auto") {
                notes.push(format!("from {src}"));
            }
            let painted = if d["__type"].as_str() == Some("component") {
                st.cyan(&name)
            } else {
                name.clone()
            };
            let line = format!(
                "{indent}{painted}{}  {version:<vwidth$}  {}",
                " ".repeat(width - name.len()),
                st.dim(&notes.join(" · "))
            );
            println!("{}", line.trim_end());
        }
    }
}

/// `x@<40-char snap hash>` → `x@<7 chars>` (git's short form); tags as they are.
fn short_hash(id: &str) -> String {
    match id.rsplit_once('@') {
        Some((base, v)) if v.len() == 40 && v.chars().all(|c| c.is_ascii_hexdigit()) => {
            format!("{base}@{}", &v[..7])
        }
        _ => id.to_string(),
    }
}

fn dep_name(d: &Value) -> String {
    d["packageName"]
        .as_str()
        .or(d["id"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// `teambit.harmony/envs/core-aspect-env@2.1.2` → `envs/core-aspect-env@2.1.2`: the scope is noise here.
fn short_id(id: &str) -> String {
    id.split_once('/')
        .map(|(_, rest)| rest.to_string())
        .unwrap_or_else(|| id.to_string())
}

/// `teambit.defender/tester` → `tester`
fn short_aspect(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// Items joined with two spaces, wrapped at `width` (visible width).
fn wrap(items: &[String], width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for it in items {
        if !cur.is_empty() && vlen(&cur) + 2 + vlen(it) > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push_str("  ");
        }
        cur.push_str(it);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Legacy's CLITable: a two-column box table, titles in cyan, grey borders.
fn classic_table(st: &Style, rows: &[(&'static str, String)]) -> String {
    let w0 = rows
        .iter()
        .map(|(t, _)| t.chars().count())
        .max()
        .unwrap_or(0)
        + 2;
    let w1 = rows
        .iter()
        .flat_map(|(_, c)| c.lines().map(|l| l.chars().count()))
        .max()
        .unwrap_or(0)
        + 2;
    let line = |l: &str, m: &str, r: &str| {
        st.dim(&format!("{l}{}{m}{}{r}", "─".repeat(w0), "─".repeat(w1)))
    };
    let bar = st.dim("│");
    let mut out = String::new();
    out.push_str(&line("┌", "┬", "┐"));
    out.push('\n');
    for (i, (title, content)) in rows.iter().enumerate() {
        if i > 0 {
            out.push_str(&line("├", "┼", "┤"));
            out.push('\n');
        }
        for (j, l) in content.lines().enumerate() {
            let t = if j == 0 { *title } else { "" };
            let tpad = " ".repeat(w0 - 1 - t.chars().count());
            let cpad = " ".repeat(w1 - 1 - l.chars().count());
            out.push_str(&format!("{bar} {}{tpad}{bar} {l}{cpad}{bar}\n", st.cyan(t)));
        }
    }
    out.push_str(&line("└", "┴", "┘"));
    out.push('\n');
    out
}
