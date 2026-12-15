//! `bitx list`: components grouped by namespace, with state, env, dependency counts and age.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use bit_core::models::{ComponentId, ModelComponent};
use bit_core::repo::Repository;
use bit_core::status::{status as compute_status, ComponentStatus};
use bit_core::workspace::Workspace;
use globset::{Glob, GlobSetBuilder};
use serde_json::json;

use crate::pretty::Style;

#[derive(Default)]
pub struct ListOptions {
    pub patterns: Vec<String>,
    pub env: Option<String>,
    pub scope: Option<String>,
    pub changed: bool,
    pub outdated: bool,
    pub new: bool,
    pub sort: Option<String>,
    pub json: bool,
    /// every component in the local scope (imported dependencies too), not the workspace's
    pub local_scope: bool,
    /// only components of this namespace (`ui`, or with wildcards `*/ui`)
    pub namespace: Option<String>,
    /// only the ids (`scope/name@version`) as a JSON array (legacy's `list --ids`)
    pub ids: bool,
}

struct Row<'a> {
    st: &'a ComponentStatus,
    env: Option<String>,
    uses: usize,
    used_by: usize,
    staged: Option<usize>,
    latest_local: Option<String>,
}

pub fn list(opts: ListOptions) -> Result<()> {
    // `bitx list <remote-scope>` (legacy): the scope's components on main, as the remote lists them
    // (more patterns after it filter the scope's components)
    if let Some(scope) = opts.patterns.first() {
        let remote = bit_core::remote::Remote::new();
        let looks_like_scope = !scope.contains(['/', '*', '?', '{', '['])
            && (scope.contains('.') || remote.is_configured_remote(scope));
        if looks_like_scope {
            if opts.local_scope || opts.scope.is_some() {
                anyhow::bail!("The --local-scope and --scope flags cannot be used when listing a remote scope.");
            }
            let filters: Vec<String> = opts.patterns[1..]
                .iter()
                .cloned()
                .chain(namespace_pattern(opts.namespace.as_deref()))
                .collect();
            return list_remote(&remote, scope, &filters, opts.json);
        }
    }
    let ws = Workspace::find(&std::env::current_dir()?)?;
    if opts.local_scope {
        return list_local_scope(&ws, opts.namespace.as_deref(), opts.json);
    }
    let started = std::time::Instant::now();
    let report = compute_status(&ws)?;
    let elapsed = started.elapsed();
    let repo = Repository::open(&ws.scope_path).ok();

    // dependents inside the workspace
    let ids: HashSet<&ComponentId> = report.components.iter().map(|c| &c.id).collect();
    let mut used_by: HashMap<&ComponentId, usize> = HashMap::new();
    for c in &report.components {
        let env = c
            .issues
            .env
            .as_deref()
            .map(|e| ComponentId::parse(e.split('@').next().unwrap_or(e)).0);
        let mut seen = HashSet::new();
        for d in &c.fs_component_deps {
            if Some(d) != env.as_ref() && ids.contains(d) && seen.insert(d) {
                if let Some(k) = ids.get(d) {
                    *used_by.entry(*k).or_default() += 1;
                }
            }
        }
    }
    let staged: HashMap<&ComponentId, usize> = report
        .staged
        .iter()
        .map(|s| (&s.id, s.versions.len()))
        .collect();

    let matcher = if opts.patterns.is_empty() {
        None
    } else {
        let mut b = GlobSetBuilder::new();
        for p in opts.patterns.iter().flat_map(|p| p.split(',')) {
            let p = p.trim();
            b.add(Glob::new(p)?);
            // `ui` should match `ui/**` too
            if !p.contains('*') {
                b.add(Glob::new(&format!("{}/**", p.trim_end_matches('/')))?);
            }
        }
        Some(b.build()?)
    };

    // on a lane, a component's local version is its lane head; components the current lane (or main) doesn't have
    // aren't listed
    let bitmap = ws.bitmap()?;
    let lane_heads: HashMap<ComponentId, String> = match (
        &repo,
        bitmap
            .lane_id()
            .and_then(|l| bit_core::heads::LaneId::parse(&l)),
    ) {
        (Some(r), Some(l)) => bit_core::heads::Lane::load(r, &l)
            .ok()
            .flatten()
            .map(|l| l.components)
            .unwrap_or_default(),
        _ => HashMap::new(),
    };
    let lane_only: HashSet<ComponentId> = bitmap
        .entries
        .iter()
        .filter(|e| !e.is_available_on_current_lane())
        .map(|e| e.id())
        .collect();
    let remote_latest = remote_versions(&report.components, opts.outdated);
    let mut rows: Vec<Row> = Vec::new();
    for c in &report.components {
        // deleted locally (bitx delete): not listed (legacy)
        if c.locally_removed || lane_only.contains(&c.id) {
            continue;
        }
        let env = c
            .issues
            .env
            .clone()
            .or_else(|| c.stored_env.clone())
            .map(|e| e.split('@').next().unwrap_or(&e).to_string());
        if let Some(m) = &matcher {
            if !m.is_match(&c.id.name) && !m.is_match(c.id.to_string()) {
                continue;
            }
        }
        if let Some(want) = &opts.env {
            if !env.as_deref().is_some_and(|e| e.contains(want.as_str())) {
                continue;
            }
        }
        if let Some(sc) = &opts.scope {
            if !c.id.scope.contains(sc.as_str()) {
                continue;
            }
        }
        if opts.changed && !c.is_modified() {
            continue;
        }
        // behind: a newer version known locally, or one the remote has that the local scope doesn't
        let remote_ahead = remote_latest.get(&c.id).is_some_and(|v| {
            repo.as_ref()
                .and_then(|r| ModelComponent::load(r, &c.id).ok().flatten())
                .is_none_or(|m| m.resolve(v).is_none())
        });
        if opts.outdated && c.outdated_to.is_none() && !remote_ahead {
            continue;
        }
        if opts.new && !c.is_new {
            continue;
        }
        let env_id = env.as_deref().map(|e| ComponentId::parse(e).0);
        let uses = c
            .fs_component_deps
            .iter()
            .filter(|d| Some(*d) != env_id.as_ref())
            .collect::<HashSet<_>>()
            .len();
        let latest_local = repo
            .as_ref()
            .and_then(|r| ModelComponent::load(r, &c.id).ok().flatten())
            .and_then(|m| match lane_heads.get(&c.id) {
                Some(h) => Some(m.display_version(h)),
                None => m
                    .head()
                    .map(|h| m.display_version(&h))
                    .or_else(|| m.latest_tag().map(|(t, _)| t)),
            });
        rows.push(Row {
            st: c,
            env,
            uses,
            used_by: used_by.get(&c.id).copied().unwrap_or(0),
            staged: staged.get(&c.id).copied(),
            latest_local,
        });
    }

    // --ids (legacy): the ids with their workspace versions, a one-line JSON array (an indented one with --json)
    if opts.ids {
        let ids: Vec<String> = rows
            .iter()
            .map(|r| {
                if r.st.is_new || r.st.version.is_empty() {
                    r.st.id.to_string()
                } else {
                    format!("{}@{}", r.st.id, r.st.version)
                }
            })
            .collect();
        if ids.is_empty() && !opts.json {
            println!("found 0 components");
        } else if opts.json {
            println!("{}", serde_json::to_string_pretty(&ids)?);
        } else {
            println!("{}", serde_json::to_string(&ids)?);
        }
        return Ok(());
    }

    if opts.json {
        let out: Vec<_> = rows
            .iter()
            .map(|r| {
                let c = r.st;
                json!({
                    "id": c.id.to_string(),
                    "localVersion": r.latest_local.clone().unwrap_or_else(|| if c.is_new { "N/A".into() } else { c.version.clone() }),
                    "deprecated": c.deprecated,
                    "currentVersion": if c.is_new { "N/A".to_string() } else { c.version.clone() },
                    "remoteVersion": remote_latest.get(&c.id).or(c.outdated_to.as_ref()).cloned().unwrap_or_else(|| "N/A".into()),
                    "env": r.env,
                    "uses": r.uses,
                    "usedBy": r.used_by,
                    "changed": c.has_own_changes(),
                    "dependencyUpdate": c.is_dependency_update_only(),
                    "new": c.is_new,
                    "stagedVersions": r.staged.unwrap_or(0),
                    "versionDate": c.version_date,
                    "author": c.version_author,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    let st = Style::detect();
    print!(
        "{}",
        render(&ws, &rows, report.components.len(), elapsed, &opts, &st)
    );
    Ok(())
}

fn render(
    ws: &Workspace,
    rows: &[Row],
    total: usize,
    elapsed: Duration,
    opts: &ListOptions,
    st: &Style,
) -> String {
    let mut out = String::new();
    let scopes: std::collections::BTreeSet<&str> =
        rows.iter().map(|r| r.st.id.scope.as_str()).collect();
    let common_scope = (scopes.len() == 1)
        .then(|| scopes.iter().next().unwrap().to_string())
        .filter(|s| !s.is_empty());
    let envs: std::collections::BTreeSet<&str> =
        rows.iter().filter_map(|r| r.env.as_deref()).collect();

    // header
    let name = ws
        .root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut left = format!(
        " {} {} {}",
        st.bold(bit_core::cmds!("{BIT} list")),
        st.dim("·"),
        st.cyan(&name)
    );
    if let Some(sc) = &common_scope {
        left.push_str(&format!(" {} {}", st.dim("·"), sc));
    }
    let count = if rows.len() == total {
        format!("{total} components")
    } else {
        format!("{} of {total} components", rows.len())
    };
    let right = st.dim(&format!(
        "{count} · {} envs · {} ms",
        envs.len(),
        elapsed.as_millis()
    ));
    let pad = st
        .width
        .saturating_sub(vlen(&left) + vlen(&right) + 1)
        .max(2);
    out.push_str(&format!("{left}{}{right}\n", " ".repeat(pad)));
    if rows.is_empty() {
        out.push_str(&format!("\n {}\n", st.dim("no components match")));
        return out;
    }

    // what a row's name shows: strip the common scope, and the group's namespace when grouped
    let flat = opts.sort.as_deref().is_some_and(|s| s != "name");
    let full_name = |id: &ComponentId| -> String {
        match &common_scope {
            Some(sc) if id.scope == *sc => id.name.clone(),
            _ => id.to_string(),
        }
    };
    // one scope: group by namespace and show leaf names; several scopes: group by scope, show full names
    let by_scope = common_scope.is_none();
    let group_of = |id: &ComponentId| -> String {
        if by_scope {
            return id.scope.clone();
        }
        let n = full_name(id);
        match n.rsplit_once('/') {
            Some((ns, _)) => ns.to_string(),
            None => String::new(),
        }
    };
    let leaf = |id: &ComponentId| -> String {
        if flat {
            return full_name(id);
        }
        if by_scope {
            return id.name.clone();
        }
        let n = full_name(id);
        n.rsplit_once('/').map(|(_, l)| l.to_string()).unwrap_or(n)
    };

    let env_short = |e: &str| -> String { e.rsplit('/').next().unwrap_or(e).to_string() };
    let ver_text = |r: &Row| -> String {
        let c = r.st;
        if c.is_new {
            return "new".into();
        }
        short(&c.version)
    };
    let name_w = rows
        .iter()
        .map(|r| leaf(&r.st.id).chars().count())
        .max()
        .unwrap_or(10)
        .clamp(12, 44);
    let ver_w = rows
        .iter()
        .map(|r| ver_text(r).chars().count())
        .max()
        .unwrap_or(5)
        .max(7);
    let next_w = rows
        .iter()
        .map(|r| {
            r.st.outdated_to
                .as_deref()
                .map(|v| short(v).chars().count() + 2)
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(0);
    let env_w = rows
        .iter()
        .filter_map(|r| r.env.as_deref())
        .map(|e| env_short(e).chars().count())
        .max()
        .unwrap_or(3)
        .clamp(3, 22);

    let header = format!(
        "     {:<name_w$}  {:<ver_w$}{}  {:<env_w$}  {:>4}  {:>7}  {}",
        "NAME",
        "VERSION",
        " ".repeat(next_w),
        "ENV",
        "USES",
        "USED BY",
        "UPDATED"
    );
    out.push_str(&format!("\n{}\n", st.dim(&header)));

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let render_row = |r: &Row| -> String {
        let c = r.st;
        let (badge, name_paint): (String, fn(&Style, &str) -> String) = if c.has_own_changes() {
            (st.yellow("●"), |s, t| s.yellow(t))
        } else if c.is_dependency_update_only() {
            (st.blue("◌"), |s, t| s.blue(t))
        } else if c.is_new {
            (st.green("+"), |s, t| s.green(t))
        } else if r.staged.is_some() {
            (st.cyan("↑"), |s, t| s.cyan(t))
        } else if c.outdated_to.is_some() {
            (st.magenta("↓"), |_, t| t.to_string())
        } else if c.deprecated {
            (st.dim("⊘"), |s, t| s.dim(t))
        } else if !c.issue_list().is_empty() {
            (st.red("✖"), |_, t| t.to_string())
        } else {
            (" ".into(), |_, t| t.to_string())
        };
        let n = truncate(&leaf(&c.id), name_w);
        let ver = format!("{:<ver_w$}", ver_text(r));
        let ver = if c.is_new { st.green(&ver) } else { ver };
        let next = match &c.outdated_to {
            Some(v) => st.magenta(&format!("{:<next_w$}", format!("→ {}", short(v)))),
            None => " ".repeat(next_w),
        };
        let env = r.env.as_deref().map(env_short).unwrap_or_default();
        let env = st.dim(&format!("{:<env_w$}", truncate(&env, env_w)));
        let uses = if r.uses == 0 {
            st.dim(&format!("{:>4}", "·"))
        } else {
            format!("{:>4}", r.uses)
        };
        let used_by = if r.used_by == 0 {
            st.dim(&format!("{:>7}", "·"))
        } else {
            st.bold(&format!("{:>7}", r.used_by))
        };
        let age = c.version_date.map(|d| ago(now_ms - d)).unwrap_or_default();
        let mut extra = String::new();
        if let Some(n) = r.staged {
            extra.push_str(&st.cyan(&format!("  ↑{n}")));
        }
        format!(
            "   {badge} {}  {ver}{next}  {env}  {uses}  {used_by}  {}{extra}",
            name_paint(st, &format!("{n:<name_w$}")),
            st.dim(&age)
        )
    };

    if flat {
        let mut sorted: Vec<&Row> = rows.iter().collect();
        match opts.sort.as_deref() {
            Some("date") => {
                sorted.sort_by_key(|r| std::cmp::Reverse(r.st.version_date.unwrap_or(0)))
            }
            Some("dependents") | Some("used-by") => {
                sorted.sort_by_key(|r| std::cmp::Reverse(r.used_by))
            }
            Some("uses") => sorted.sort_by_key(|r| std::cmp::Reverse(r.uses)),
            _ => {}
        }
        for r in sorted {
            out.push_str(&render_row(r));
            out.push('\n');
        }
    } else {
        let mut groups: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
        for r in rows {
            groups.entry(group_of(&r.st.id)).or_default().push(r);
        }
        for (g, mut members) in groups {
            members.sort_by(|a, b| bit_core::collate::locale_compare(&a.st.id.name, &b.st.id.name));
            let title = if g.is_empty() {
                "(root)".to_string()
            } else if by_scope {
                g.clone()
            } else {
                format!("{g}/")
            };
            out.push_str(&format!(
                " {} {}\n",
                st.bold(&title),
                st.dim(&members.len().to_string())
            ));
            for r in members {
                out.push_str(&render_row(r));
                out.push('\n');
            }
        }
    }

    // footer: env breakdown + legend of the badges in use
    let mut env_counts: BTreeMap<String, usize> = BTreeMap::new();
    for r in rows {
        *env_counts
            .entry(r.env.clone().unwrap_or_else(|| "(none)".into()))
            .or_default() += 1;
    }
    let mut env_counts: Vec<(String, usize)> = env_counts.into_iter().collect();
    env_counts.sort_by(|a, b| b.1.cmp(&a.1));
    let max = env_counts.first().map(|e| e.1).unwrap_or(1);
    out.push_str(&format!("\n {}\n", st.bold("ENVS")));
    for (e, n) in env_counts.iter().take(6) {
        let bar = "█".repeat(((n * 24) / max).max(1));
        out.push_str(&format!(
            "   {:<34} {} {}\n",
            truncate(e, 34),
            st.dim(&bar),
            n
        ));
    }
    if env_counts.len() > 6 {
        out.push_str(&format!(
            "   {}\n",
            st.dim(&format!("+ {} more", env_counts.len() - 6))
        ));
    }
    let mut legend = Vec::new();
    let any = |f: &dyn Fn(&Row) -> bool| rows.iter().any(f);
    if any(&|r| r.st.has_own_changes()) {
        legend.push(format!("{} changed", st.yellow("●")));
    }
    if any(&|r| r.st.is_dependency_update_only()) {
        legend.push(format!("{} dependency update", st.blue("◌")));
    }
    if any(&|r| r.st.is_new) {
        legend.push(format!("{} new", st.green("+")));
    }
    if any(&|r| r.staged.is_some()) {
        legend.push(format!("{} to export", st.cyan("↑")));
    }
    if any(&|r| r.st.outdated_to.is_some()) {
        legend.push(format!("{} behind", st.magenta("↓")));
    }
    if any(&|r| r.st.deprecated) {
        legend.push(format!("{} deprecated", st.dim("⊘")));
    }
    if !legend.is_empty() {
        out.push_str(&format!("\n {}\n", legend.join("   ")));
    }
    out
}

pub(crate) fn ago(ms: i64) -> String {
    let s = ms / 1000;
    match s {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s if s < 86_400 * 14 => format!("{}d ago", s / 86_400),
        s if s < 86_400 * 60 => format!("{}w ago", s / (86_400 * 7)),
        s if s < 86_400 * 365 => format!("{}mo ago", s / (86_400 * 30)),
        s => format!("{}y ago", s / (86_400 * 365)),
    }
}

pub(crate) fn short(v: &str) -> String {
    if bit_core::hash::is_hash(v) {
        v[..7].to_string()
    } else {
        v.to_string()
    }
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub(crate) fn vlen(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if c == 'm' {
                esc = false;
            }
        } else if c == '\x1b' {
            esc = true;
        } else {
            n += 1;
        }
    }
    n
}

/// A remote scope's components (main only: lane-only ones aren't listed, nor deleted ones). The JSON rows are
/// legacy's (list-template.ts toJsonComponent): `localVersion` the scope's latest version, `currentVersion` and
/// `remoteVersion` not known for a remote listing.
fn list_remote(
    remote: &bit_core::remote::Remote,
    scope: &str,
    filters: &[String],
    json_out: bool,
) -> Result<()> {
    let mut comps = remote.list_with_versions(scope, None)?;
    if let Some(m) = name_matcher(filters)? {
        comps.retain(|(id, _, _)| m.is_match(&id.name) || m.is_match(id.to_string()));
    }
    comps.sort_by(|a, b| a.0.cmp(&b.0));
    if json_out {
        let out: Vec<serde_json::Value> = comps
            .iter()
            .map(|(id, deprecated, version)| {
                let local = if version.is_empty() { "<new>" } else { version.as_str() };
                serde_json::json!({ "id": id.to_string(), "localVersion": local, "deprecated": deprecated, "currentVersion": "N/A", "remoteVersion": "N/A" })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let st = crate::pretty::Style::detect();
    println!(
        " {} {}",
        st.bold(scope),
        st.dim(&format!("{} components", comps.len()))
    );
    for (id, deprecated, _) in &comps {
        println!(
            "   {}{}",
            id,
            if *deprecated {
                st.yellow("  deprecated")
            } else {
                String::new()
            }
        );
    }
    Ok(())
}

/// legacy's `--namespace`: as given with wildcards, else the namespace's components (`ui` → `ui/**`)
fn namespace_pattern(namespace: Option<&str>) -> Option<String> {
    let ns = namespace?.trim_end_matches('/');
    Some(if ns.contains(['*', '?']) {
        ns.to_string()
    } else {
        format!("{ns}/**")
    })
}

/// A matcher of component names (without the scope) or full ids by glob patterns (comma lists too); None: no
/// patterns, everything matches.
fn name_matcher(patterns: &[String]) -> Result<Option<globset::GlobSet>> {
    let mut b = GlobSetBuilder::new();
    let mut any = false;
    for p in patterns
        .iter()
        .flat_map(|p| p.split(','))
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        b.add(Glob::new(p)?);
        any = true;
    }
    Ok(if any { Some(b.build()?) } else { None })
}

/// `list --local-scope` (legacy's listAll with showAll): every component the local scope holds - tagged or snapped
/// workspace components and imported ones, dependencies too - with its latest version.
fn list_local_scope(ws: &Workspace, namespace: Option<&str>, json_out: bool) -> Result<()> {
    let repo = Repository::open(&ws.scope_path)?;
    let matcher = name_matcher(&namespace_pattern(namespace).into_iter().collect::<Vec<_>>())?;
    let mut comps: Vec<(ComponentId, String)> = Vec::new();
    for item in repo
        .read_index()?
        .components
        .iter()
        .filter(|c| !c.is_symlink)
    {
        let id = ComponentId::new(item.scope.as_deref().unwrap_or_default(), &item.name);
        if matcher.as_ref().is_some_and(|m| !m.is_match(&id.name)) {
            continue;
        }
        let Some(model) = ModelComponent::load(&repo, &id)? else {
            continue;
        };
        let Some(latest) = model
            .latest_tag()
            .map(|(t, _)| t)
            .or_else(|| model.head().map(|h| model.display_version(&h)))
        else {
            continue;
        };
        comps.push((id, latest));
    }
    comps.sort_by(|a, b| a.0.to_string().cmp(&b.0.to_string()));
    if json_out {
        let out: Vec<serde_json::Value> = comps.iter().map(|(id, v)| json!({ "id": id.to_string(), "localVersion": v, "currentVersion": v, "remoteVersion": "N/A" })).collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    println!("found {} components", comps.len());
    let width = comps
        .iter()
        .map(|(id, _)| id.to_string().len())
        .max()
        .unwrap_or(0);
    for (id, v) in &comps {
        println!("   {:<width$}  {v}", id.to_string());
    }
    Ok(())
}

/// The latest version (highest tag, else head) each exported component has on its remote scope - legacy's
/// `remoteVersion`. Scope directories (file:// remotes) are read always, being local; other remotes only when
/// `query_all` (`--outdated`). A remote that can't be read leaves its components out.
fn remote_versions(
    components: &[ComponentStatus],
    query_all: bool,
) -> HashMap<ComponentId, String> {
    let remote = bit_core::remote::Remote::new();
    let scopes: std::collections::BTreeSet<&str> = components
        .iter()
        .filter(|c| !c.is_new && !c.local_only && !c.id.scope.is_empty())
        .map(|c| c.id.scope.as_str())
        .filter(|s| query_all || remote.is_configured_remote(s))
        .collect();
    let mut out = HashMap::new();
    for scope in scopes {
        let Ok(listed) = remote.list_with_versions(scope, None) else {
            continue;
        };
        out.extend(
            listed
                .into_iter()
                .filter(|(_, _, v)| !v.is_empty())
                .map(|(id, _, v)| (id, v)),
        );
    }
    out
}
