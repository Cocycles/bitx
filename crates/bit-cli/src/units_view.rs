//! `bitx status` in a manifest-mode workspace (a pnpm/npm/Yarn/Bun or Cargo repo): its units - each one's kind,
//! manifest version, public API size, workspace dependents, and whether it changed. No Bit workflow: versions are
//! the manifests', and what a change means for its users is `bitx impact`'s.

use std::time::Duration;

use bit_core::status::{ComponentStatus, StatusReport};
use bit_core::units::{Unit, UnitsView};
use serde_json::{json, Value};

use crate::pretty::{issue_name, truncate, vlen, Options, Style};

/// The units for `--json`, per unit: id, path, kind (null when not detected), kindReason, manifestType, version,
/// exports, dependents, modified.
pub fn units_json(view: &UnitsView) -> Value {
    json!(view
        .units
        .iter()
        .map(|u| json!({
            "id": u.id.to_string(),
            "path": u.path,
            "kind": u.kind.kind,
            "kindReason": u.kind.reason,
            "manifestType": u.kind.manifest_type,
            "version": u.version,
            "exports": u.exports,
            "dependents": u.dependents,
            "modified": u.modified,
            "deleted": u.deleted,
            "restored": u.restored,
            "dependenciesChanged": u.dependencies_changed,
            "customPackage": u.custom_package.as_ref().map(|c| json!({ "name": c.name, "registry": c.registry, "note": c.note() })),
        }))
        .collect::<Vec<_>>())
}

