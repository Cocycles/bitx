//! The default (modern) `bitx status` rendering. `--classic` keeps legacy Bit's exact format.

use std::io::IsTerminal;
use std::time::Duration;

use bit_core::models::ComponentId;
use bit_core::status::{ComponentStatus, FileChange, StatusReport};

pub struct Style {
    pub color: bool,
    pub width: usize,
}

impl Style {
    pub fn detect() -> Self {
        // (a CI whose log renders ANSI, or FORCE_COLOR, colors redirected output too)
        let color = std::env::var_os("NO_COLOR").is_none()
            && (std::io::stdout().is_terminal() || bit_core::ci_format::ansi());
        let width = terminal_size::terminal_size()
            .map(|(w, _)| w.0 as usize)
            .unwrap_or(100)
            .clamp(60, 160);
        Self { color, width }
    }
    pub fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    pub fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
    pub fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    pub fn red(&self, s: &str) -> String {
        self.paint("31", s)
    }
    pub fn green(&self, s: &str) -> String {
        self.paint("32", s)
    }
    pub fn yellow(&self, s: &str) -> String {
        self.paint("33", s)
    }
    pub fn magenta(&self, s: &str) -> String {
        self.paint("35", s)
    }
    pub fn blue(&self, s: &str) -> String {
        self.paint("34", s)
    }
    pub fn cyan(&self, s: &str) -> String {
        self.paint("36", s)
    }
}

pub struct Options {
    pub verbose: bool,
    pub all: bool,
    pub warnings: bool,
}

/// Visible width, ignoring ANSI escapes.
pub(crate) fn vlen(s: &str) -> usize {
    let mut n = 0;
    let mut in_esc = false;
    for c in s.chars() {
        if in_esc {
            if c == 'm' {
                in_esc = false;
            }
        } else if c == '\x1b' {
            in_esc = true;
        } else {
            n += 1;
        }
    }
    n
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn render(
    report: &StatusReport,
    workspace_name: &str,
    elapsed: Duration,
    opts: &Options,
    st: &Style,
) -> String {
    render_unchecked(
        report,
        workspace_name,
        elapsed,
        opts,
        st,
        &Unchecked {
            ids: &std::collections::BTreeSet::new(),
            refresh: None,
            judging: false,
        },
    )
}

/// The components whose API verdicts are syntax's, the workspace's TypeScript yet to judge them (`with_cached_api`'s
/// pending), and the background refresh judging them (`api_refresh::spawn`: None when none may run).
pub struct Unchecked<'a> {
    pub ids: &'a std::collections::BTreeSet<ComponentId>,
    pub refresh: Option<&'a crate::api_refresh::Refresh>,
    /// `ids` are being judged by TypeScript in this process (Windows' live status, `api_refresh::SUPPORTED` false):
    /// "checking API…" where their verdict will be, as before the background refresh
    pub judging: bool,
}

