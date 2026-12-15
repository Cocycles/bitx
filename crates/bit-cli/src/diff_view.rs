//! `bitx diff`: components' changes, git-style - file hunks with their enclosing line, then dependency,
//! env and configuration changes; a summary when there's more than one. Long output goes through a pager
//! on a terminal (`$PAGER`, else `less -FRX`).

use std::fmt::Write as _;
use std::io::{IsTerminal, Write};

use anyhow::Result;
use bit_core::diff::{ComponentDiff, DiffOptions, FileStatus};
use bit_core::workspace::Workspace;
use serde_json::{json, Value};

use crate::list_view::vlen;
use crate::pretty::Style;

pub struct Flags {
    pub name_only: bool,
    pub stat: bool,
    pub files_only: bool,
    pub configs_only: bool,
    pub json: bool,
    pub no_pager: bool,
}

pub fn diff(opts: DiffOptions, f: Flags) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    // flags that can't go together (legacy refuses them)
    if f.files_only && f.configs_only {
        anyhow::bail!("--files-only and --configs-only (or --file) can't be used together");
    }
    if f.name_only && f.stat {
        anyhow::bail!("--name-only and --stat can't be used together");
    }
    let all = bit_core::diff::diff(&ws, &bit_core::remote::Remote::new(), &opts)?;
    // components asked for by name (or compared with their parents) that have no changes are reported as such
    // (legacy: hasDiff false, "no diff for")
    let explicit = !opts.patterns.is_empty() || opts.parent;
    let (diffs, unchanged): (Vec<ComponentDiff>, Vec<ComponentDiff>) =
        all.into_iter().partition(|d| d.has_diff());
    let unchanged: Vec<ComponentDiff> = if explicit { unchanged } else { Vec::new() };
    if f.json {
        let bitmap = ws.bitmap()?;
        let version_of = |d: &ComponentDiff| {
            bitmap
                .entries
                .iter()
                .find(|e| e.id() == d.id)
                .map(|e| e.version().to_string())
                .filter(|v| !v.is_empty())
        };
        let mut out: Vec<Value> = diffs
            .iter()
            .map(|d| to_json(d, &f, version_of(d).as_deref()))
            .collect();
        out.extend(
            unchanged
                .iter()
                .map(|d| serde_json::json!({ "id": d.id.to_string(), "hasDiff": false })),
        );
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let st = Style::detect();
    let unchanged_lines = |out: &mut String| {
        for d in &unchanged {
            let _ = writeln!(out, " {} {}  {}", st.dim("·"), d.id, st.dim("no changes"));
        }
    };
    if diffs.is_empty() {
        println!(" {} {}", st.green("✓"), st.bold("no changes"));
        let mut out = String::new();
        unchanged_lines(&mut out);
        print!("{out}");
        return Ok(());
    }
    let mut out = String::new();
    for (i, d) in diffs.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        render(&mut out, &st, d, &f);
    }
    if diffs.len() > 1 {
        let files: usize = diffs.iter().map(|d| d.files.len()).sum();
        let added: usize = diffs.iter().flat_map(|d| &d.files).map(|x| x.added).sum();
        let removed: usize = diffs.iter().flat_map(|d| &d.files).map(|x| x.removed).sum();
        let _ = writeln!(
            out,
            "\n {}",
            st.dim(&format!(
                "{} components · {files} {} changed · +{added} −{removed}",
                diffs.len(),
                if files == 1 { "file" } else { "files" }
            ))
        );
    }
    if !unchanged.is_empty() {
        out.push('\n');
        unchanged_lines(&mut out);
    }
    page(&out, f.no_pager);
    Ok(())
}