pub fn render(
    report: &StatusReport,
    view: &UnitsView,
    workspace_name: &str,
    elapsed: Duration,
    opts: &Options,
    st: &Style,
) -> String {
    let units = &view.units;
    let mut out = String::new();
    // header
    let mut left = format!(
        " {} {} {}",
        st.bold(bit_core::cmds!("{BIT} status")),
        st.dim("·"),
        st.cyan(workspace_name)
    );
    if let Some(b) = &view.branch {
        left.push_str(&format!(
            " {} {}",
            st.dim("·"),
            st.magenta(&format!("⎇ {b}"))
        ));
    }
    if let Some(l) = &report.lane {
        left.push_str(&format!(
            " {} {}",
            st.dim("·"),
            st.magenta(&format!("lane {l}"))
        ));
    }
    let right = st.dim(&format!(
        "{} unit{} · {} ms",
        units.len(),
        if units.len() == 1 { "" } else { "s" },
        elapsed.as_millis()
    ));
    let pad = st
        .width
        .saturating_sub(vlen(&left) + vlen(&right) + 1)
        .max(2);
    out.push_str(&format!("{left}{}{right}\n", " ".repeat(pad)));
    if let Some(e) = &report.api_error {
        out.push_str(&format!(
            "   {}\n",
            st.yellow(&format!(
                "API not checked: {}",
                crate::pretty::one_line_reason(e)
            ))
        ));
    }
    if units.is_empty() {
        out.push_str(&format!("   {}\n", st.dim("no units: none of the workspace's manifests declares a package (package.json workspaces, pnpm-workspace.yaml, Cargo.toml members, a uv workspace's members)")));
        return out;
    }

    // the columns: id, kind, version, public APIs, used by, changed
    let id_w = units
        .iter()
        .map(|u| u.id.to_string().chars().count())
        .max()
        .unwrap_or(0)
        .min(48);
    let kind_w = units
        .iter()
        .map(|u| u.kind.label().len())
        .max()
        .unwrap_or(0);
    let ver_w = units
        .iter()
        .map(|u| u.version.as_deref().unwrap_or("-").chars().count())
        .max()
        .unwrap_or(1)
        .min(20);
    let exports_text = |u: &Unit| match u.exports {
        Some(n) if n > 0 => format!("{n} public API{}", if n == 1 { "" } else { "s" }),
        _ => String::new(),
    };
    let exp_w = units
        .iter()
        .map(|u| exports_text(u).len())
        .max()
        .unwrap_or(0);
    let used_text = |u: &Unit| {
        if u.dependents > 0 {
            format!("used by {}", u.dependents)
        } else {
            String::new()
        }
    };
    let used_w = units.iter().map(|u| used_text(u).len()).max().unwrap_or(0);
    for u in units {
        let mut cells = vec![
            format!("{:<id_w$}", truncate(&u.id.to_string(), id_w)),
            st.dim(&format!("{:<kind_w$}", u.kind.label())),
            format!(
                "{:<ver_w$}",
                truncate(u.version.as_deref().unwrap_or("-"), ver_w)
            ),
        ];
        if exp_w > 0 {
            cells.push(st.dim(&format!("{:<exp_w$}", exports_text(u))));
        }
        if used_w > 0 {
            cells.push(st.dim(&format!("{:<used_w$}", used_text(u))));
        }
        if u.deleted {
            cells.push(st.red("✖ deleted · the next snap/tag removes it from its scope"));
        }
        if u.restored {
            cells.push(st.green("↺ restored · the next snap/tag recovers it"));
        }
        if u.modified {
            let verdict = match u.api_bump {
                Some("major") => format!(" {}", st.red("· ⚠ breaking")),
                Some("review") => format!(" {}", st.yellow("· ? api review")),
                Some("minor") => format!(" {}", st.green("· + api feature")),
                Some("patch")
                    if report
                        .api
                        .as_ref()
                        .and_then(|a| a.get(&u.id))
                        .is_some_and(|c| !c.is_empty()) =>
                {
                    format!(" {}", st.dim("· api compatible"))
                }
                _ => String::new(),
            };
            cells.push(format!("{}{verdict}", st.yellow("~ modified")));
        }
        if u.dependencies_changed {
            let summary = report
                .components
                .iter()
                .find(|s| s.id == u.id)
                .map(crate::pretty::dependency_summary)
                .unwrap_or_default();
            cells.push(
                format!("{} {}", st.blue("◌ dependencies"), st.dim(&summary))
                    .trim_end()
                    .to_string(),
            );
        }
        if opts.verbose {
            cells.push(st.dim(&format!("({})", u.kind.reason)));
        }
        out.push_str(&format!("   {}\n", cells.join("   ").trim_end()));
        // information, not a problem: the package is Bit's to host, its registry's to serve - with --verbose (and in
        // export's summary, where it's decided): on every status of a repo publishing to npm it's a line per package
        if let Some(c) = u.custom_package.as_ref().filter(|_| opts.verbose) {
            out.push_str(&format!(
                "     {}\n",
                st.dim(&format!("↳ {} {}", c.name, c.note()))
            ));
        }
    }

    // what keeps a unit from building or resolving: issues, invalid units, cycles; warnings summarized
    let c = &report.components;
    let issues: Vec<&ComponentStatus> = c.iter().filter(|s| !s.issue_list().is_empty()).collect();
    let invalid: Vec<&ComponentStatus> = c.iter().filter(|s| s.is_invalid()).collect();
    // the same issue on many units (an env nothing installed): one row naming them
    let mut by_issue: Vec<(String, Vec<String>)> = Vec::new();
    for s in &issues {
        let what: Vec<String> = s
            .issue_list()
            .iter()
            .map(|(t, d)| {
                if d.is_empty() {
                    issue_name(t).into()
                } else {
                    format!("{}: {}", issue_name(t), d.join(", "))
                }
            })
            .collect();
        let what = what.join(" · ");
        match by_issue.iter_mut().find(|(w, _)| *w == what) {
            Some((_, ids)) => ids.push(s.id.to_string()),
            None => by_issue.push((what, vec![s.id.to_string()])),
        }
    }
    let mut problem_rows: Vec<String> = by_issue
        .iter()
        .map(|(what, ids)| match ids.as_slice() {
            [one] => format!("   {} {one}  {what}", st.red("✖")),
            many => {
                let shown: Vec<&str> = many
                    .iter()
                    .take(if opts.all { usize::MAX } else { 3 })
                    .map(|s| s.as_str())
                    .collect();
                let more = if many.len() > shown.len() {
                    format!(" +{} more", many.len() - shown.len())
                } else {
                    String::new()
                };
                format!(
                    "   {} {what}  {}",
                    st.red("✖"),
                    st.dim(&format!("{} units: {}{more}", many.len(), shown.join(", ")))
                )
            }
        })
        .collect();
    problem_rows.extend(invalid.iter().map(|s| {
        format!(
            "   {} {}  {}",
            st.red("✖"),
            s.id,
            st.dim(crate::pretty::invalid_reason(s))
        )
    }));
    for cy in &report.circular {
        problem_rows.push(format!(
            "   {} circular: {}",
            st.red("✖"),
            cy.iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(" → ")
        ));
    }
    if !problem_rows.is_empty() {
        out.push_str(&format!(
            "\n {} {}\n",
            st.bold("ISSUES"),
            st.dim(&problem_rows.len().to_string())
        ));
        for r in &problem_rows {
            out.push_str(r);
            out.push('\n');
        }
    }
    // cycles Python allows: information, not issues
    if !report.allowed_cycles.is_empty() {
        out.push_str(&format!(
            "\n {} {}\n",
            st.bold("CYCLES"),
            st.dim(&format!(
                "{} · Python allows them; their units are tagged together",
                report.allowed_cycles.len()
            ))
        ));
        for cy in &report.allowed_cycles {
            out.push_str(&format!(
                "   {} {}\n",
                st.dim("↻"),
                st.dim(
                    &cy.iter()
                        .map(|i| i.name.clone())
                        .collect::<Vec<_>>()
                        .join(" → ")
                )
            ));
        }
    }
    let warned: Vec<&ComponentStatus> = c.iter().filter(|s| !s.warnings.is_empty()).collect();
    if !warned.is_empty() {
        if opts.warnings {
            out.push_str(&format!(
                "\n {} {}\n",
                st.bold("WARNINGS"),
                st.dim(&warned.len().to_string())
            ));
            for s in &warned {
                out.push_str(&format!(
                    "   {} {}  {}\n",
                    st.yellow("⚠"),
                    s.id,
                    st.dim(
                        &s.warnings
                            .iter()
                            .map(|w| issue_name(w))
                            .collect::<Vec<_>>()
                            .join(" · ")
                    )
                ));
            }
        } else {
            let mut kinds: Vec<(&str, usize)> = Vec::new();
            for w in warned.iter().flat_map(|s| s.warnings.iter()) {
                match kinds.iter_mut().find(|(k, _)| k == w) {
                    Some((_, n)) => *n += 1,
                    None => kinds.push((w, 1)),
                }
            }
            let summary: Vec<String> = kinds
                .iter()
                .map(|(k, n)| format!("{n} {}", issue_name(k)))
                .collect();
            out.push_str(&format!(
                "\n {} {}  {}\n",
                st.yellow("⚠"),
                st.dim(&summary.join(" · ")),
                st.dim("(--warnings)")
            ));
        }
    }

    // tracked, not on disk, and git doesn't show them deleted: said, never removed
    if !view.missing.is_empty() {
        out.push_str(&format!("\n {} {}\n", st.yellow("⚠"), st.dim(&format!("{} tracked unit{} not on disk, and git doesn't show {} deleted (a sparse checkout, a submodule not checked out, files removed without git): kept, not removed", view.missing.len(), if view.missing.len() == 1 { "" } else { "s" }, if view.missing.len() == 1 { "it" } else { "them" }))));
        for (path, id) in view
            .missing
            .iter()
            .take(if opts.all { usize::MAX } else { 5 })
        {
            out.push_str(&format!("   {} {id}  {}\n", st.dim("?"), st.dim(path)));
        }
    }
    // next step: what the changes mean for the units using them
    let changed = units
        .iter()
        .filter(|u| u.modified || u.dependencies_changed || u.deleted || u.restored)
        .count();
    if changed > 0 {
        let what = if changed == 1 {
            "1 unit changed".to_string()
        } else {
            format!("{changed} units changed")
        };
        out.push_str(&format!(
            "\n {} {}  {}\n",
            st.dim("next ›"),
            st.bold(bit_core::cmds!("{BIT} impact")),
            st.dim(&format!(
                "{what} · who uses the changes, and what they break"
            ))
        ));
    }
    out
}
