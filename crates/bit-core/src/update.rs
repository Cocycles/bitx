//! `bitx update [patterns]` (legacy InstallMain.updateDependencies): the workspace's dependencies with newer
//! versions on the registry - from workspace.jsonc's policy, its variants, env.jsonc files of workspace envs,
//! and what components depend on (their own policy too: .bitmap or component.json) - and, for the ones picked, the
//! new ranges written back where they came from.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{bail, Result};
use serde_json::Value;

use crate::fs_version::DEP_RESOLVER_ASPECT;
use crate::install::range::Range;
use crate::install::registry::{Downloader, Registries};
use crate::models::ComponentId;
use crate::semver::Semver;
use crate::workspace::{jsonc, Workspace, WORKSPACE_JSONC};

const VARIANTS: &str = "teambit.workspace/variants";

/// Which versions count as an update (legacy forceVersionBump).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bump {
    /// npm's `latest`, whatever the current range (the default)
    Latest,
    /// the newest version the current range allows
    Semver,
    Minor,
    Patch,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// workspace.jsonc's dependency policy
    Root,
    Variant(String),
    /// a workspace env's env.jsonc (its rootDir)
    EnvJsonc(ComponentId, String),
}

#[derive(Debug, Clone)]
pub struct Outdated {
    pub name: String,
    /// the current range (the lowest of them when components differ)
    pub current: String,
    pub latest: String,
    /// `dependencies`, `devDependencies` or `peerDependencies`
    pub field: &'static str,
    pub source: Source,
    /// the components depending on it, when it isn't in a policy (legacy's component-model packages)
    pub dependents: Vec<ComponentId>,
    /// components depend on it by different ranges
    pub different_ranges: bool,
    /// detected from the code: a new version goes to workspace.jsonc, not the components' config
    auto: bool,
}

impl Outdated {
    /// Whether the change is within the current range's major (legacy colors it green; else red).
    pub fn safe(&self) -> bool {
        match (
            Semver::parse(strip_prefix(&self.current)),
            Semver::parse(strip_prefix(&self.latest)),
        ) {
            (Some(a), Some(b)) => a.major == b.major && (a.major != 0 || a.minor == b.minor),
            _ => false,
        }
    }

    /// Where it's set, as legacy's picker groups it.
    pub fn context(&self) -> String {
        match &self.source {
            Source::Variant(p) => format!("{p} (variant)"),
            Source::EnvJsonc(id, _) => format!("{id} (env.jsonc)"),
            Source::Root => "Root policies".into(),
        }
    }
}

struct Candidate {
    name: String,
    current: String,
    field: &'static str,
    source: Source,
    component: Option<ComponentId>,
    auto: bool,
    /// a component's own dependency (legacy `component-model`): resolved with the save prefix
    from_model: bool,
}

fn strip_prefix(r: &str) -> &str {
    r.trim_start_matches(['^', '~'])
}

fn field_of(lifecycle: &str) -> &'static str {
    match lifecycle {
        "dev" => "devDependencies",
        "peer" => "peerDependencies",
        _ => "dependencies",
    }
}

fn policy_range(v: &Value) -> Option<String> {
    v.as_str()
        .or_else(|| v["version"].as_str())
        .map(String::from)
}