/// `render`, the verdicts that may change once TypeScript judges them (`unchecked`) marked so - "(checking types…)"
/// after the verdict, unless syntax already found the component breaking (TypeScript only settles what syntax left to
/// review: a breaking change stays one).
pub fn render_unchecked(
    report: &StatusReport,
    workspace_name: &str,
    elapsed: Duration,
    opts: &Options,
    st: &Style,
    unchecked: &Unchecked,
) -> String {
    let c = &report.components;
    // show the scope once when every component shares it
    let scopes: std::collections::BTreeSet<&str> = c.iter().map(|s| s.id.scope.as_str()).collect();
    let common_scope = (scopes.len() == 1)
        .then(|| scopes.iter().next().unwrap().to_string())
        .filter(|s| !s.is_empty());
    let name = |id: &ComponentId| -> String {
        match &common_scope {
            Some(sc) if id.scope == *sc => id.name.clone(),
            _ => id.to_string(),
        }
    };

    let modified: Vec<&ComponentStatus> = c.iter().filter(|s| s.is_modified()).collect();
    let changed: Vec<&ComponentStatus> = c.iter().filter(|s| s.has_own_changes()).collect();
    let dep_updates: Vec<&ComponentStatus> =
        c.iter().filter(|s| s.is_dependency_update_only()).collect();
    let new: Vec<&ComponentStatus> = c.iter().filter(|s| s.is_new && !s.is_invalid()).collect();
    let behind: Vec<&ComponentStatus> = c.iter().filter(|s| s.outdated_to.is_some()).collect();
    let diverged: Vec<&ComponentStatus> = c.iter().filter(|s| s.merge_pending.is_some()).collect();
    // a diverged component can't be exported until it's merged: it's listed under "needs merge" only
    let exportable: Vec<&bit_core::status::Staged> = report
        .staged
        .iter()
        .filter(|st| !diverged.iter().any(|d| d.id == st.id))
        .collect();
    let auto_tag: Vec<&ComponentStatus> = c.iter().filter(|s| s.auto_tag_pending).collect();
    let issues: Vec<&ComponentStatus> = c.iter().filter(|s| !s.issue_list().is_empty()).collect();
    let warned: Vec<&ComponentStatus> = c.iter().filter(|s| !s.warnings.is_empty()).collect();
    // .bitmap names versions the local scope doesn't have yet (a `git pull` of CI's .bitmap commit): not broken,
    // only not fetched - shown apart, with `bitx import`
    let to_import: Vec<&ComponentStatus> = c.iter().filter(|s| s.import_pending).collect();
    let invalid: Vec<&ComponentStatus> = c
        .iter()
        .filter(|s| s.is_invalid() && !s.import_pending)
        .collect();
    let snapped: Vec<&ComponentStatus> = c.iter().filter(|s| s.snapped_head.is_some()).collect();
    let removed_remote: Vec<&ComponentStatus> = c.iter().filter(|s| s.remotely_removed).collect();
    let removed_local: Vec<&ComponentStatus> = c
        .iter()
        .filter(|s| s.locally_removed && s.pending_delete)
        .collect();
    let unavailable: Vec<&ComponentStatus> = c.iter().filter(|s| s.unavailable_on_main).collect();
    let soft_tagged: Vec<&ComponentStatus> = c.iter().filter(|s| s.soft_tagged).collect();
    // --updates: main's snaps the lane doesn't have
    let from_main: &[bit_core::lane_merge::PendingUpdate] =
        report.updates_from_main.as_deref().unwrap_or(&[]);

    let mut out = String::new();

    // header
    let lane = report
        .lane
        .as_ref()
        .map(|l| l.to_string())
        .unwrap_or_else(|| "main".into());
    // on a lane components are snapped, never tagged (legacy's `bit tag` refuses on a lane): its dependents auto-snap
    let on_lane = report.lane.is_some();
    let mut left = format!(
        " {} {} {}",
        st.bold(bit_core::cmds!("{BIT} status")),
        st.dim("·"),
        st.cyan(workspace_name)
    );
    if let Some(sc) = &common_scope {
        left.push_str(&format!(" {} {}", st.dim("·"), sc));
    }
    left.push_str(&format!(
        " {} {}",
        st.dim("·"),
        st.magenta(&format!("⎇ {lane}"))
    ));
    let right = st.dim(&format!(
        "{} components · {} ms",
        c.len(),
        elapsed.as_millis()
    ));
    let pad = st
        .width
        .saturating_sub(vlen(&left) + vlen(&right) + 1)
        .max(2);
    out.push_str(&format!("{left}{}{right}\n\n", " ".repeat(pad)));

    // summary chips
    let mut chips = Vec::new();
    let chip = |n: usize, sym: &str, label: &str, paint: &dyn Fn(&str) -> String| {
        if n == 0 {
            None
        } else {
            Some(paint(&format!("{sym} {n} {label}")))
        }
    };
    chips.extend(chip(changed.len(), "●", "changed", &|s| st.yellow(s)));
    // changed components whose API breaks its consumers
    let api_of = |s: &ComponentStatus| {
        report
            .api
            .as_ref()
            .and_then(|a| a.get(&s.id))
            .map(|c| bit_core::api::bump(c))
    };
    let breaking = changed
        .iter()
        .filter(|s| api_of(s) == Some("major"))
        .count();
    chips.extend(chip(breaking, "⚠", "breaking", &|s| st.red(s)));
    chips.extend(chip(dep_updates.len(), "◌", "dependency updates", &|s| {
        st.blue(s)
    }));
    chips.extend(chip(new.len(), "+", "new", &|s| st.green(s)));
    chips.extend(chip(exportable.len(), "↑", "to export", &|s| st.cyan(s)));
    chips.extend(chip(behind.len(), "↓", "behind", &|s| st.magenta(s)));
    chips.extend(chip(to_import.len(), "↓", "to import", &|s| st.cyan(s)));
    chips.extend(chip(
        diverged.len(),
        "⇅",
        if diverged.len() == 1 {
            "needs merge"
        } else {
            "need merge"
        },
        &|s| st.red(s),
    ));
    chips.extend(chip(from_main.len(), "⇣", "updates from main", &|s| {
        st.magenta(s)
    }));
    // invalid components (directory or main file gone, objects missing - bitx import): never "clean"
    chips.extend(chip(invalid.len(), "✖", "invalid", &|s| st.red(s)));
    let n_issues = issues.len() + report.circular.len();
    chips.extend(chip(
        n_issues,
        "✖",
        if n_issues == 1 { "issue" } else { "issues" },
        &|s| st.red(s),
    ));
    // a deletion the next snap/tag records, a snap or soft tag still to tag, a deletion on the remote, a component
    // only on lanes: each something to do - never "clean" (legacy lists them all)
    chips.extend(chip(removed_local.len(), "✕", "soft-removed", &|s| {
        st.yellow(s)
    }));
    chips.extend(chip(
        removed_remote.len(),
        "✕",
        "deleted on the remote",
        &|s| st.yellow(s),
    ));
    chips.extend(chip(snapped.len(), "◆", "snapped, tag pending", &|s| {
        st.cyan(s)
    }));
    chips.extend(chip(soft_tagged.len(), "◇", "soft-tagged", &|s| {
        st.cyan(s)
    }));
    chips.extend(chip(
        unavailable.len(),
        "⚠",
        "unavailable on main",
        &|s| st.yellow(s),
    ));
    chips.extend(chip(
        auto_tag.len(),
        "⟳",
        if on_lane {
            "will auto-snap"
        } else {
            "will auto-tag"
        },
        &|s| st.dim(s),
    ));
    chips.extend(chip(warned.len(), "⚠", "warnings", &|s| st.dim(s)));
    if chips.is_empty() {
        let main = if report.updates_from_main.is_some() {
            " · up to date with main"
        } else {
            ""
        };
        out.push_str(&format!(
            " {} {}{}\n",
            st.green("✓"),
            st.bold("clean — nothing to tag or export"),
            st.dim(main)
        ));
        return out;
    }
    out.push_str(&format!(" {}\n", chips.join("   ")));
    // the API couldn't be worked out: said once, so a row without a verdict isn't read as "no API change"
    if let Some(e) = &report.api_error {
        out.push_str(&format!(
            " {}\n",
            st.yellow(&format!("API not checked: {}", one_line_reason(e)))
        ));
    }

    let limit = if opts.all { usize::MAX } else { 8 };
    let name_w = c
        .iter()
        .map(|s| name(&s.id).chars().count())
        .max()
        .unwrap_or(10)
        .min(40);

    let section = |out: &mut String, title: &str, count: usize, hint: &str, rows: Vec<String>| {
        if rows.is_empty() {
            return;
        }
        let head = format!(" {} {}", st.bold(title), st.dim(&count.to_string()));
        let hint = if hint.is_empty() {
            String::new()
        } else {
            st.dim(hint)
        };
        let pad = st
            .width
            .saturating_sub(vlen(&head) + vlen(&hint) + 1)
            .max(2);
        out.push_str(&format!("\n{head}{}{hint}\n", " ".repeat(pad)));
        let shown = rows.len().min(limit);
        for r in rows.iter().take(shown) {
            out.push_str(r);
            out.push('\n');
        }
        if rows.len() > shown {
            out.push_str(&format!(
                "   {}\n",
                st.dim(&format!("… {} more  (--all to list)", rows.len() - shown))
            ));
        }
    };
    let row = |sym: String, id: &ComponentId, detail: String| -> String {
        let n = truncate(&name(id), name_w);
        let room = st.width.saturating_sub(name_w + 8);
        format!("   {sym} {n:<name_w$}  {}", truncate_visible(&detail, room))
    };

    section(
        &mut out,
        "CHANGED",
        changed.len(),
        match (
            breaking > 0
                || changed.iter().any(|s| {
                    api_of(s) == Some("review")
                        || (unchecked.judging && unchecked.ids.contains(&s.id))
                }),
            on_lane,
        ) {
            (true, false) => bit_core::cmds!("{BIT} api --diff · {BIT} diff · {BIT} tag"),
            (true, true) => bit_core::cmds!("{BIT} api --diff · {BIT} diff · {BIT} snap"),
            (false, false) => bit_core::cmds!("{BIT} diff · {BIT} tag"),
            (false, true) => bit_core::cmds!("{BIT} diff · {BIT} snap"),
        },
        changed
            .iter()
            .map(|s| {
                // the API verdict first: what the change means for consumers, then what changed
                // (syntax's verdict, TypeScript yet to judge it: it may change - said)
                let judging = unchecked.judging && unchecked.ids.contains(&s.id);
                let hint = if !unchecked.judging
                    && unchecked.ids.contains(&s.id)
                    && api_of(s) != Some("major")
                {
                    let hint = match unchecked.refresh {
                        Some(r) if r.covered.contains(&s.id.to_string()) => "(checking types…)",
                        // (a refresh started earlier is running and doesn't cover it: a later status judges it)
                        Some(_) => "(types checked next run)",
                        None => "(types not checked)",
                    };
                    format!(" {}", st.dim(hint))
                } else {
                    String::new()
                };
                let verdict = match api_of(s) {
                    Some("major") => format!("{} ", st.red("⚠ breaking ·")),
                    _ if judging => format!("{} ", st.dim("checking API… ·")),
                    Some("review") if hint.is_empty() => {
                        format!("{} ", st.yellow("? api review ·"))
                    }
                    Some("review") => {
                        format!("{}{hint} {} ", st.yellow("? api review"), st.yellow("·"))
                    }
                    Some("minor") if hint.is_empty() => format!("{} ", st.green("+ api feature ·")),
                    Some("minor") => {
                        format!("{}{hint} {} ", st.green("+ api feature"), st.green("·"))
                    }
                    _ => String::new(),
                };
                // an API change that's safe for consumers: still a change to its API, so it's shown (after what changed)
                let compatible = !judging
                    && api_of(s) == Some("patch")
                    && report
                        .api
                        .as_ref()
                        .and_then(|a| a.get(&s.id))
                        .is_some_and(|c| !c.is_empty());
                let compatible = if compatible {
                    format!(" {}", st.dim("· api compatible"))
                } else {
                    String::new()
                };
                row(
                    st.yellow("●"),
                    &s.id,
                    format!(
                        "{verdict}{}{compatible}",
                        st.dim(&modified_summary(s, opts.verbose))
                    ),
                )
            })
            .collect(),
    );
    section(
        &mut out,
        "DEPENDENCY UPDATES",
        dep_updates.len(),
        "no code changes · resolved dependencies differ",
        dep_updates
            .iter()
            .map(|s| row(st.blue("◌"), &s.id, st.dim(&dependency_summary(s))))
            .collect(),
    );
    if opts.verbose {
        // full reasons under each modified component
        let mut detail = String::new();
        for s in &modified {
            detail.push_str(&format!("   {}\n", st.bold(&name(&s.id))));
            for f in &s.file_changes {
                let (sym, p) = match f {
                    FileChange::Added(p) => (st.green("+"), p),
                    FileChange::Removed(p) => (st.red("-"), p),
                    FileChange::Modified(p) => (st.yellow("~"), p),
                };
                detail.push_str(&format!("      {sym} {p}\n"));
            }
            for r in &s.modified_reasons {
                detail.push_str(&format!("      {}\n", st.dim(r)));
            }
        }
        if !detail.is_empty() {
            out.push('\n');
            out.push_str(&detail);
        }
    }
    section(
        &mut out,
        "NEW",
        new.len(),
        bit_core::cmds!("{BIT} snap · {BIT} tag"),
        new.iter()
            .map(|s| row(st.green("+"), &s.id, String::new()))
            .collect(),
    );
    section(
        &mut out,
        "READY TO EXPORT",
        exportable.len(),
        bit_core::cmds!("{BIT} export"),
        exportable
            .iter()
            // (--verbose: every version, snaps by hash - legacy)
            .map(|s| {
                row(
                    st.cyan("↑"),
                    &s.id,
                    st.dim(&if opts.verbose {
                        s.versions.join(", ")
                    } else {
                        staged_summary(&s.versions)
                    }),
                )
            })
            .collect(),
    );
    section(
        &mut out,
        "BEHIND",
        behind.len(),
        // (main's are tags: "versions"; a lane's are snaps)
        if on_lane {
            bit_core::cmds!("the remote has newer snaps · {BIT} checkout head")
        } else {
            bit_core::cmds!("the remote has newer versions · {BIT} checkout head")
        },
        behind
            .iter()
            .map(|s| {
                let to = s.outdated_to.clone().unwrap_or_default();
                row(
                    st.magenta("↓"),
                    &s.id,
                    format!(
                        "{} {} {}",
                        st.dim(&short(&s.version)),
                        st.dim("→"),
                        short(&to)
                    ),
                )
            })
            .collect(),
    );
    section(
        &mut out,
        "NEEDS MERGE",
        diverged.len(),
        bit_core::cmds!("you and the remote both added snaps · {BIT} merge"),
        diverged
            .iter()
            .map(|s| {
                let (a, b) = s.merge_pending.unwrap();
                row(
                    st.red("⇅"),
                    &s.id,
                    st.dim(&format!("yours: {a} · theirs: {b}")),
                )
            })
            .collect(),
    );
    section(
        &mut out,
        "UPDATES FROM MAIN",
        from_main.len(),
        bit_core::cmds!("main has snaps this lane doesn't · {BIT} lane merge main"),
        from_main
            .iter()
            .map(|u| {
                let detail = match &u.error {
                    Some(e) => e.clone(),
                    None if u.lane_ahead > 0 => format!(
                        "main is ahead by {} snap{} · diverged (yours: {})",
                        u.main_ahead,
                        if u.main_ahead == 1 { "" } else { "s" },
                        u.lane_ahead
                    ),
                    None => format!(
                        "main is ahead by {} snap{}",
                        u.main_ahead,
                        if u.main_ahead == 1 { "" } else { "s" }
                    ),
                };
                row(st.magenta("⇣"), &u.id, st.dim(&detail))
            })
            .collect(),
    );
    section(
        &mut out,
        "SNAPPED",
        snapped.len(),
        bit_core::cmds!("{BIT} tag --snapped"),
        snapped
            .iter()
            .map(|s| row(st.cyan("◆"), &s.id, st.dim("head is a snap, tag pending")))
            .collect(),
    );
    section(
        &mut out,
        "SOFT-TAGGED",
        soft_tagged.len(),
        bit_core::cmds!("{BIT} tag --persist"),
        soft_tagged
            .iter()
            .map(|s| {
                row(
                    st.cyan("◇"),
                    &s.id,
                    st.dim("its next version is recorded, the tag pending"),
                )
            })
            .collect(),
    );
    let mut issue_rows: Vec<String> = issues
        .iter()
        .map(|s| {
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
            row(st.red("✖"), &s.id, what.join(" · "))
        })
        .collect();
    for cy in &report.circular {
        issue_rows.push(format!(
            "   {} {}",
            st.red("✖"),
            format!(
                "circular dependencies: {}",
                cy.iter().map(|i| name(i)).collect::<Vec<_>>().join(" → ")
            )
        ));
    }
    let issues_hint = if report.circular.is_empty() {
        ""
    } else {
        bit_core::cmds!("{BIT} deps circular shows the cycles")
    };
    section(
        &mut out,
        "ISSUES",
        issue_rows.len(),
        issues_hint,
        issue_rows,
    );
    let cycle_rows: Vec<String> = report
        .allowed_cycles
        .iter()
        .map(|cy| {
            format!(
                "   {} {}",
                st.dim("↻"),
                st.dim(&cy.iter().map(|i| name(i)).collect::<Vec<_>>().join(" → "))
            )
        })
        .collect();
    section(
        &mut out,
        "CYCLES",
        cycle_rows.len(),
        "Python allows them; their units are tagged together",
        cycle_rows,
    );
    section(
        &mut out,
        "NEW VERSIONS TO IMPORT",
        to_import.len(),
        bit_core::cmds!("{BIT} import"),
        to_import
            .iter()
            .map(|s| {
                row(
                    st.cyan("↓"),
                    &s.id,
                    st.dim(&format!(
                        "{} isn't in the local scope yet",
                        if s.version.is_empty() {
                            "its version"
                        } else {
                            s.version.as_str()
                        }
                    )),
                )
            })
            .collect(),
    );
    section(
        &mut out,
        "INVALID",
        invalid.len(),
        "",
        invalid
            .iter()
            .map(|s| row(st.red("✖"), &s.id, st.dim(invalid_reason(s))))
            .collect(),
    );
    section(
        &mut out,
        "DURING MERGE",
        report.during_merge.len(),
        if report.lane_merge {
            bit_core::cmds!("{BIT} snap completes it · {BIT} lane merge-abort")
        } else {
            bit_core::cmds!("{BIT} snap completes it · {BIT} merge --abort")
        },
        report
            .during_merge
            .iter()
            .map(|i| row(st.yellow("⋯"), i, String::new()))
            .collect(),
    );
    section(
        &mut out,
        "UNAVAILABLE ON MAIN",
        unavailable.len(),
        bit_core::cmds!("{BIT} checkout reset"),
        unavailable
            .iter()
            .map(|s| row(st.yellow("⚠"), &s.id, String::new()))
            .collect(),
    );
    // legacy's "soft-removed components locally" and "components deleted on the remote"
    section(
        &mut out,
        "SOFT-REMOVED COMPONENTS LOCALLY",
        removed_local.len(),
        if on_lane {
            bit_core::cmds!("{BIT} snap persists them · {BIT} recover undoes")
        } else {
            bit_core::cmds!("{BIT} snap/tag persists them · {BIT} recover undoes")
        },
        removed_local
            .iter()
            .map(|s| {
                row(
                    st.yellow("✕"),
                    &s.id,
                    st.dim(&format!(
                        "soft-removed · the next {} records the deletion",
                        if on_lane { "snap" } else { "snap/tag" }
                    )),
                )
            })
            .collect(),
    );
    section(
        &mut out,
        "DELETED ON THE REMOTE",
        removed_remote.len(),
        bit_core::cmds!("{BIT} remove · {BIT} recover"),
        removed_remote
            .iter()
            .map(|s| row(st.yellow("✕"), &s.id, st.dim("deleted on the remote")))
            .collect(),
    );

    // auto-tag: a compact per-scope bar unless --all
    if !auto_tag.is_empty() {
        if opts.all {
            section(
                &mut out,
                if on_lane {
                    "WILL AUTO-SNAP"
                } else {
                    "WILL AUTO-TAG"
                },
                auto_tag.len(),
                "dependents of modified components",
                auto_tag
                    .iter()
                    .map(|s| row(st.dim("⟳"), &s.id, String::new()))
                    .collect(),
            );
        } else {
            out.push_str(&format!(
                "\n {} {}  {}\n",
                st.bold(if on_lane {
                    "WILL AUTO-SNAP"
                } else {
                    "WILL AUTO-TAG"
                }),
                st.dim(&auto_tag.len().to_string()),
                st.dim("dependents of modified components · --all to list")
            ));
            let mut by_scope: Vec<(String, usize)> = Vec::new();
            for s in &auto_tag {
                match by_scope.iter_mut().find(|(sc, _)| *sc == s.id.scope) {
                    Some((_, n)) => *n += 1,
                    None => by_scope.push((s.id.scope.clone(), 1)),
                }
            }
            by_scope.sort_by(|a, b| b.1.cmp(&a.1));
            let max = by_scope.first().map(|x| x.1).unwrap_or(1);
            for (sc, n) in by_scope.iter().take(4) {
                let bar = "█".repeat(((n * 24) / max).max(1));
                out.push_str(&format!(
                    "   {:<24} {} {}\n",
                    truncate(sc, 24),
                    st.dim(&bar),
                    n
                ));
            }
        }
    }
    if !warned.is_empty() {
        if opts.warnings {
            section(
                &mut out,
                "WARNINGS",
                warned.len(),
                "",
                warned
                    .iter()
                    .map(|s| {
                        row(
                            st.yellow("⚠"),
                            &s.id,
                            st.dim(
                                &s.warnings
                                    .iter()
                                    .map(|w| issue_name(w))
                                    .collect::<Vec<_>>()
                                    .join(" · "),
                            ),
                        )
                    })
                    .collect(),
            );
        } else {
            let mut kinds: Vec<(&str, usize)> = Vec::new();
            for s in &warned {
                for w in &s.warnings {
                    match kinds.iter_mut().find(|(k, _)| k == w) {
                        Some((_, n)) => *n += 1,
                        None => kinds.push((w, 1)),
                    }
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

    // next step
    let next = if !issues.is_empty() || !invalid.is_empty() {
        "fix the issues above"
    } else if !to_import.is_empty() {
        bit_core::cmds!("{BIT} import")
    } else if !report.during_merge.is_empty() {
        bit_core::cmds!("resolve any conflicts, then {BIT} snap")
    } else if !diverged.is_empty() {
        bit_core::cmds!("{BIT} merge")
    } else if (!changed.is_empty() || !new.is_empty()) && on_lane {
        bit_core::cmds!("{BIT} snap")
    } else if !changed.is_empty() || !new.is_empty() {
        bit_core::cmds!("{BIT} tag   or   {BIT} snap")
    } else if !dep_updates.is_empty() && on_lane {
        bit_core::cmds!("{BIT} snap   (records the dependency updates)")
    } else if !dep_updates.is_empty() {
        bit_core::cmds!("{BIT} tag   (records the dependency updates)")
    } else if !removed_local.is_empty() && on_lane {
        bit_core::cmds!("{BIT} snap   (records the deletion)")
    } else if !removed_local.is_empty() {
        bit_core::cmds!("{BIT} tag   (records the deletion)")
    } else if !exportable.is_empty() {
        bit_core::cmds!("{BIT} export")
    } else if !behind.is_empty() {
        bit_core::cmds!("{BIT} checkout head")
    } else if !from_main.is_empty() {
        bit_core::cmds!("{BIT} lane merge main")
    } else {
        ""
    };
    if !next.is_empty() {
        out.push_str(&format!("\n {} {}\n", st.dim("next ›"), st.bold(next)));
    }
    out
}

/// Truncate a string that may contain ANSI escapes to `max` visible chars.
fn truncate_visible(s: &str, max: usize) -> String {
    if vlen(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut n = 0;
    let mut in_esc = false;
    for c in s.chars() {
        if in_esc {
            out.push(c);
            if c == 'm' {
                in_esc = false;
            }
            continue;
        }
        if c == '\x1b' {
            in_esc = true;
            out.push(c);
            continue;
        }
        if n + 1 >= max {
            out.push('…');
            break;
        }
        out.push(c);
        n += 1;
    }
    if s.contains('\x1b') {
        out.push_str("\x1b[0m");
    }
    out
}

fn short(v: &str) -> String {
    if bit_core::hash::is_hash(v) {
        v[..7].to_string()
    } else {
        v.to_string()
    }
}

fn staged_summary(versions: &[String]) -> String {
    let tags: Vec<&String> = versions
        .iter()
        .filter(|v| !bit_core::hash::is_hash(v))
        .collect();
    let snaps = versions.len() - tags.len();
    let mut parts: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
    if snaps > 0 {
        parts.push(format!("{snaps} snap{}", if snaps == 1 { "" } else { "s" }));
    }
    parts.join(", ")
}

/// One-line summary of why a component is modified.
fn modified_summary(s: &ComponentStatus, _verbose: bool) -> String {
    let mut parts = Vec::new();
    match s.file_changes.len() {
        0 => {}
        1 => parts.push(match &s.file_changes[0] {
            FileChange::Added(p) => format!("+{p}"),
            FileChange::Removed(p) => format!("-{p}"),
            FileChange::Modified(p) => p.clone(),
        }),
        n => parts.push(format!("{n} files")),
    }
    let mut deps: Vec<String> = Vec::new();
    let mut other = std::collections::BTreeSet::new();
    let mut env_changed = false;
    for r in &s.modified_reasons {
        let (label, rest) = r.split_once(": ").unwrap_or((r.as_str(), ""));
        if label.contains("ependencies") && label != "extensionDependencies" {
            deps.push(rest.to_string());
        } else if label == "extensionDependencies" {
            other.insert("env/aspects");
        } else if label == "config" && rest.ends_with("teambit.envs/envs") {
            env_changed = true;
        } else if label == "config" {
            other.insert("config");
        } else if label.starts_with("main file") {
            other.insert("main file");
        }
    }
    if env_changed {
        let env = s.issues.env.as_deref().unwrap_or("?");
        parts.push(format!("env → {}", env.split('@').next().unwrap_or(env)));
        other.remove("env/aspects");
        // dependency changes follow from the new env's policy
        if !deps.is_empty() {
            parts.push(format!(
                "{} dep change{}",
                deps.len(),
                if deps.len() == 1 { "" } else { "s" }
            ));
        }
    } else if let Some(first) = deps.first() {
        let more = if deps.len() > 1 {
            format!("  (+{} more)", deps.len() - 1)
        } else {
            String::new()
        };
        parts.push(format!("deps {first}{more}"));
    }
    parts.extend(other.into_iter().map(String::from));
    parts.join(" · ")
}

/// The dependency changes of a dependency-only modification, compactly: `+name@1.0.0`, `name 1.0 → 2.0`, `-name`.
pub(crate) fn dependency_summary(s: &ComponentStatus) -> String {
    let mut items: Vec<String> = Vec::new();
    for r in &s.modified_reasons {
        let Some((label, rest)) = r.split_once(": ") else {
            continue;
        };
        if !label.contains("ependencies") {
            continue;
        }
        let compact = |id: &str| -> String {
            // drop the scope of component ids for brevity: scope/name@v → name@v
            match id.split_once('/') {
                Some((scope, name)) if scope.contains('.') => name.to_string(),
                _ => id.to_string(),
            }
        };
        let item = if let Some(x) = rest.strip_prefix("+ ") {
            format!("+{}", compact(x))
        } else if let Some(x) = rest.strip_prefix("- ") {
            format!("-{}", compact(x))
        } else if let Some(x) = rest.strip_prefix("~ ") {
            compact(x)
        } else {
            continue;
        };
        // a version bump appears as -old/+new of the same id: merge into "id old → new"
        items.push(item);
    }
    // (paired first, then listed in order: a removal listed before its addition is still one bump)
    let mut pair: Vec<Option<String>> = vec![None; items.len()];
    let mut used = vec![false; items.len()];
    for i in 0..items.len() {
        let Some(added) = items[i].strip_prefix('+') else {
            continue;
        };
        let (aid, aver) = added.rsplit_once('@').unwrap_or((added, ""));
        if let Some(j) = (0..items.len()).find(|&j| {
            !used[j]
                && j != i
                && items[j]
                    .strip_prefix('-')
                    .is_some_and(|r| r.rsplit_once('@').map_or(r, |(id, _)| id) == aid)
        }) {
            let old = items[j].rsplit_once('@').map(|(_, v)| v).unwrap_or("");
            pair[i] = Some(format!("{aid} {} → {aver}", short(old)));
            used[i] = true;
            used[j] = true;
        }
    }
    let mut merged: Vec<String> = Vec::new();
    for i in 0..items.len() {
        match &pair[i] {
            Some(m) => merged.push(m.clone()),
            None if used[i] => {}
            None => merged.push(items[i].clone()),
        }
    }
    // the same change under two labels (an env is both a devDependency and an extension dependency): once
    let mut seen = std::collections::HashSet::new();
    merged.retain(|m| seen.insert(m.clone()));
    let shown: Vec<String> = merged.iter().take(2).cloned().collect();
    let more = if merged.len() > 2 {
        format!("  (+{} more)", merged.len() - 2)
    } else {
        String::new()
    };
    if shown.is_empty() {
        "policy/overrides".into()
    } else {
        format!("{}{more}", shown.join(" · "))
    }
}

pub(crate) fn issue_name(t: &str) -> &'static str {
    match t {
        "MissingPackagesDependenciesOnFs" => "missing packages",
        "MissingManuallyConfiguredPackages" => "configured packages not installed",
        "RelativeComponentsAuthored" => "relative import into",
        "UndeclaredDependencies" => "imports undeclared in its manifest",
        "SelfReference" => "imports itself",
        "MergeConfigHasConflict" => "config conflicts in merge-conflict",
        "PinnedDependencies" => "workspace dependency pinned by config",
        "DeprecatedDependencies" => "uses a deprecated component",
        "NonLoadedEnv" => "env not installed",
        "MissingDists" => "not compiled",
        "MissingLinksFromNodeModulesToSrc" => "not linked",
        "DuplicateComponentAndPackage" => "also a dependency in workspace.jsonc",
        "ImportNonMainFiles" => "imports a non-main file",
        "RemovedDependencies" => "uses a deleted component",
        "RemovedEnv" => "its env was deleted",
        "CircularDependencies" => "circular dependencies with",
        "MissingDependenciesOnFs" => "imports files that don't exist",
        "UntrackedDependencies" => "imports untracked files",
        "MainFileRemoved" => "main file removed",
        _ => "issue",
    }
}

pub(crate) fn invalid_reason(s: &ComponentStatus) -> &'static str {
    if s.missing_dir {
        "directory is missing"
    } else if s.import_pending {
        bit_core::cmds!("objects missing ({BIT} import)")
    } else if s.ignored_dir {
        "all files are ignored"
    } else {
        "main file is missing"
    }
}

/// An error's text on one line (its causes joined), for a status line.
pub fn one_line_reason(e: &str) -> String {
    e.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The verdicts of the components TypeScript judged after the status was shown (Windows' live status: `judging`), as
/// rows under it - for a terminal the status no longer fits in, where it can't be redrawn in place.
#[cfg(windows)]
pub fn judged_rows(
    report: &StatusReport,
    judging: &std::collections::BTreeSet<ComponentId>,
    st: &Style,
) -> String {
    let scopes: std::collections::BTreeSet<&str> = report
        .components
        .iter()
        .map(|s| s.id.scope.as_str())
        .collect();
    let common = (scopes.len() == 1)
        .then(|| scopes.iter().next().map(|s| s.to_string()))
        .flatten();
    let name = |id: &ComponentId| {
        if common.as_deref() == Some(id.scope.as_str()) {
            id.name.clone()
        } else {
            id.to_string()
        }
    };
    let mut out = format!("\n {}\n", st.bold("API"));
    for id in judging {
        let changes = report.api.as_ref().and_then(|a| a.get(id));
        let verdict = match changes.map(|c| bit_core::api::bump(c)) {
            Some("major") => st.red("⚠ breaking"),
            Some("review") => st.yellow("? api review"),
            Some("minor") => st.green("+ api feature"),
            Some(_) if changes.is_some_and(|c| !c.is_empty()) => st.dim("api compatible"),
            Some(_) => st.dim("no api change"),
            None => st.yellow("API not checked"),
        };
        out.push_str(&format!("   {} {}  {verdict}\n", st.yellow("●"), name(id)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_env_bump_listed_as_a_dev_and_an_extension_dependency_is_summarized_once() {
        let s = ComponentStatus {
            modified_reasons: [
                "devDependencies: - teambit.react/react-env@6.0.35",
                "devDependencies: + teambit.react/react-env@6.0.36",
                "extensionDependencies: - teambit.react/react-env@6.0.35",
                "extensionDependencies: + teambit.react/react-env@6.0.36",
            ]
            .map(String::from)
            .to_vec(),
            ..Default::default()
        };
        assert_eq!(dependency_summary(&s), "react-env 6.0.35 → 6.0.36");
    }
}
