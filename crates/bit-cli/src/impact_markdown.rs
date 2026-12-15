//! `bitx impact` as GitHub-flavored Markdown: what `impact --markdown` prints, and what `ci run` puts in the pull
//! request's comment, its check run and the job summary. One renderer, so a reviewer reads the same report
//! wherever it shows up.
//!
//! The report is written for a pull request page, not a terminal: a status line first, then a table of the API
//! changes, then who's affected (the consumer repositories named, each use linked to its line; Bit Cloud's
//! dependents by scope), then the signatures. Long lists fold into `<details>`, nothing is drawn with ASCII, and the
//! few emoji mark verdicts, which read the same in light and dark themes and on a phone.
//!
//! Everything taken from code (names, signatures, reasons) is escaped for where it goes: a table cell's `|`, a code
//! span holding backticks, a `<T>` that would otherwise be swallowed as an HTML tag.

use bit_core::api::{ApiChange, BREAKING, COMPATIBLE, FEATURE, INTERNAL, REVIEW};
use bit_core::consumers::{ConsumerReport, Use};
use bit_core::impact::Impact;

/// The worst API change of a report, in the order a release must care about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// no public API change (or only internal ones)
    None,
    Compatible,
    Feature,
    Review,
    Breaking,
}

impl Level {
    fn of(verdict: &str) -> Level {
        match verdict {
            BREAKING => Level::Breaking,
            REVIEW => Level::Review,
            FEATURE => Level::Feature,
            COMPATIBLE => Level::Compatible,
            _ => Level::None,
        }
    }
}

/// The worst change of the report.
pub fn level(r: &Impact) -> Level {
    r.api_changes
        .values()
        .flatten()
        .map(|c| Level::of(&c.verdict))
        .max()
        .unwrap_or(Level::None)
}

/// How the report is laid out where it goes.
pub struct Options<'a> {
    /// a component's Bit Cloud page, when it has one
    pub component_url: Option<&'a dyn Fn(&str) -> Option<String>>,
    /// uses, dependents and scopes listed before the rest fold away
    pub top: usize,
    /// API changes in the table before the rest fold away
    pub rows: usize,
    /// the sections' heading (`####` under a comment's own heading)
    pub heading: &'a str,
    /// whether the dependents were looked up: without, "nothing uses them" can't be said
    pub dependents: bool,
    /// what a tag (or the merge) bumping by the API gives each unit (`bit_core::snap::api_tag_preview`): the Bump
    /// column says that - the release type applied and the versions - rather than the verdict's bump alone
    pub next: Option<&'a std::collections::BTreeMap<String, bit_core::snap::TagPreview>>,
    /// "N components changed …, with no public API change" when nothing's API changed: off where what changed isn't
    /// released (a pull request whose merge tags nothing says that instead)
    pub changed_line: bool,
    /// the seeds merging records as deletions: not counted as changed "with no public API change" (their whole API
    /// is removed; the caller says so)
    pub deleted: Option<&'a std::collections::BTreeSet<String>>,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Options {
            component_url: None,
            top: 5,
            rows: 10,
            heading: "####",
            dependents: true,
            next: None,
            changed_line: true,
            deleted: None,
        }
    }
}

/// What a tag bumping by the API gives each unit of the report: the Bump column's versions.
pub fn tag_previews(
    ws: &bit_core::workspace::Workspace,
    r: &Impact,
) -> std::collections::BTreeMap<String, bit_core::snap::TagPreview> {
    let bumps: std::collections::BTreeMap<String, &str> = r
        .api_changes
        .iter()
        .filter(|(_, c)| !c.is_empty())
        .map(|(id, c)| (id.clone(), bit_core::api::bump(c)))
        .collect();
    bit_core::snap::api_tag_preview(ws, &bumps)
}

/// Why the API changes couldn't be worked out, when they couldn't: the report says the API wasn't checked.
pub fn api_error(r: &Impact) -> Option<&str> {
    r.types.as_ref().and_then(|t| t.api_error.as_deref())
}

impl Options<'_> {
    fn url(&self, id: &str) -> Option<String> {
        self.component_url.and_then(|f| f(bare(id)))
    }

    /// `id` as a link to its Bit Cloud page when it has one, else as code.
    fn component(&self, id: &str, label: &str) -> String {
        match self.url(id) {
            Some(u) => format!("[{}]({u})", code(label)),
            None => code(label),
        }
    }
}

/// Units' Bit Cloud pages: `https://bit.cloud/<org>/<scope>/<name>` for a unit whose scope is an organization's
/// (`org.scope`) and goes to Bit Cloud (no remote of its own in the workspace's scope), each scope looked up once. A
/// workspace unit that was never exported has no page yet: no link.
pub fn cloud_links(ws: &bit_core::workspace::Workspace) -> impl Fn(&str) -> Option<String> {
    let domain = bit_core::remote::GlobalConfig::load().cloud_domain();
    let scope_path = ws.scope_path.clone();
    let unexported: std::collections::HashSet<String> = ws
        .bitmap()
        .map(|b| {
            b.entries
                .iter()
                .filter(|e| e.is_new())
                .map(|e| e.id().to_string())
                .collect()
        })
        .unwrap_or_default();
    let seen: std::cell::RefCell<std::collections::HashMap<String, bool>> = Default::default();
    move |id: &str| {
        let id = bare(id);
        if unexported.contains(id) {
            return None;
        }
        let (scope, name) = id.split_once('/')?;
        let (owner, scope_name) = scope.split_once('.')?;
        let hub = *seen
            .borrow_mut()
            .entry(scope.to_string())
            .or_insert_with(|| {
                matches!(
                    bit_core::export::resolve_target_in(&scope_path, scope),
                    Ok(bit_core::export::Target::Hub)
                )
            });
        hub.then(|| format!("https://{domain}/{owner}/{scope_name}/{name}"))
    }
}