/// The packages whose policy or dependency has a newer version, sorted like legacy's picker
/// (dependencies, dev, peers; by name). `patterns`: package-name globs (all when empty).
pub fn outdated(ws: &Workspace, patterns: &[String], bump: Bump) -> Result<Vec<Outdated>> {
    let cfg = ws.config()?.unwrap_or(Value::Null);
    let dr = &cfg[DEP_RESOLVER_ASPECT];
    let mut cands: Vec<Candidate> = Vec::new();
    let cand = |name: &str, current: String, field, source: Source| Candidate {
        name: name.to_string(),
        current,
        field,
        source,
        component: None,
        auto: false,
        from_model: false,
    };

    // workspace.jsonc's policy
    let mut root_names: HashSet<String> = HashSet::new();
    for (key, field) in [
        ("dependencies", "dependencies"),
        ("peerDependencies", "peerDependencies"),
    ] {
        for (name, v) in dr["policy"][key].as_object().into_iter().flatten() {
            if let Some(r) = policy_range(v) {
                root_names.insert(name.clone());
                cands.push(cand(name, r, field, Source::Root));
            }
        }
    }
    // variants
    for (pattern, v) in cfg[VARIANTS].as_object().into_iter().flatten() {
        for field in ["dependencies", "devDependencies", "peerDependencies"] {
            for (name, r) in v[DEP_RESOLVER_ASPECT]["policy"][field]
                .as_object()
                .into_iter()
                .flatten()
            {
                if let Some(r) = policy_range(r).filter(|r| r != "-") {
                    cands.push(cand(name, r, field, Source::Variant(pattern.clone())));
                }
            }
        }
    }
    let bitmap = ws.bitmap()?;
    // workspace envs' env.jsonc (a `+` version follows the workspace's, nothing to update)
    for e in &bitmap.entries {
        let Ok(src) = std::fs::read_to_string(ws.root.join(e.root_dir()).join("env.jsonc")) else {
            continue;
        };
        let Some(env) = crate::env_policy::parse_env_jsonc(&src) else {
            continue;
        };
        for (key, field) in [
            ("peers", "peerDependencies"),
            ("dev", "devDependencies"),
            ("runtime", "dependencies"),
        ] {
            for d in env["policy"][key].as_array().into_iter().flatten() {
                if let (Some(name), Some(v)) = (d["name"].as_str(), d["version"].as_str()) {
                    if !v.starts_with('+') {
                        cands.push(cand(
                            name,
                            v.to_string(),
                            field,
                            Source::EnvJsonc(e.id(), e.root_dir().to_string()),
                        ));
                    }
                }
            }
        }
    }
    // what the components depend on, when no root policy sets it: packages, and components outside the
    // workspace by their packages (not hidden env peers, not peers, not the workspace's own, only valid ranges)
    crate::progress::phase("reading the components' dependencies", 0);
    let report = crate::status::status(ws)?;
    let ws_ids: HashSet<ComponentId> = bitmap.entries.iter().map(|e| e.id()).collect();
    let ws_packages: HashSet<&str> = report
        .components
        .iter()
        .flat_map(|s| s.issues.ordered.components.iter())
        .filter(|c| ws_ids.contains(&c.id))
        .map(|c| c.package_name.as_str())
        .collect();
    for st in &report.components {
        // (a peer only when the component's own config sets it: legacy reads component policies, peers included)
        let deps = st
            .issues
            .ordered
            .packages
            .iter()
            .filter(|p| p.hidden != Some(true))
            .map(|p| {
                (
                    p.name.as_str(),
                    p.version.as_str(),
                    p.lifecycle,
                    p.source == "auto",
                    p.source == "config",
                )
            })
            .chain(
                st.issues
                    .ordered
                    .components
                    .iter()
                    .filter(|c| c.peer_range.is_none() && !ws_ids.contains(&c.id))
                    .map(|c| {
                        // set by the component's policy (an env's own, a config): not detected
                        let auto = !st
                            .issues
                            .ordered
                            .policy
                            .iter()
                            .any(|p| p.name == c.package_name);
                        (
                            c.package_name.as_str(),
                            c.version.as_str(),
                            if c.dev { "dev" } else { "runtime" },
                            auto,
                            false,
                        )
                    }),
            );
        for (name, version, lifecycle, auto, own_config) in deps {
            if (lifecycle == "peer" && !own_config)
                || ws_packages.contains(name)
                || root_names.contains(name)
                || Range::parse(version).is_none()
                || crate::hash::is_hash(version)
            {
                continue;
            }
            cands.push(Candidate {
                name: name.to_string(),
                current: version.to_string(),
                field: field_of(lifecycle),
                source: Source::Root,
                component: Some(st.id.clone()),
                auto,
                from_model: true,
            });
        }
    }

    if !patterns.is_empty() {
        let mut b = globset::GlobSetBuilder::new();
        for p in patterns {
            b.add(
                globset::GlobBuilder::new(p)
                    .literal_separator(true)
                    .build()?,
            );
        }
        let set = b.build()?;
        cands.retain(|c| set.is_match(&c.name));
        if cands.is_empty() {
            return Ok(vec![]);
        }
    }

    // the registry: each package's metadata once, the packages at once
    let regs = Registries::load(&ws.root, crate::remote::GlobalConfig::load().token());
    let dl = Downloader::new();
    let age = crate::install::age_policy(ws)?;
    let names: BTreeSet<String> = cands.iter().map(|c| c.name.clone()).collect();
    crate::progress::phase("checking the latest versions", names.len());
    use rayon::prelude::*;
    let metas: HashMap<String, Value> = names
        .into_par_iter()
        .filter_map(|n| {
            let m = dl
                .metadata(&regs, &n, age.applies(&n, &regs))
                .ok()
                .map(|m| (n, m));
            crate::progress::tick();
            m
        })
        .collect();
    let save_prefix = dr["savePrefix"].as_str();

    let mut found: Vec<(Candidate, String)> = Vec::new();
    for c in cands {
        let Some(meta) = metas.get(c.name.as_str()) else {
            continue;
        };
        let Some(spec) = target_spec(&c, bump) else {
            continue;
        };
        let Some(latest) = crate::install::resolve::pick_allowed(meta, &c.name, &regs, &spec, &age)
        else {
            continue;
        };
        // the current version is already the newest (or newer)
        if let (Some(cur), Some(new)) = (
            Semver::parse(strip_prefix(&c.current)).filter(|_| is_exact(strip_prefix(&c.current))),
            Semver::parse(&latest),
        ) {
            if cur >= new {
                continue;
            }
        }
        let range = match save_prefix {
            Some(p) if c.from_model => format!("{p}{latest}"),
            _ => repeat_prefix(&c.current, &latest),
        };
        found.push((c, range));
    }
    let mut out = merge_model(found);
    let order = |f: &str| {
        ["dependencies", "devDependencies", "peerDependencies"]
            .iter()
            .position(|x| *x == f)
            .unwrap_or(3)
    };
    out.sort_by(|a, b| {
        order(a.field)
            .cmp(&order(b.field))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

fn is_exact(v: &str) -> bool {
    Semver::parse(v).is_some()
}

/// The range to look the new version up by (legacy newVersionRange).
fn target_spec(c: &Candidate, bump: Bump) -> Option<String> {
    let cur = strip_prefix(&c.current);
    let exact = Semver::parse(cur).filter(|_| is_exact(cur));
    match bump {
        Bump::Latest => Some("latest".into()),
        Bump::Semver => Some(match &exact {
            Some(v) if c.from_model && c.current == cur => format!("^{}", fmt(v)),
            _ => c.current.clone(),
        }),
        Bump::Patch => exact.map(|v| format!(">={} <{}.{}.0", fmt(&v), v.major, v.minor + 1)),
        Bump::Minor => exact.map(|v| format!(">={} <{}.0.0", fmt(&v), v.major + 1)),
    }
}

fn fmt(v: &Semver) -> String {
    let core = format!("{}.{}.{}", v.major, v.minor, v.patch);
    if v.pre.is_empty() {
        core
    } else {
        format!("{core}-{}", v.pre.join("."))
    }
}

/// The new version with the current range's `^`/`~`.
fn repeat_prefix(current: &str, version: &str) -> String {
    match current.chars().next() {
        Some(p @ ('^' | '~')) => format!("{p}{version}"),
        _ => version.to_string(),
    }
}

/// Components' own dependencies on a package become one row (legacy mergeOutdatedPkgs): the lowest
/// range, its dependents, `dependencies` when any has it there.
fn merge_model(found: Vec<(Candidate, String)>) -> Vec<Outdated> {
    let mut merged: BTreeMap<String, Outdated> = BTreeMap::new();
    let mut rest = Vec::new();
    for (c, latest) in found {
        match c.component {
            Some(id) if c.from_model => {
                let e = merged.entry(c.name.clone()).or_insert_with(|| Outdated {
                    name: c.name.clone(),
                    current: c.current.clone(),
                    latest: latest.clone(),
                    field: c.field,
                    source: Source::Root,
                    dependents: vec![],
                    different_ranges: false,
                    auto: c.auto,
                });
                if !e.dependents.is_empty() {
                    // components differ in the prefix: a range over an exact pin (legacy keeps whichever component
                    // it happened to load first, so its choice varies)
                    if !e.latest.starts_with(['^', '~']) && latest.starts_with(['^', '~']) {
                        e.latest = latest.clone();
                    }
                    if e.current != c.current {
                        e.different_ranges = true;
                    }
                    e.current = lowest(&e.current, &c.current);
                    if c.field == "dependencies" {
                        e.field = c.field;
                    }
                }
                if !e.dependents.contains(&id) {
                    e.dependents.push(id);
                }
            }
            _ => rest.push(Outdated {
                name: c.name,
                current: c.current,
                latest,
                field: c.field,
                source: c.source,
                dependents: vec![],
                different_ranges: false,
                auto: c.auto,
            }),
        }
    }
    merged.into_values().chain(rest).collect()
}

fn lowest(a: &str, b: &str) -> String {
    if a == "*" || b == "*" {
        return "*".into();
    }
    match (
        Semver::parse(strip_prefix(a)),
        Semver::parse(strip_prefix(b)),
    ) {
        (Some(x), Some(y)) => if y < x { b } else { a }.to_string(),
        _ => "*".into(),
    }
}

pub struct Applied {
    pub workspace_jsonc: usize,
    pub env_jsonc: usize,
    pub components: usize,
}

/// The new ranges, written where each came from (legacy applyUpdates): workspace.jsonc's policy (a
/// detected dependency too; a peer stays a peer, dev goes to `dependencies` like legacy), its variants,
/// env.jsonc files, or - for a dependency components set in their config - each dependent's config.
pub fn apply(ws: &Workspace, picked: &[Outdated]) -> Result<Applied> {
    let path = ws.root.join(WORKSPACE_JSONC);
    let mut src = std::fs::read_to_string(&path)?;
    let cfg = jsonc::parse(&src)?;
    let mut applied = Applied {
        workspace_jsonc: 0,
        env_jsonc: 0,
        components: 0,
    };
    let mut components: BTreeMap<ComponentId, Vec<(&'static str, String, String)>> =
        BTreeMap::new();
    let mut envs: BTreeMap<String, Vec<&Outdated>> = BTreeMap::new();
    let mut root: BTreeMap<&'static str, serde_json::Map<String, Value>> = BTreeMap::new();
    let mut picked: Vec<&Outdated> = picked.iter().collect();
    picked.sort_by(|a, b| a.name.cmp(&b.name));
    // the root policy field a package's new range goes to (dev goes to `dependencies`, like legacy)
    let root_field = |o: &Outdated| {
        if o.field == "peerDependencies" {
            "peerDependencies"
        } else {
            "dependencies"
        }
    };
    // already in that field: its version is set in place; a field gaining an entry is rewritten, sorted
    let in_place = |o: &Outdated| {
        cfg[DEP_RESOLVER_ASPECT]["policy"][root_field(o)]
            .get(&o.name)
            .is_some_and(|v| v.is_string() || v["version"].is_string())
    };
    for o in picked.iter().copied() {
        match &o.source {
            Source::Root if !o.dependents.is_empty() && !o.auto => {
                for id in &o.dependents {
                    components.entry(id.clone()).or_default().push((
                        o.field,
                        o.name.clone(),
                        o.latest.clone(),
                    ));
                }
            }
            Source::Root
                if in_place(o)
                    && !picked.iter().any(|p| {
                        matches!(p.source, Source::Root)
                            && (p.dependents.is_empty() || p.auto)
                            && root_field(p) == root_field(o)
                            && !in_place(p)
                    }) =>
            {
                // a policy entry already there, in a field gaining none: its version set in place (the rest of
                // the file - comments in the policy too - as written)
                let base = [
                    DEP_RESOLVER_ASPECT,
                    "policy",
                    root_field(o),
                    o.name.as_str(),
                ];
                src = if cfg[DEP_RESOLVER_ASPECT]["policy"][root_field(o)][&o.name].is_object() {
                    jsonc::set_string(&src, &[&base[..], &["version"]].concat(), &o.latest)?
                } else {
                    jsonc::set_string(&src, &base, &o.latest)?
                };
                applied.workspace_jsonc += 1;
            }
            Source::Root => {
                let field = root_field(o);
                let entry = root.entry(field).or_insert_with(|| {
                    cfg[DEP_RESOLVER_ASPECT]["policy"][field]
                        .as_object()
                        .cloned()
                        .unwrap_or_default()
                });
                match entry.get_mut(&o.name) {
                    Some(Value::Object(v)) => {
                        v.insert("version".into(), Value::String(o.latest.clone()));
                    }
                    _ => {
                        entry.insert(o.name.clone(), Value::String(o.latest.clone()));
                    }
                }
                applied.workspace_jsonc += 1;
            }
            Source::Variant(pattern) => {
                let base = [
                    VARIANTS,
                    pattern.as_str(),
                    DEP_RESOLVER_ASPECT,
                    "policy",
                    o.field,
                    o.name.as_str(),
                ];
                src = if cfg[VARIANTS][pattern][DEP_RESOLVER_ASPECT]["policy"][o.field][&o.name]
                    .is_object()
                {
                    jsonc::set_string(&src, &[&base[..], &["version"]].concat(), &o.latest)?
                } else {
                    jsonc::set_string(&src, &base, &o.latest)?
                };
                applied.workspace_jsonc += 1;
            }
            Source::EnvJsonc(_, dir) => envs.entry(dir.clone()).or_default().push(o),
        }
    }
    // the root policy's fields, sorted by name (legacy writes them so)
    for (field, entries) in root {
        let sorted: serde_json::Map<String, Value> = entries
            .into_iter()
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect();
        src = jsonc::set_value_pretty(
            &src,
            &[DEP_RESOLVER_ASPECT, "policy", field],
            &Value::Object(sorted),
        )?;
    }
    // valid before anything is written
    jsonc::parse(&src)?;
    let mut env_writes: Vec<(std::path::PathBuf, String)> = Vec::new();
    for (dir, pkgs) in &envs {
        let p = ws.root.join(dir).join("env.jsonc");
        let mut text = std::fs::read_to_string(&p)?;
        let env = jsonc::parse(&text)?;
        for o in pkgs {
            let key = match o.field {
                "devDependencies" => "dev",
                "peerDependencies" => "peers",
                _ => "runtime",
            };
            let Some(list) = env["policy"][key].as_array() else {
                continue;
            };
            let Some(i) = list
                .iter()
                .position(|d| d["name"].as_str() == Some(o.name.as_str()))
            else {
                continue;
            };
            let at = format!("#{i}");
            text = jsonc::set_string(&text, &["policy", key, &at, "version"], &o.latest)?;
            // a peer's supportedRange widens to take the new version (a `+` one follows it already)
            if let Some(sr) = list[i]["supportedRange"]
                .as_str()
                .filter(|s| key == "peers" && !s.starts_with('+'))
            {
                let fits = Semver::parse(strip_prefix(&o.latest))
                    .is_some_and(|v| Range::parse(sr).is_some_and(|r| r.satisfies(&v)));
                if !fits {
                    text = jsonc::set_string(
                        &text,
                        &["policy", key, &at, "supportedRange"],
                        &format!("{sr} || {}", o.latest),
                    )?;
                }
            }
            applied.env_jsonc += 1;
        }
        jsonc::parse(&text)?;
        env_writes.push((p, text));
    }
    if applied.workspace_jsonc > 0 {
        std::fs::write(&path, &src)?;
    }
    for (p, text) in env_writes {
        std::fs::write(p, text)?;
    }
    if !components.is_empty() {
        applied.components = components.len();
        crate::deps_cmd::set_specific_policy(ws, &components)?;
    }
    if applied.workspace_jsonc + applied.env_jsonc + applied.components == 0 && !picked.is_empty() {
        bail!("nothing to update");
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(current: &str, from_model: bool) -> Candidate {
        Candidate {
            name: "x".into(),
            current: current.into(),
            field: "dependencies",
            source: Source::Root,
            component: None,
            auto: true,
            from_model,
        }
    }

    #[test]
    fn target_specs() {
        assert_eq!(
            target_spec(&c("^1.2.3", false), Bump::Latest).unwrap(),
            "latest"
        );
        assert_eq!(
            target_spec(&c("^1.2.3", false), Bump::Semver).unwrap(),
            "^1.2.3"
        );
        assert_eq!(
            target_spec(&c("1.2.3", true), Bump::Semver).unwrap(),
            "^1.2.3"
        );
        assert_eq!(
            target_spec(&c("~1.2.3", false), Bump::Patch).unwrap(),
            ">=1.2.3 <1.3.0"
        );
        assert_eq!(
            target_spec(&c("1.2.3", false), Bump::Minor).unwrap(),
            ">=1.2.3 <2.0.0"
        );
        assert!(target_spec(&c(">=1", false), Bump::Minor).is_none());
    }

    #[test]
    fn prefixes_and_lowest() {
        assert_eq!(repeat_prefix("^1.0.0", "2.0.0"), "^2.0.0");
        assert_eq!(repeat_prefix("1.0.0", "2.0.0"), "2.0.0");
        assert_eq!(lowest("^1.2.0", "1.1.0"), "1.1.0");
        assert_eq!(lowest("*", "1.1.0"), "*");
    }
}