pub(crate) fn render(out: &mut String, st: &Style, d: &ComponentDiff, f: &Flags) {
    let added: usize = d.files.iter().map(|x| x.added).sum();
    let removed: usize = d.files.iter().map(|x| x.removed).sum();
    let left = format!(
        " {} {}",
        st.bold(&d.id.to_string()),
        st.dim(&format!("{} → {}", short(&d.from), short(&d.to)))
    );
    let mut parts = Vec::new();
    if !d.files.is_empty() {
        parts.push(format!(
            "{} {} · {} {}",
            d.files.len(),
            if d.files.len() == 1 { "file" } else { "files" },
            st.green(&format!("+{added}")),
            st.red(&format!("−{removed}"))
        ));
    }
    if d.has_config_diff() {
        parts.push("config".into());
    }
    let right = st.dim(&parts.join(" · "));
    let pad = st
        .width
        .saturating_sub(vlen(&left) + vlen(&right) + 1)
        .max(2);
    let _ = writeln!(out, "{left}{}{right}", " ".repeat(pad));

    let show_files = !f.configs_only;
    let show_config = !f.files_only;
    if f.name_only || f.stat {
        let width = d.files.iter().map(|x| x.path.len()).max().unwrap_or(0);
        let most = d
            .files
            .iter()
            .map(|x| x.added + x.removed)
            .max()
            .unwrap_or(1)
            .max(1);
        if show_files {
            for x in &d.files {
                let mark = match x.status {
                    FileStatus::Added => st.green("A"),
                    FileStatus::Modified => st.yellow("M"),
                    FileStatus::Deleted => st.red("D"),
                };
                if f.stat {
                    // a bar scaled to the most-changed file, like git's --stat
                    let n = x.added + x.removed;
                    let bar = (n * 30).div_ceil(most).min(30);
                    let plus = if n == 0 {
                        0
                    } else {
                        (bar * x.added).div_ceil(n)
                    };
                    let counts = if x.binary {
                        "binary".to_string()
                    } else {
                        format!("+{} −{}", x.added, x.removed)
                    };
                    let _ = writeln!(
                        out,
                        "   {mark} {:<width$}  {:>9}  {}{}",
                        x.path,
                        counts,
                        st.green(&"+".repeat(plus)),
                        st.red(&"−".repeat(bar - plus))
                    );
                } else {
                    let _ = writeln!(out, "   {mark} {}", x.path);
                }
            }
        }
        if show_config {
            let mut cats: Vec<String> = d
                .deps
                .iter()
                .map(|(t, c)| format!("{t} ({})", c.len()))
                .collect();
            if d.env.is_some() {
                cats.push("env".into());
            }
            if d.main_file.is_some() {
                cats.push("main file".into());
            }
            cats.extend(d.configs.iter().map(|(a, _, _)| format!("{a} config")));
            if !cats.is_empty() {
                let _ = writeln!(out, "   {} {}", st.magenta("C"), cats.join(" · "));
            }
        }
        return;
    }

    if show_files {
        for x in &d.files {
            let (mark, note) = match x.status {
                FileStatus::Added => (st.green("+"), " new file"),
                FileStatus::Modified => (st.yellow("~"), ""),
                FileStatus::Deleted => (st.red("−"), " deleted"),
            };
            let counts = if x.binary {
                "binary".into()
            } else {
                format!(
                    "{} {}",
                    st.green(&format!("+{}", x.added)),
                    st.red(&format!("−{}", x.removed))
                )
            };
            let _ = writeln!(
                out,
                "\n {mark} {}{}  {counts}",
                st.bold(&x.path),
                st.dim(note)
            );
            for h in &x.hunks {
                let ctx = h
                    .context
                    .as_deref()
                    .map(|c| format!(" {c}"))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "   {}{}",
                    st.cyan(&format!(
                        "@@ -{},{} +{},{} @@",
                        h.old_start, h.old_len, h.new_start, h.new_len
                    )),
                    st.dim(&ctx)
                );
                for (k, l) in &h.lines {
                    let line = match k {
                        '+' => st.green(&format!("+{l}")),
                        '-' => st.red(&format!("-{l}")),
                        _ => st.dim(&format!(" {l}")),
                    };
                    let _ = writeln!(out, "   {line}");
                }
            }
        }
    }
    if show_config && d.has_config_diff() {
        let label = |l: &str| st.dim(&format!("{l:<16}"));
        let _ = writeln!(out);
        for (title, changes) in &d.deps {
            for (i, (name, a, b)) in changes.iter().enumerate() {
                let t = if i == 0 { *title } else { "" };
                let line = match (a, b) {
                    (None, Some(b)) => st.green(&format!(
                        "+ {name} {}",
                        if b.is_empty() {
                            "(new in the workspace)"
                        } else {
                            b
                        }
                    )),
                    (Some(a), None) => st.red(&format!("− {name} {a}")),
                    (Some(a), Some(b)) => format!(
                        "{} {name} {}",
                        st.yellow("~"),
                        st.dim(&format!("{} → {}", short_ver(a), short_ver(b)))
                    ),
                    (None, None) => continue,
                };
                let _ = writeln!(out, "   {} {line}", label(t));
            }
        }
        if let Some((a, b)) = &d.env {
            let _ = writeln!(
                out,
                "   {} {} {}",
                label("env"),
                st.yellow("~"),
                st.dim(&format!(
                    "{} → {}",
                    a.as_deref().unwrap_or("none"),
                    b.as_deref().unwrap_or("none")
                ))
            );
        }
        if let Some((a, b)) = &d.main_file {
            let _ = writeln!(
                out,
                "   {} {} {}",
                label("main file"),
                st.yellow("~"),
                st.dim(&format!("{a} → {b}"))
            );
        }
        for (aspect, a, b) in &d.configs {
            let _ = writeln!(out, "   {} {}", label("config"), st.bold(aspect));
            for (k, l) in bit_core::diff::line_diff(&pretty(a), &pretty(b)) {
                let line = match k {
                    '+' => st.green(&format!("+ {l}")),
                    '-' => st.red(&format!("- {l}")),
                    _ => st.dim(&format!("  {l}")),
                };
                let _ = writeln!(out, "   {} {line}", label(""));
            }
        }
    }
}