/// The id without its version.
fn bare(id: &str) -> &str {
    id.split('@').next().unwrap_or(id)
}

/// `4 more uses`: a fold's summary.
fn more(n: usize, word: &str) -> String {
    format!("{n} more {word}{}", if n == 1 { "" } else { "s" })
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

// ------------------------------------------------------------------------------------------------------------------
// escaping

/// `s` on one line as a code span: fenced by more backticks than any run in it, padded when it starts or ends with
/// one, so a name or signature holding backticks still renders as written.
pub fn code(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut longest = 0;
    let mut run = 0;
    for c in s.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    let pad = if s.starts_with('`') || s.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{s}{pad}{fence}")
}

/// Prose that may hold code spans (a reason: "required parameter `sep` added"), on one line: the spans kept as
/// they are, and outside them what Markdown or HTML would take for markup escaped (`<T>`, `*`, a lone backtick).
pub fn text(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '`' {
            let n = chars[i..].iter().take_while(|&&x| x == '`').count();
            // the closing run of exactly as many backticks
            let mut j = i + n;
            let mut close = None;
            while j < chars.len() {
                if chars[j] == '`' {
                    let m = chars[j..].iter().take_while(|&&x| x == '`').count();
                    if m == n {
                        close = Some(j);
                        break;
                    }
                    j += m;
                } else {
                    j += 1;
                }
            }
            match close {
                Some(j) => {
                    out.extend(&chars[i..j + n]);
                    i = j + n;
                }
                None => {
                    for _ in 0..n {
                        out.push_str("\\`");
                    }
                    i += n;
                }
            }
            continue;
        }
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '*' | '_' | '[' | ']' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
        i += 1;
    }
    out
}

/// A table cell: its pipes escaped (GitHub splits cells at a bare `|`, even inside a code span).
fn cell(s: &str) -> String {
    s.replace('|', "\\|")
}

/// `md` as plain text (a check run's title): code spans' backticks and escapes dropped.
pub fn plain(md: &str) -> String {
    md.replace("\\`", "\u{0}")
        .replace('`', "")
        .replace('\u{0}', "`")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace('\\', "")
}

/// A fenced block of `lang` holding `body`: the fence longer than any backtick run in it.
pub(crate) fn fenced(lang: &str, body: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in body.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{lang}\n{}\n{fence}\n", body.trim_end_matches('\n'))
}

/// A folded block: `summary`, then `body` once opened.
fn details(summary: &str, body: &str) -> String {
    format!(
        "<details><summary>{summary}</summary>\n\n{}\n\n</details>\n\n",
        body.trim_end()
    )
}

// ------------------------------------------------------------------------------------------------------------------
// the report

/// What a change is, in a reader's words: its reason, else its kind and change (`function removed`).
fn what(c: &ApiChange) -> String {
    match &c.reason {
        Some(r) if !r.is_empty() => text(r),
        _ => text(&format!("{} {}", c.kind, c.change)),
    }
}

fn verdict_cell(v: &str) -> &'static str {
    match v {
        BREAKING => "🔴 breaking",
        REVIEW => "⚠️ review",
        FEATURE => "🟢 feature",
        INTERNAL => "⚪ internal",
        _ => "✅ compatible",
    }
}

/// The version bump a component's changes call for.
fn bump_cell(changes: &[ApiChange]) -> &'static str {
    match bit_core::api::bump(changes) {
        "major" => "**major**",
        "review" => "minor or major",
        "minor" => "minor",
        _ => "patch",
    }
}

/// The Bump column: what a tag (or the merge) bumping by the API does - the release type it applies and the
/// versions (`2.0.88 → 3.0.0`), with why it differs from the verdict's bump (below 1.0 the minor is the major; a
/// type change to review goes in as a feature). Without a preview, the verdict's bump.
fn bump_cell_for(changes: &[ApiChange], preview: Option<&bit_core::snap::TagPreview>) -> String {
    let Some(p) = preview else {
        return bump_cell(changes).to_string();
    };
    let label = if p.release == "major" {
        "**major**".to_string()
    } else {
        p.release.clone()
    };
    let versions = match (&p.from, &p.to) {
        (Some(f), Some(t)) => format!(" · {f} → {t}"),
        (None, Some(t)) => format!(" · {t}"),
        _ => String::new(),
    };
    let below_one = p.asked != p.release;
    let why = match (bit_core::api::bump(changes), below_one) {
        ("review", true) => " (to review: bumped as a feature; 0.x: a feature bumps the patch)",
        ("review", false) => " (to review: bumped as a feature)",
        ("major", true) => " (0.x: a breaking change bumps the minor)",
        ("minor", true) => " (0.x: a feature bumps the patch)",
        _ => "",
    };
    format!("{label}{versions}{why}")
}

