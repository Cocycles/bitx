//! pnpm's public hoist, as legacy Bit installs with it: every package matching `publicHoistPattern`, anywhere in the
//! graph, is linked at the workspace root's `node_modules` (not only in the hidden hoist, `node_modules/.pnpm/
//! node_modules`). Legacy's patterns (`PnpmPackageManager.install`, pnpm.package-manager.ts): ESLint and Prettier
//! plugins - which ESLint and Prettier load from the root, whatever config package names them without declaring them
//! - or every package (`["*"]`) when pnpm's `shamefully-hoist` is set (.npmrc).
//!
//! Which version a name gets is pnpm's hoistGraph (@pnpm/hoist): the root importer's own dependencies keep their
//! slots; the rest is walked breadth-first from the importers' direct dependencies (depth, then node id), and the
//! first dependency with a matching name takes it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::{parse_node_id, pnpm_lock};

/// Legacy's `publicHoistPattern` when `shamefullyHoist` isn't set.
pub(crate) const DEFAULT_PATTERNS: [&str; 4] = ["@eslint/plugin-*", "*eslint-plugin*", "@prettier/plugin-*", "*prettier-plugin-*"];

/// Legacy's `publicHoistPattern` for the workspace: `["*"]` when pnpm's `shamefully-hoist` is set in its npm
/// configuration (.npmrc, `npm_config_shamefully_hoist`), legacy's default otherwise.
pub(crate) fn patterns(ws_root: &std::path::Path) -> Vec<String> {
    patterns_for(super::npm_config::NpmConfig::load(ws_root).get("shamefully-hoist"))
}

pub(crate) fn patterns_for(shamefully_hoist: Option<&str>) -> Vec<String> {
    if shamefully_hoist.is_some_and(|v| v.trim().eq_ignore_ascii_case("true")) {
        vec!["*".to_string()]
    } else {
        DEFAULT_PATTERNS.iter().map(|p| p.to_string()).collect()
    }
}

/// Whether `name` matches one of `patterns` (@pnpm/matcher: `*` is any run of characters, `/` included; a `!`
/// pattern excludes what the others match).
pub(crate) fn matches(patterns: &[String], name: &str) -> bool {
    let mut hit = false;
    for p in patterns {
        match p.strip_prefix('!') {
            Some(neg) => {
                if glob(neg, name) {
                    return false;
                }
            }
            None => hit |= glob(p, name),
        }
    }
    hit
}