fn pretty(v: &Value) -> String {
    bit_core::diff::pretty_config(v)
}

/// A snap hash → 7 chars; tags and "workspace" as they are.
fn short(v: &str) -> String {
    if v.len() == 40 && v.chars().all(|c| c.is_ascii_hexdigit()) {
        v[..7].to_string()
    } else {
        v.to_string()
    }
}

fn short_ver(v: &str) -> String {
    short(v)
}

/// Legacy's `bit diff --json`: [{ id, hasDiff, filesDiff: [{ filePath, status, diffOutput }], fieldsDiff }].
pub(crate) fn to_json(d: &ComponentDiff, f: &Flags, workspace_version: Option<&str>) -> Value {
    // the two sides' labels: two versions by their names; a version against the workspace, the workspace's version;
    // the workspace's own changes, "<version> original" / "<version> modified"
    let (lf, rt) = match (d.to.as_str(), workspace_version) {
        ("workspace", Some(v)) if v != d.from => (d.from.clone(), v.to_string()),
        ("workspace", _) => (
            format!("{} original", d.from),
            format!("{} modified", d.from),
        ),
        _ => (d.from.clone(), d.to.clone()),
    };
    let files: Vec<Value> = if f.configs_only {
        vec![]
    } else {
        d.files
            .iter()
            .map(|x| {
                let status = match x.status {
                    FileStatus::Added => "NEW",
                    FileStatus::Modified => "MODIFIED",
                    FileStatus::Deleted => "DELETED",
                };
                if f.name_only {
                    json!({ "filePath": x.path, "status": status })
                } else if f.stat {
                    json!({ "filePath": x.path, "status": status, "additions": x.added, "deletions": x.removed })
                } else {
                    json!({ "filePath": x.path, "status": status, "diffOutput": x.unified(&lf, &rt) })
                }
            })
            .collect()
    };
    let mut fields: Vec<Value> = Vec::new();
    if !f.files_only {
        // legacy's "Files" field: both sides' file lists (`- [ a.js, b.js ]`), when files were added or removed
        if d.files.iter().any(|x| x.status != FileStatus::Modified) {
            let mut out = format!("--- Files ({lf})\n+++ Files ({rt})\n");
            for (sign, list) in [("-", &d.file_lists.0), ("+", &d.file_lists.1)] {
                if !list.is_empty() {
                    let _ = writeln!(out, "{sign} [ {} ]", list.join(", "));
                }
            }
            fields.push(json!({ "fieldName": "files", "diffOutput": out }));
        }
        for (title, changes) in &d.deps {
            // legacy's field names: the Version's
            let field = match *title {
                "packages" => "packageDependencies",
                "dev packages" => "devPackageDependencies",
                "peer packages" => "peerPackageDependencies",
                "components" => "dependencies",
                "dev components" => "devDependencies",
                other => other,
            };
            let mut out = format!("\n--- {field} ({lf})\n+++ {field} ({rt})\n");
            for (name, a, b) in changes {
                let _ = writeln!(out, "{name}");
                if let Some(a) = a {
                    let _ = writeln!(out, "- {name}@{}", if a.is_empty() { "latest" } else { a });
                }
                if let Some(b) = b {
                    let _ = writeln!(out, "+ {name}@{}", if b.is_empty() { "latest" } else { b });
                }
                out.push('\n');
            }
            fields.push(json!({ "fieldName": field, "diffOutput": out }));
        }
        if let Some((a, b)) = &d.env {
            fields.push(json!({ "fieldName": "env", "diffOutput": format!("- {}\n+ {}\n", a.as_deref().unwrap_or(""), b.as_deref().unwrap_or("")) }));
        }
        if let Some((a, b)) = &d.main_file {
            fields.push(json!({ "fieldName": "mainFile", "diffOutput": format!("--- Main File ({lf})\n+++ Main File ({rt})\n- {a}\n+ {b}\n") }));
        }
        // legacy's "Extensions" field: the configured aspects of each side, when they differ
        let (le, re) = &d.extension_lists;
        if le != re {
            let mut out = format!("--- Extensions ({lf})\n+++ Extensions ({rt})\n");
            for (sign, list) in [("-", le), ("+", re)] {
                if !list.is_empty() {
                    let _ = writeln!(out, "{sign} [ {} ]", list.join(", "));
                }
            }
            fields.push(json!({ "fieldName": "extensions", "diffOutput": out }));
        }
        for (aspect, a, b) in &d.configs {
            let mut text =
                format!("--- {aspect} configuration ({lf})\n+++ {aspect} configuration ({rt})\n");
            text.extend(
                bit_core::diff::line_diff(&pretty(a), &pretty(b))
                    .iter()
                    .map(|(k, l)| format!("{k}{l}\n")),
            );
            fields.push(
                json!({ "fieldName": format!("{aspect} configuration"), "diffOutput": text }),
            );
        }
    }
    let mut v = json!({ "id": d.id.to_string(), "hasDiff": d.has_diff(), "filesDiff": files });
    if !fields.is_empty() {
        v["fieldsDiff"] = Value::Array(fields);
    }
    v
}

/// Through the pager when it's a terminal and the output is longer than it.
pub(crate) fn page(out: &str, no_pager: bool) {
    let rows: usize = std::env::var("LINES")
        .ok()
        .and_then(|l| l.parse().ok())
        .or_else(terminal_rows)
        .unwrap_or(40);
    if no_pager || !std::io::stdout().is_terminal() || out.lines().count() < rows {
        print!("{out}");
        return;
    }
    let pager = std::env::var("BITX_PAGER")
        .or_else(|_| std::env::var("PAGER"))
        .unwrap_or_else(|_| "less -FRX".into());
    let mut parts = pager.split_whitespace();
    let Some(cmd) = parts.next() else {
        print!("{out}");
        return;
    };
    match std::process::Command::new(cmd)
        .args(parts)
        .stdin(std::process::Stdio::piped())
        .spawn()
    {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(out.as_bytes());
            }
            let _ = child.wait();
        }
        Err(_) => print!("{out}"),
    }
}

fn terminal_rows() -> Option<usize> {
    terminal_size::terminal_size().map(|(_, h)| h.0 as usize)
}