/// The report's one line: how many public API changes, then the ones that need attention and the bump they call
/// for - `✅ No public API changes`, `🟢 2 API changes · 2 features (minor)`, `⚠️ 2 API changes · 1 to review`,
/// `🔴 3 API changes · 1 breaking (major)`.
#[cfg(test)]
pub fn headline(r: &Impact) -> String {
    headline_with(r, None)
}

/// The headline, its bump what the tag does (`next`, the Bump column's previews) when that differs from the
/// verdict's: below 1.0 a feature bumps the patch - `🟢 1 API change · 1 feature (patch, 0.x)`.
pub fn headline_with(
    r: &Impact,
    next: Option<&std::collections::BTreeMap<String, bit_core::snap::TagPreview>>,
) -> String {
    if api_error(r).is_some() {
        return "⚠️ API not checked".into();
    }
    let public: Vec<&ApiChange> = r
        .api_changes
        .values()
        .flatten()
        .filter(|c| c.verdict != INTERNAL)
        .collect();
    let count = |v: &str| public.iter().filter(|c| c.verdict == v).count();
    let total = plural(public.len(), "API change");
    // the largest release the tag applies to the changed components, and whether a 0.x reading lowered one
    let rank = |r: &str| match r {
        "major" => 3,
        "minor" => 2,
        _ => 1,
    };
    let applied = next.and_then(|n| {
        let ps: Vec<&bit_core::snap::TagPreview> = r
            .api_changes
            .iter()
            .filter(|(_, c)| c.iter().any(|c| c.verdict != INTERNAL))
            .filter_map(|(id, _)| n.get(id.as_str()))
            .collect();
        let top = ps
            .iter()
            .map(|p| p.release.as_str())
            .max_by_key(|r| rank(r))?;
        Some((top.to_string(), ps.iter().any(|p| p.asked != p.release)))
    });
    let bump = |verdict: &str| match &applied {
        Some((top, below_one)) if top != verdict => {
            format!("({top}{})", if *below_one { ", 0.x" } else { "" })
        }
        _ => format!("({verdict})"),
    };
    match level(r) {
        Level::Breaking => format!(
            "🔴 {total} · {} breaking {}",
            count(BREAKING),
            bump("major")
        ),
        Level::Review => format!("⚠️ {total} · {} to review", count(REVIEW)),
        Level::Feature => format!(
            "🟢 {total} · {} {}",
            plural(count(FEATURE), "feature"),
            bump("minor")
        ),
        Level::Compatible => format!("✅ {total} · compatible {}", bump("patch")),
        Level::None => "✅ No public API changes".into(),
    }
}

/// `bitx impact --markdown`: the headline as the heading, then the report.
pub fn document(r: &Impact, o: &Options) -> String {
    let mut md = format!("### {}\n\n", headline_with(r, o.next));
    md.push_str(&body(r, o));
    md
}

/// The report under a heading of the caller's: the API changes, who's affected, the signatures.
pub fn body(r: &Impact, o: &Options) -> String {
    let mut md = api_section(r, o);
    md.push_str(&affected(r, o));
    md.push_str(&signatures(r));
    md
}

/// Each component's changes, worst component first, worst change first.
fn ordered(r: &Impact) -> Vec<(&String, Vec<&ApiChange>)> {
    let mut comps: Vec<(&String, Vec<&ApiChange>)> = r
        .api_changes
        .iter()
        .map(|(id, cs)| {
            let mut v: Vec<&ApiChange> = cs.iter().collect();
            v.sort_by(|a, b| {
                bit_core::api::verdict_rank(&b.verdict)
                    .cmp(&bit_core::api::verdict_rank(&a.verdict))
                    .then(a.name.cmp(&b.name))
            });
            (id, v)
        })
        .collect();
    let worst = |cs: &[&ApiChange]| {
        cs.iter()
            .map(|c| bit_core::api::verdict_rank(&c.verdict))
            .max()
            .unwrap_or(0)
    };
    comps.sort_by(|a, b| worst(&b.1).cmp(&worst(&a.1)).then(a.0.cmp(b.0)));
    comps
}

fn api_section(r: &Impact, o: &Options) -> String {
    let since = r
        .base
        .as_deref()
        .map(|b| format!(" · since {}", code(b)))
        .unwrap_or_default();
    let mut md = String::new();
    if r.api_changes.is_empty() {
        // (not when the API couldn't be checked: that's said instead)
        let changed = r
            .seeds
            .iter()
            .filter(|id| o.deleted.is_none_or(|d| !d.contains(*id)))
            .count();
        if changed > 0 && api_error(r).is_none() && o.changed_line {
            let since = r
                .base
                .as_deref()
                .map(|b| format!(" since {}", code(b)))
                .unwrap_or_default();
            md.push_str(&format!(
                "{} changed{since}, with no public API change.\n\n",
                plural(changed, "component")
            ));
        }
    } else {
        md.push_str(&format!("{} API changes{since}\n\n", o.heading));
        let head = "| Component | Change | Verdict | Bump |\n|---|---|---|---|\n";
        let mut rows: Vec<String> = Vec::new();
        for (id, changes) in ordered(r) {
            let owned: Vec<ApiChange> = changes.iter().map(|c| (*c).clone()).collect();
            for (i, c) in changes.iter().enumerate() {
                let (comp, bump) = if i == 0 {
                    (
                        o.component(id, bare(id)),
                        bump_cell_for(&owned, o.next.and_then(|n| n.get(id.as_str()))),
                    )
                } else {
                    (String::new(), String::new())
                };
                rows.push(format!(
                    "| {} | {} | {} | {bump} |\n",
                    cell(&comp),
                    cell(&format!("{} {}", code(&c.name), what(c))),
                    verdict_cell(&c.verdict)
                ));
            }
        }
        md.push_str(head);
        for row in rows.iter().take(o.rows) {
            md.push_str(row);
        }
        md.push('\n');
        if rows.len() > o.rows {
            md.push_str(&details(
                &more(rows.len() - o.rows, "change"),
                &format!("{head}{}", rows[o.rows..].concat()),
            ));
        }
    }
    md.push_str(&types_notes(r));
    md
}