fn glob(pattern: &str, s: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == s;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !s.starts_with(first) || s.len() < first.len() + last.len() || !s.ends_with(last) {
        return false;
    }
    let mut rest = &s[first.len()..s.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

/// The packages publicly hoisted: link name at the root → node. `direct` are the importers' direct dependencies (the
/// walk starts there), `taken` the names the root already has (its own dependencies, the workspace's components…):
/// never replaced.
pub(crate) fn plan(
    nodes: &BTreeSet<String>,
    edges: &BTreeMap<String, BTreeSet<String>>,
    aliases: &HashMap<(String, String), String>,
    direct: &BTreeSet<String>,
    taken: &HashSet<String>,
    patterns: &[String],
) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let take = |link: String, node: &String, out: &mut BTreeMap<String, String>| {
        // (pnpm compares names lower-cased)
        if nodes.contains(node) && !taken.contains(&link) && !out.keys().any(|k| k.eq_ignore_ascii_case(&link)) && matches(patterns, &link) {
            out.insert(link, node.clone());
        }
    };
    // depth -1: the importers' direct dependencies themselves
    let mut level: Vec<&String> = direct.iter().filter(|n| nodes.contains(*n)).collect();
    for n in &level {
        if let Some((name, _)) = parse_node_id(n) {
            take(name, n, &mut out);
        }
    }
    // then each depth's dependencies, its nodes in id order
    let mut seen: HashSet<&String> = level.iter().copied().collect();
    while !level.is_empty() {
        level.sort();
        let mut next: Vec<&String> = Vec::new();
        for n in &level {
            for d in edges.get(*n).into_iter().flatten() {
                if let Some(link) = pnpm_lock::link_name(aliases, n, d) {
                    take(link, d, &mut out);
                }
                if seen.insert(d) {
                    next.push(d);
                }
            }
        }
        level = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn legacy_patterns() {
        let p = patterns_for(None);
        for yes in ["eslint-plugin-jest", "@typescript-eslint/eslint-plugin", "@eslint/plugin-js", "prettier-plugin-tailwindcss", "@prettier/plugin-xml", "@vue/eslint-plugin-x"] {
            assert!(matches(&p, yes), "{yes}");
        }
        for no in ["eslint", "prettier", "@eslint/js", "eslint-config-prettier", "jest", "@types/node"] {
            assert!(!matches(&p, no), "{no}");
        }
        assert_eq!(patterns_for(Some("true")), ["*"]);
        assert_eq!(patterns_for(Some("false")).len(), 4);
        assert!(matches(&patterns_for(Some("true")), "@types/node"));
        assert!(!matches(&["*".into(), "!@types/*".into()], "@types/node"));
    }

    #[test]
    fn shallowest_first_and_root_slots_kept() {
        // config -> eslint-plugin-jest@27 (depth 1); deep -> mid -> eslint-plugin-jest@25 (depth 2);
        // the root declares eslint-plugin-react itself
        let nodes = s(&["config@1.0.0", "deep@1.0.0", "mid@1.0.0", "eslint-plugin-jest@27.0.0", "eslint-plugin-jest@25.0.0", "eslint-plugin-react@7.0.0", "eslint-plugin-react@6.0.0", "lodash@4.0.0"]);
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        edges.insert("config@1.0.0".into(), s(&["eslint-plugin-jest@27.0.0", "eslint-plugin-react@6.0.0", "lodash@4.0.0"]));
        edges.insert("deep@1.0.0".into(), s(&["mid@1.0.0"]));
        edges.insert("mid@1.0.0".into(), s(&["eslint-plugin-jest@25.0.0"]));
        let direct = s(&["config@1.0.0", "deep@1.0.0", "eslint-plugin-react@7.0.0"]);
        let taken: HashSet<String> = ["config", "deep", "eslint-plugin-react"].iter().map(|x| x.to_string()).collect();
        let out = plan(&nodes, &edges, &HashMap::new(), &direct, &taken, &patterns_for(None));
        assert_eq!(out, [("eslint-plugin-jest".to_string(), "eslint-plugin-jest@27.0.0".to_string())].into_iter().collect());
        // shamefully-hoist: every package the root doesn't have
        let all = plan(&nodes, &edges, &HashMap::new(), &direct, &taken, &patterns_for(Some("true")));
        assert_eq!(all.keys().map(String::as_str).collect::<Vec<_>>(), ["eslint-plugin-jest", "lodash", "mid"]);
    }

    #[test]
    fn same_depth_takes_the_smaller_dependent_id() {
        let nodes = s(&["a@1.0.0", "b@1.0.0", "eslint-plugin-x@1.0.0", "eslint-plugin-x@2.0.0"]);
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        edges.insert("b@1.0.0".into(), s(&["eslint-plugin-x@1.0.0"]));
        edges.insert("a@1.0.0".into(), s(&["eslint-plugin-x@2.0.0"]));
        let out = plan(&nodes, &edges, &HashMap::new(), &s(&["a@1.0.0", "b@1.0.0"]), &HashSet::new(), &patterns_for(None));
        assert_eq!(out["eslint-plugin-x"], "eslint-plugin-x@2.0.0");
    }

    #[test]
    fn aliased_dependency_hoists_under_its_alias() {
        let nodes = s(&["a@1.0.0", "eslint-plugin-real@1.0.0"]);
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        edges.insert("a@1.0.0".into(), s(&["eslint-plugin-real@1.0.0"]));
        let aliases: HashMap<(String, String), String> = [(("a@1.0.0".to_string(), "eslint-plugin-real@1.0.0".to_string()), "eslint-plugin-alias".to_string())].into_iter().collect();
        let out = plan(&nodes, &edges, &aliases, &s(&["a@1.0.0"]), &HashSet::new(), &patterns_for(None));
        assert_eq!(out.into_iter().collect::<Vec<_>>(), [("eslint-plugin-alias".to_string(), "eslint-plugin-real@1.0.0".to_string())]);
    }
}