/// What the verdicts rest on, and what couldn't be compared.
fn types_notes(r: &Impact) -> String {
    let mut md = String::new();
    // nothing found because nothing could be compared: not "no API change"
    if let Some(why) = api_error(r) {
        md.push_str(&format!(
            "> ⚠️ API not checked: {}\n\n",
            text(why.lines().next().unwrap_or(why))
        ));
    }
    let reviews = r
        .api_changes
        .values()
        .flatten()
        .filter(|c| c.verdict == REVIEW)
        .count();
    if let Some(t) = &r.types {
        let line = if t.ran && reviews == 0 && !r.api_changes.is_empty() {
            Some(format!(
                "Types checked by the workspace's TypeScript {}",
                t.version
            ))
        } else if t.ran && reviews > 0 {
            Some(format!(
                "Type changes judged by the workspace's TypeScript {} · {} left to review",
                t.version, reviews
            ))
        } else if reviews > 0 {
            Some(format!(
                "{} left to review: syntax only{}",
                plural(reviews, "type change"),
                t.skipped
                    .as_deref()
                    .map(|w| format!(" ({})", crate::component_cmds::typescript_why(w)))
                    .unwrap_or_default()
            ))
        } else {
            None
        };
        if let Some(l) = line {
            md.push_str(&format!("<sub>{}</sub>\n\n", text(&l)));
        }
        let n: usize = t.uncompared.values().map(Vec::len).sum();
        if n > 0 {
            let list: Vec<String> = t
                .uncompared
                .iter()
                .take(3)
                .map(|(id, names)| {
                    format!(
                        "{} ({})",
                        code(bare(id)),
                        names
                            .iter()
                            .take(4)
                            .map(|x| code(x))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })
                .collect();
            md.push_str(&format!(
                "> ⚠️ {} with inferred types {} compared: {}\n\n",
                plural(n, "export"),
                if n == 1 { "wasn't" } else { "weren't" },
                list.join(", ")
            ));
        }
        for (id, why) in &t.partial {
            md.push_str(&format!(
                "> ⚠️ {}: API {} ({})\n\n",
                code(bare(id)),
                bit_core::api::NOT_FULLY_ANALYSED,
                text(why)
            ));
        }
    }
    md
}

/// Who's affected: the consumer repositories named, use by use, then the dependents by scope.
fn affected(r: &Impact, o: &Options) -> String {
    let mut parts: Vec<String> = r.consumers.iter().map(|c| consumer(c, o)).collect();
    if o.dependents {
        if let Some(d) = dependents(r, o) {
            parts.push(d);
        }
    }
    if parts.is_empty() {
        return String::new();
    }
    format!("{} Affected\n\n{}", o.heading, parts.concat())
}

/// A repository (or package) named with `--repo` / `--package`: once, with its worst verdict and its uses
/// (`🔴 Breaks acme/storefront · 3 uses`), then a line per reason with its uses' locations, in full and linked to
/// their lines.
fn consumer(c: &ConsumerReport, o: &Options) -> String {
    let name = match &c.web {
        Some(w) => format!(
            "[{}]({w})",
            text(
                w.split_once("://")
                    .map(|(_, x)| x.split_once('/').map(|(_, p)| p).unwrap_or(x))
                    .unwrap_or(w)
            )
        ),
        None => code(&c.target),
    };
    if let Some(e) = &c.error {
        return format!("⚠️ **{name}** couldn't be read: {}\n\n", text(e));
    }
    if c.uses.is_empty() {
        return if c.imports_nothing() {
            format!("✅ **{name}** doesn't import what changed\n\n")
        } else {
            // (TypeScript's files when syntax saw no import: a package reached under another name)
            let n = if c.files_safe > 0 {
                c.files_safe
            } else {
                c.typescript.as_ref().map_or(0, |t| t.checked)
            };
            format!(
                "✅ **{name}** is safe: {} {}, none of what changed\n\n",
                if n == 1 {
                    "1 file uses".to_string()
                } else {
                    format!("{n} files use")
                },
                c.the_packages()
            )
        };
    }
    // the repository once, with its worst verdict and every use; then one line per reason, what breaks first
    let mut groups: Vec<(&str, &str, &str, Vec<&Use>)> = Vec::new();
    for u in &c.uses {
        match groups
            .iter_mut()
            .find(|(v, e, n, _)| *v == u.verdict && *e == u.export && *n == u.note)
        {
            Some(g) => g.3.push(u),
            None => groups.push((&u.verdict, &u.export, &u.note, vec![u])),
        }
    }
    groups.sort_by_key(|(v, _, _, _)| *v != "breaks");
    let breaks = c.uses.iter().any(|u| u.verdict == "breaks");
    let mixed = breaks && c.uses.iter().any(|u| u.verdict != "breaks");
    let (mark, verb) = if breaks {
        ("🔴", "Breaks")
    } else {
        ("⚠️", "May break")
    };
    let mut md = format!(
        "{mark} **{verb} {name}** · {}\n\n",
        plural(c.uses.len(), "use")
    );
    const LOCATIONS: usize = 5;
    let items: Vec<String> = groups
        .into_iter()
        .map(|(verdict, export, note, mut uses)| {
            uses.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
            let at: Vec<String> = uses
                .iter()
                .map(|u| {
                    let label = format!("{}:{}", u.file, u.line);
                    match c.line_url(&u.file, u.line) {
                        Some(url) => format!("[{}]({url})", code(&label)),
                        None => code(&label),
                    }
                })
                .collect();
            // the reason names what changed; a note that doesn't is prefixed with it
            let reason = if note.contains(&format!("`{export}`")) {
                text(note)
            } else {
                format!("{}: {}", code(export), text(note))
            };
            let lead = if mixed {
                format!(
                    "{} ",
                    if verdict == "breaks" {
                        "🔴"
                    } else {
                        "⚠️"
                    }
                )
            } else {
                String::new()
            };
            let mut line = format!(
                "- {lead}{reason} · {}: {}",
                plural(uses.len(), "use"),
                at.iter()
                    .take(LOCATIONS)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if at.len() > LOCATIONS {
                line.push_str(&format!(
                    " <details><summary>{}</summary>{}</details>",
                    more(at.len() - LOCATIONS, "use"),
                    at[LOCATIONS..].join(", ")
                ));
            }
            line.push('\n');
            line
        })
        .collect();
    for i in items.iter().take(o.top) {
        md.push_str(i);
    }
    md.push('\n');
    if items.len() > o.top {
        md.push_str(&details(
            &more(items.len() - o.top, "reason"),
            &items[o.top..].concat(),
        ));
    }
    if !c.unreadable.is_empty() {
        md.push_str(&format!(
            "<sub>{} couldn't be parsed: {}</sub>\n\n",
            plural(c.unreadable.len(), "file"),
            c.unreadable
                .iter()
                .take(3)
                .map(|f| code(f))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    md
}

/// The units that depend on the changes, by scope: the changes' own scope, the rest of its organization, other
/// organizations. Bit Cloud's when it was asked, the workspace's otherwise.
fn dependents(r: &Impact, o: &Options) -> Option<String> {
    let source = if r.remote && r.remote_error.is_none() {
        "Bit Cloud"
    } else {
        "Workspace"
    };
    let mut md = String::new();
    if r.total == 0 {
        if r.seeds.is_empty() {
            return None;
        }
        md.push_str(&format!(
            "**{source}** · nothing outside these changes uses them\n\n"
        ));
    } else {
        md.push_str(&format!(
            "**{source}** · {} {} these changes\n\n",
            plural(r.total, "component"),
            if r.total == 1 { "uses" } else { "use" }
        ));
        let mut groups: Vec<(String, &[String])> = Vec::new();
        if !r.components.is_empty() {
            groups.push((
                format!("{} (your scope)", code(&r.lane_scope)),
                &r.components,
            ));
        }
        for s in &r.scopes {
            groups.push((code(&s.id), &s.component_ids));
        }
        for a in &r.accounts {
            groups.push((
                format!("{} (another organization)", code(&a.id)),
                &a.component_ids,
            ));
        }
        let item = |(label, ids): &(String, &[String])| {
            let mut names: Vec<&str> = ids.iter().map(|i| bare(i)).collect();
            names.sort();
            let shown: Vec<String> = names
                .iter()
                .take(o.top)
                .map(|id| o.component(id, id.split_once('/').map(|(_, n)| n).unwrap_or(id)))
                .collect();
            let more = if names.len() > o.top {
                format!(" +{} more", names.len() - o.top)
            } else {
                String::new()
            };
            format!("- {label} · {}: {}{more}\n", names.len(), shown.join(", "))
        };
        let items: Vec<String> = groups.iter().map(item).collect();
        for i in items.iter().take(o.top) {
            md.push_str(i);
        }
        md.push('\n');
        if items.len() > o.top {
            md.push_str(&details(
                &more(items.len() - o.top, "scope"),
                &items[o.top..].concat(),
            ));
        }
    }
    if r.public_only && r.remote_error.is_none() {
        md.push_str("<sub>Not logged in to Bit Cloud: dependents in private scopes aren't included.</sub>\n\n");
    }
    if r.remote_error.is_some() {
        md.push_str("<sub>Bit Cloud wasn't reached: the workspace's dependents only.</sub>\n\n");
    }
    Some(md)
}

/// The signatures that changed, as diffs, folded: what a reviewer checks once the table says what to look at.
fn signatures(r: &Impact) -> String {
    const MAX: usize = 25;
    let mut blocks: Vec<String> = Vec::new();
    for (id, changes) in ordered(r) {
        for c in changes
            .iter()
            .filter(|c| c.before.is_some() || c.after.is_some())
        {
            let mut diff = String::new();
            // (the same text, another type - changed through a declaration it names: written once, unchanged)
            let same = c.before.is_some() && c.before == c.after;
            for (sign, sig) in if same {
                vec![(" ", &c.after)]
            } else {
                vec![("-", &c.before), ("+", &c.after)]
            } {
                for l in sig.iter().flat_map(|s| s.lines()) {
                    diff.push_str(&format!("{sign} {l}\n"));
                }
            }
            blocks.push(format!(
                "{} · {}\n\n{}",
                code(bare(id)),
                code(&c.name),
                fenced("diff", &diff)
            ));
        }
    }
    if blocks.is_empty() {
        return String::new();
    }
    let n = blocks.len();
    let mut body = blocks
        .iter()
        .take(MAX)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    if n > MAX {
        body.push_str(&format!("\n… {} more (`bitx impact --details`)\n", n - MAX));
    }
    details(&format!("Signature changes ({n})"), &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bit_core::consumers::ConsumerReport;
    use bit_core::impact::ImpactEntity;
    use std::collections::BTreeMap;

    fn ch(
        name: &str,
        change: &str,
        verdict: &str,
        before: Option<&str>,
        after: Option<&str>,
        reason: Option<&str>,
    ) -> ApiChange {
        ApiChange {
            name: name.into(),
            kind: "function".into(),
            change: change.into(),
            before: before.map(String::from),
            after: after.map(String::from),
            verdict: verdict.into(),
            reason: reason.map(String::from),
            probe: false,
        }
    }

    fn base(changes: Vec<(&str, Vec<ApiChange>)>) -> Impact {
        let api_changes: BTreeMap<String, Vec<ApiChange>> = changes
            .into_iter()
            .map(|(id, c)| (id.to_string(), c))
            .collect();
        let seeds = api_changes.keys().cloned().collect::<Vec<_>>();
        Impact {
            seeds: if seeds.is_empty() {
                vec!["acme.shop/cart".into()]
            } else {
                seeds
            },
            lane_scope: "acme.shop".into(),
            base: Some("main".into()),
            api_changes,
            ..Default::default()
        }
    }

    fn cloud(id: &str) -> Option<String> {
        let (scope, name) = id.split_once('/')?;
        let (owner, scope) = scope.split_once('.')?;
        Some(format!("https://bit.cloud/{owner}/{scope}/{name}"))
    }

    fn render(r: &Impact) -> String {
        document(
            r,
            &Options {
                component_url: Some(&cloud),
                ..Default::default()
            },
        )
    }

    /// The rendered report against its golden file (`BITX_UPDATE_GOLDEN=1` writes them).
    fn golden(name: &str, md: &str) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata")
            .join("impact-markdown")
            .join(format!("{name}.md"));
        if std::env::var_os("BITX_UPDATE_GOLDEN").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, md).unwrap();
            return;
        }
        let want = std::fs::read_to_string(&path).unwrap_or_else(|_| {
            panic!(
                "no golden file {} (BITX_UPDATE_GOLDEN=1 writes it)",
                path.display()
            )
        });
        assert_eq!(
            md,
            want,
            "{name}: the rendered report differs from {} (BITX_UPDATE_GOLDEN=1 rewrites it)",
            path.display()
        );
    }

    /// The Bump column from the tag's preview: the release type applied and the versions, with why it differs from
    /// the verdict's bump - what the merge tags, below 1.0 too.
    #[test]
    fn bump_column_says_what_the_merge_tags() {
        let preview =
            |asked: &str, release: &str, from: &str, to: &str| bit_core::snap::TagPreview {
                asked: asked.into(),
                release: release.into(),
                from: Some(from.into()),
                to: Some(to.into()),
                deleted: false,
            };
        let breaking = vec![ch(
            "f",
            "removed",
            BREAKING,
            None,
            None,
            Some("export removed"),
        )];
        let feature = vec![ch("g", "added", FEATURE, None, None, None)];
        let review = vec![ch("h", "changed", REVIEW, None, None, Some("type changed"))];
        assert_eq!(
            bump_cell_for(
                &breaking,
                Some(&preview("major", "minor", "0.1.26", "0.2.0"))
            ),
            "minor · 0.1.26 → 0.2.0 (0.x: a breaking change bumps the minor)"
        );
        assert_eq!(
            bump_cell_for(
                &feature,
                Some(&preview("minor", "patch", "0.1.26", "0.1.27"))
            ),
            "patch · 0.1.26 → 0.1.27 (0.x: a feature bumps the patch)"
        );
        assert_eq!(
            bump_cell_for(
                &breaking,
                Some(&preview("major", "major", "2.0.88", "3.0.0"))
            ),
            "**major** · 2.0.88 → 3.0.0"
        );
        assert_eq!(
            bump_cell_for(&review, Some(&preview("minor", "minor", "2.0.88", "2.1.0"))),
            "minor · 2.0.88 → 2.1.0 (to review: bumped as a feature)"
        );
        assert_eq!(bump_cell_for(&review, None), "minor or major");
        // the API not checked: never "no public API changes"
        let mut r = base(vec![]);
        r.types = Some(bit_core::api::TypesPass {
            api_error: Some("acme.shop/cart@1.0.0: its version is missing".into()),
            ..Default::default()
        });
        assert_eq!(headline(&r), "⚠️ API not checked");
        assert!(
            body(&r, &Options::default()).contains("API not checked: acme.shop/cart@1.0.0"),
            "{}",
            body(&r, &Options::default())
        );
    }

    #[test]
    fn no_changes() {
        let r = base(vec![]);
        assert_eq!(level(&r), Level::None);
        assert_eq!(headline(&r), "✅ No public API changes");
        golden("no-changes", &render(&r));
    }

    #[test]
    fn feature_only() {
        let r = base(vec![(
            "acme.shop/cart",
            vec![
                ch(
                    "applyCoupon",
                    "added",
                    FEATURE,
                    None,
                    Some("export function applyCoupon(code: string): void"),
                    None,
                ),
                ch(
                    "Cart.clear",
                    "added",
                    FEATURE,
                    None,
                    Some("clear(): void"),
                    None,
                ),
            ],
        )]);
        assert_eq!(headline(&r), "🟢 2 API changes · 2 features (minor)");
        golden("feature-only", &render(&r));
    }

    /// The headline's bump is what the merge tags, as the Bump column says: below 1.0 a feature is a patch.
    #[test]
    fn the_headline_bump_matches_the_bump_column() {
        let preview = |asked: &str, release: &str| bit_core::snap::TagPreview {
            asked: asked.into(),
            release: release.into(),
            from: Some("0.0.2".into()),
            to: Some("0.0.3".into()),
            deleted: false,
        };
        let r = base(vec![(
            "acme.shop/cart",
            vec![ch(
                "applyCoupon",
                "added",
                FEATURE,
                None,
                Some("export function applyCoupon(code: string): void"),
                None,
            )],
        )]);
        let next: BTreeMap<String, bit_core::snap::TagPreview> =
            [("acme.shop/cart".to_string(), preview("minor", "patch"))]
                .into_iter()
                .collect();
        assert_eq!(
            headline_with(&r, Some(&next)),
            "🟢 1 API change · 1 feature (patch, 0.x)"
        );
        let next: BTreeMap<String, bit_core::snap::TagPreview> =
            [("acme.shop/cart".to_string(), preview("minor", "minor"))]
                .into_iter()
                .collect();
        assert_eq!(
            headline_with(&r, Some(&next)),
            "🟢 1 API change · 1 feature (minor)"
        );
        let r = base(vec![(
            "acme.shop/cart",
            vec![ch(
                "f",
                "removed",
                BREAKING,
                None,
                None,
                Some("export removed"),
            )],
        )]);
        let next: BTreeMap<String, bit_core::snap::TagPreview> =
            [("acme.shop/cart".to_string(), preview("major", "minor"))]
                .into_iter()
                .collect();
        assert_eq!(
            headline_with(&r, Some(&next)),
            "🔴 1 API change · 1 breaking (minor, 0.x)"
        );
    }

    #[test]
    fn review() {
        let r = base(vec![(
            "acme.shop/cart",
            vec![ch(
                "total",
                "changed",
                REVIEW,
                Some("export const total: (items: Item[]) => number"),
                Some("export const total: (items: Item[]) => bigint"),
                Some("type changed: number → bigint"),
            )],
        )]);
        assert_eq!(headline(&r), "⚠️ 1 API change · 1 to review");
        golden("review", &render(&r));
    }

    #[test]
    fn breaking() {
        let mut r = base(vec![
            (
                "acme.shop/cart",
                vec![
                    ch(
                        "formatPrice",
                        "changed",
                        BREAKING,
                        Some("export function formatPrice(amount: number): string"),
                        Some(
                            "export function formatPrice(amount: number, currency: string): string",
                        ),
                        Some("required parameter `currency` added"),
                    ),
                    ch(
                        "applyCoupon",
                        "added",
                        FEATURE,
                        None,
                        Some("export function applyCoupon(code: string): void"),
                        None,
                    ),
                ],
            ),
            (
                "acme.shop/price",
                vec![ch(
                    "legacyTotal",
                    "removed",
                    BREAKING,
                    Some("export function legacyTotal(): number"),
                    None,
                    Some("export removed"),
                )],
            ),
        ]);
        r.total = 3;
        r.remote = true;
        r.components = vec!["acme.shop/checkout".into()];
        r.scopes = vec![ImpactEntity {
            id: "acme.billing".into(),
            count: 2,
            component_ids: vec![
                "acme.billing/invoice@1.0.0".into(),
                "acme.billing/receipt".into(),
            ],
        }];
        assert_eq!(level(&r), Level::Breaking);
        assert_eq!(headline(&r), "🔴 3 API changes · 2 breaking (major)");
        golden("breaking", &render(&r));
        assert_eq!(plain("`a` b &lt;T&gt; \\* c"), "a b <T> * c");
    }

    fn drone(uses: Vec<Use>) -> ConsumerReport {
        ConsumerReport {
            target: "https://github.com/acme/drone".into(),
            kind: "repo".into(),
            files_using: 2,
            files_safe: 1,
            uses,
            commit: Some("0123456789abcdef".into()),
            web: Some("https://github.com/acme/drone".into()),
            ..Default::default()
        }
    }

    fn use_(file: &str, line: usize, export: &str, verdict: &str, note: &str) -> Use {
        Use {
            file: file.into(),
            line,
            package: "@acme/shop.price".into(),
            export: export.into(),
            verdict: verdict.into(),
            note: note.into(),
        }
    }

    #[test]
    fn with_repo_uses() {
        let mut r = base(vec![(
            "acme.shop/price",
            vec![ch(
                "legacyTotal",
                "removed",
                BREAKING,
                Some("export function legacyTotal(): number"),
                None,
                Some("export removed"),
            )],
        )]);
        r.consumers = vec![
            drone(vec![
                use_(
                    "src/order.ts",
                    3,
                    "legacyTotal",
                    "breaks",
                    "`legacyTotal` was removed",
                ),
                use_(
                    "src/order.ts",
                    14,
                    "legacyTotal",
                    "breaks",
                    "`legacyTotal` was removed",
                ),
            ]),
            ConsumerReport {
                target: "../storefront".into(),
                kind: "repo".into(),
                files_using: 0,
                ..Default::default()
            },
            ConsumerReport {
                target: "git@example.com:acme/private.git".into(),
                kind: "repo".into(),
                error: Some("couldn't clone git@example.com:acme/private.git".into()),
                ..Default::default()
            },
        ];
        golden("repo-uses", &render(&r));
    }

    #[test]
    fn one_changed_package_is_said_in_the_singular() {
        let mut r = base(vec![(
            "acme.shop/price",
            vec![ch("total", "added", FEATURE, None, None, None)],
        )]);
        let safe = |packages: usize| ConsumerReport {
            target: "../drone".into(),
            kind: "repo".into(),
            files_using: 3,
            files_safe: 3,
            packages,
            ..Default::default()
        };
        r.consumers = vec![safe(1)];
        assert!(
            render(&r).contains("is safe: 3 files use the package, none of what changed"),
            "{}",
            render(&r)
        );
        r.consumers = vec![safe(2)];
        assert!(
            render(&r).contains("is safe: 3 files use the packages, none of what changed"),
            "{}",
            render(&r)
        );
    }

    #[test]
    fn with_many_uses_folding() {
        let mut r = base(vec![(
            "acme.shop/price",
            vec![ch(
                "legacyTotal",
                "removed",
                BREAKING,
                None,
                None,
                Some("export removed"),
            )],
        )]);
        let uses: Vec<Use> = (1..=9)
            .map(|i| {
                use_(
                    &format!("src/f{i}.ts"),
                    i * 10,
                    "legacyTotal",
                    if i % 3 == 0 { "review" } else { "breaks" },
                    "`legacyTotal` was removed",
                )
            })
            .collect();
        r.consumers = vec![drone(uses)];
        r.total = 9;
        r.remote = true;
        r.scopes = (1..=7)
            .map(|i| ImpactEntity {
                id: format!("acme.s{i}"),
                count: 7,
                component_ids: (1..=7).map(|j| format!("acme.s{i}/c{j}")).collect(),
            })
            .collect();
        let md = render(&r);
        assert!(md.contains("🔴 **Breaks [acme/drone](https://github.com/acme/drone)** · 9 uses\n\n- 🔴 `legacyTotal` was removed · 6 uses: "), "{md}");
        assert!(
            md.contains(" <details><summary>1 more use</summary>[`src/f8.ts:80`]"),
            "{md}"
        );
        assert!(
            md.contains("- ⚠️ `legacyTotal` was removed · 3 uses: "),
            "{md}"
        );
        assert_eq!(
            md.matches("acme/drone](").count(),
            1,
            "the repository once: {md}"
        );
        assert!(
            md.contains("<details><summary>2 more scopes</summary>"),
            "{md}"
        );
        assert!(md.contains("+2 more"), "{md}");
        golden("many-uses", &md);
        // a long table folds too
        let many: Vec<ApiChange> = (0..14)
            .map(|i| ch(&format!("f{i:02}"), "added", FEATURE, None, None, None))
            .collect();
        let md = render(&base(vec![("acme.shop/cart", many)]));
        assert!(md.contains("<details><summary>4 more changes</summary>\n\n| Component | Change | Verdict | Bump |"), "{md}");
    }

    #[test]
    fn escaping() {
        let r = base(vec![(
            "acme.shop/types",
            vec![
                ch(
                    "Box<T>",
                    "changed",
                    BREAKING,
                    Some("export type Box<T> = { value: T | null }"),
                    Some("export type Box<T, U> = { value: T | U }"),
                    Some("type parameter `U` added without a default to Box<T>"),
                ),
                ch(
                    "tick`s",
                    "added",
                    FEATURE,
                    None,
                    Some("export const tick`s = `a` | `b`"),
                    Some("a | b * c [x]"),
                ),
            ],
        )]);
        let md = render(&r);
        // a pipe never splits a cell, generics aren't eaten as HTML, backticks stay inside their span
        assert!(
            md.contains("`Box<T>` type parameter `U` added without a default to Box&lt;T&gt;"),
            "{md}"
        );
        assert!(md.contains("``tick`s`` a \\| b \\* c \\[x\\]"), "{md}");
        assert!(
            md.contains("- export type Box<T> = { value: T | null }"),
            "inside a diff block nothing is escaped: {md}"
        );
        assert_eq!(code("`a`"), "`` `a` ``");
        assert_eq!(
            text("a `b` <c> lone ` tick"),
            "a `b` &lt;c&gt; lone \\` tick"
        );
        golden("escaping", &md);
    }
}
