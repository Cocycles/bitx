//! pnpm's public hoist, as legacy Bit installs with it: every package matching `publicHoistPattern`, anywhere in the
//! graph, is linked at the workspace root's `node_modules` (not only in the hidden hoist, `node_modules/.pnpm/
//! node_modules`). Legacy's patterns (`PnpmPackageManager.install`, pnpm.package-manager.ts): ESLint and Prettier
//! plugins - which ESLint and Prettier load from the root, whatever config package names them without declaring them
//! - or every package (`["*"]`) when pnpm's `shamefullyHoist` is set ([`shamefully_hoist`]).
//!
//! Which version a name gets is pnpm's (@pnpm/hoist `getHoistedDependencies` → `hoistGraph`), see [`plan`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use super::npm_config::Inputs;
use super::pnpm_lock;

/// Legacy's `publicHoistPattern` when `shamefullyHoist` isn't set.
pub(crate) const DEFAULT_PATTERNS: [&str; 4] = ["@eslint/plugin-*", "*eslint-plugin*", "@prettier/plugin-*", "*prettier-plugin-*"];

/// Legacy's `publicHoistPattern` for the workspace: `["*"]` with pnpm's `shamefullyHoist`, its default otherwise.
#[cfg(feature = "pnpm")]
pub(crate) fn patterns(ws_root: &Path) -> Vec<String> {
    checked(ws_root).0
}

/// [`patterns`], and a warning when the pnpm-workspace.yaml it reads `shamefullyHoist` from can't be read or parsed.
pub(crate) fn checked(ws_root: &Path) -> (Vec<String>, Option<String>) {
    let (on, warning) = shamefully_hoist_checked(ws_root, &Inputs::current());
    (patterns_for(on), warning)
}

pub(crate) fn patterns_for(shamefully_hoist: bool) -> Vec<String> {
    if shamefully_hoist {
        vec!["*".to_string()]
    } else {
        DEFAULT_PATTERNS.iter().map(|p| p.to_string()).collect()
    }
}

/// pnpm's `shamefullyHoist` where legacy (Bit 2.2.164) reads it: its pnpm config reader (@pnpm/napi, pacquet's
/// `Config::current`) takes it from the nearest `pnpm-workspace.yaml` walking up from the workspace root (or the one in
/// `NPM_CONFIG_WORKSPACE_DIR`), then from `PNPM_CONFIG_SHAMEFULLY_HOIST` / `pnpm_config_shamefully_hoist` (JSON, over
/// the yaml). Not from `.npmrc` (that reader takes only auth and network settings there), nor from the global
/// `config.yaml` (a workspace-only key there, cleared).
#[cfg(test)]
fn shamefully_hoist(ws_root: &Path, sys: &Inputs) -> bool {
    shamefully_hoist_checked(ws_root, sys).0
}

/// [`shamefully_hoist`], and a warning when the pnpm-workspace.yaml found can't be read or parsed: legacy's install
/// fails on it; bitx takes the file's `shamefullyHoist` as off (the environment still decides over it) and says so.
fn shamefully_hoist_checked(ws_root: &Path, sys: &Inputs) -> (bool, Option<String>) {
    let mut on = false;
    let mut warning = None;
    const YAML: &str = "pnpm-workspace.yaml";
    let yaml = match sys.var("NPM_CONFIG_WORKSPACE_DIR").or_else(|| sys.var("npm_config_workspace_dir")) {
        // (a missing file there is no error, as in pnpm)
        Some(dir) => Some(Path::new(dir).join(YAML)).filter(|p| p.exists()),
        None => ws_root.ancestors().map(|d| d.join(YAML)).find(|p| p.exists()),
    };
    if let Some(path) = yaml {
        let not_read = |why: String| format!("{}: {why} - shamefully-hoist is treated as off (Bit's own install fails on this file)", path.display());
        match std::fs::read_to_string(&path) {
            Err(e) => warning = Some(not_read(format!("can't be read ({e})"))),
            Ok(src) => match yaml_rust2::YamlLoader::load_from_str(&src) {
                Err(e) => warning = Some(not_read(format!("can't be parsed ({e})"))),
                Ok(docs) => {
                    if let Some(b) = docs.first().and_then(|d| d["shamefullyHoist"].as_bool()) {
                        on = b;
                    }
                }
            },
        }
    }
    if let Some(b) = sys.var("PNPM_CONFIG_SHAMEFULLY_HOIST").or_else(|| sys.var("pnpm_config_shamefully_hoist")).and_then(|v| serde_json::from_str::<bool>(v.trim()).ok()) {
        on = b;
    }
    (on, warning)
}

/// Whether `name` matches `patterns`, as @pnpm/config.matcher's `createMatcher`: `*` is any run of characters (`/`
/// included); patterns apply in order, a `!` pattern unmatching what an earlier one matched; only `!` patterns match
/// what none of them do.
pub(crate) fn matches(patterns: &[String], name: &str) -> bool {
    let (ignores, includes) = (patterns.iter().any(|p| p.starts_with('!')), patterns.iter().any(|p| !p.starts_with('!')));
    if patterns.len() == 1 || !ignores || !includes {
        return match patterns.len() {
            0 => false,
            1 => patterns[0].strip_prefix('!').map_or_else(|| glob(&patterns[0], name), |p| !glob(p, name)),
            _ if !ignores => patterns.iter().any(|p| glob(p, name)),
            _ => !patterns.iter().any(|p| glob(&p[1..], name)),
        };
    }
    let mut hit = false;
    for p in patterns {
        match p.strip_prefix('!') {
            Some(neg) => {
                if glob(neg, name) {
                    hit = false;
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

/// The packages publicly hoisted: link name at the root → node. pnpm's `getHoistedDependencies` and `hoistGraph`
/// (@pnpm/hoist), step for step:
/// - `direct`: the importers' direct dependencies, (name, node) in importer order. bitx has one plan for the whole
///   workspace, not one importer per component: the root's choice for each name (its top vote) stands for the first
///   importer's, the other components' versions follow. At depth -1 the first entry of a name is the one hoisted.
/// - The walk (`graphWalker` / `getDependencies`): the direct dependencies' nodes at depth 0, then each step's nodes'
///   children, each node visited once - marked when its parent's step is taken, and every subtree walked whole before
///   the next one (so a node's depth is the one its first walk reached, not always its shallowest). A node outside
///   `nodes` (built for another platform, not laid out) isn't walked, nor its subtree.
/// - Each node's children in its lockfile order: by the name it links them under (bitx's plan doesn't tell optional
///   dependencies apart, which pnpm lists after the others).
/// - `hoistGraph`: by depth, then node id (code unit order); each child's alias the first time it's seen
///   (lower-cased), when it matches `patterns` and its node is laid out. `taken` (the root importer's own dependencies,
///   the workspace's components, Bit's runtime) are never hoisted over.
pub(crate) fn plan(
    nodes: &BTreeSet<String>,
    edges: &BTreeMap<String, BTreeSet<String>>,
    aliases: &HashMap<(String, String), String>,
    direct: &[(String, String)],
    taken: &HashSet<String>,
    patterns: &[String],
) -> BTreeMap<String, String> {
    let children = |n: &str| -> Vec<(String, String)> {
        let mut c: Vec<(String, String)> = edges.get(n).into_iter().flatten().filter_map(|d| Some((pnpm_lock::link_name(aliases, n, d)?, d.clone()))).collect();
        c.sort();
        c
    };
    // depth -1: the direct dependencies, a name's first entry
    let mut top: Vec<(String, String)> = Vec::new();
    let mut seen_alias: HashSet<&str> = HashSet::new();
    for (name, n) in direct.iter().filter(|(_, n)| nodes.contains(n)) {
        if seen_alias.insert(name) {
            top.push((name.clone(), n.clone()));
        }
    }
    let mut deps: Vec<(i64, String, Vec<(String, String)>)> = vec![(-1, String::new(), top)];
    let mut visited: HashSet<String> = HashSet::new();
    let step = |ids: Vec<String>, visited: &mut HashSet<String>| -> Vec<String> { ids.into_iter().filter(|id| visited.insert(id.clone()) && nodes.contains(id)).collect() };
    fn walk(depth: i64, step_nodes: Vec<String>, visited: &mut HashSet<String>, deps: &mut Vec<(i64, String, Vec<(String, String)>)>, children: &dyn Fn(&str) -> Vec<(String, String)>, step: &dyn Fn(Vec<String>, &mut HashSet<String>) -> Vec<String>) {
        let mut next_steps: Vec<Vec<String>> = Vec::new();
        for n in step_nodes {
            let c = children(&n);
            next_steps.push(step(c.iter().map(|(_, d)| d.clone()).collect(), visited));
            deps.push((depth, n, c));
        }
        for s in next_steps {
            walk(depth + 1, s, visited, deps, children, step);
        }
    }
    let first = step(direct.iter().map(|(_, n)| n.clone()).filter(|n| nodes.contains(n)).collect(), &mut visited);
    walk(0, first, &mut visited, &mut deps, &children, &step);
    deps.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut hoisted: HashSet<String> = taken.iter().map(|n| n.to_lowercase()).collect();
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for (_, _, children) in &deps {
        for (alias, node) in children {
            if !matches(patterns, alias) {
                continue;
            }
            let lower = alias.to_lowercase();
            if hoisted.contains(&lower) || !nodes.contains(node) {
                continue;
            }
            hoisted.insert(lower);
            out.insert(alias.clone(), node.clone());
        }
    }
    out
}

/// The hidden hoist (`node_modules/.pnpm/node_modules`): link name → node, for every package but those `at_root`
/// (pnpm's default `hoistPattern`, `*`), by [`plan`]'s walk - the version nearest the workspace's own dependencies, not
/// the first in the order of the ids (`unified@10.1.2` before `unified@9.2.2`). A package the walk doesn't reach
/// (nothing in the plan leads to it from a direct dependency) is hoisted too, at its first version.
pub(crate) fn plan_hidden(
    nodes: &BTreeSet<String>,
    edges: &BTreeMap<String, BTreeSet<String>>,
    aliases: &HashMap<(String, String), String>,
    direct: &[(String, String)],
    at_root: &HashSet<String>,
) -> BTreeMap<String, String> {
    let mut out = plan(nodes, edges, aliases, direct, at_root, &["*".to_string()]);
    let mut names: HashSet<String> = at_root.iter().chain(out.keys()).map(|n| n.to_lowercase()).collect();
    for n in nodes {
        if let Some((name, _)) = super::parse_node_id(n) {
            if names.insert(name.to_lowercase()) {
                out.insert(name, n.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn d(v: &[&str]) -> Vec<(String, String)> {
        v.iter().map(|n| (super::super::parse_node_id(n).unwrap().0, n.to_string())).collect()
    }

    fn e(v: &[(&str, &[&str])]) -> BTreeMap<String, BTreeSet<String>> {
        v.iter().map(|(k, deps)| (k.to_string(), s(deps))).collect()
    }

    fn names(v: &[&str]) -> HashSet<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn legacy_patterns() {
        let p = patterns_for(false);
        for yes in ["eslint-plugin-jest", "@typescript-eslint/eslint-plugin", "@eslint/plugin-js", "prettier-plugin-tailwindcss", "@prettier/plugin-xml", "@vue/eslint-plugin-x"] {
            assert!(matches(&p, yes), "{yes}");
        }
        for no in ["eslint", "prettier", "@eslint/js", "eslint-config-prettier", "jest", "@types/node"] {
            assert!(!matches(&p, no), "{no}");
        }
        assert_eq!(patterns_for(true), ["*"]);
        assert!(matches(&patterns_for(true), "@types/node"));
        // @pnpm/config.matcher: in order, `!` unmatches, a later include matches again; only `!`: what none match
        let m = |ps: &[&str], n: &str| matches(&ps.iter().map(|p| p.to_string()).collect::<Vec<_>>(), n);
        assert!(!m(&["*", "!@types/*"], "@types/node"));
        assert!(m(&["*", "!@types/*", "@types/node"], "@types/node"));
        assert!(m(&["!@types/*"], "react") && !m(&["!@types/*"], "@types/node"));
        assert!(m(&["!a", "!b"], "c") && !m(&["!a", "!b"], "b"));
    }

    #[test]
    fn shamefully_hoist_from_pnpm_workspace_yaml_and_pnpm_env() {
        let tmp = std::env::temp_dir().join(format!("bitx-public-hoist-{}", uuid::Uuid::new_v4().simple()));
        let ws = tmp.join("repo").join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let sys = |env: &[(&str, &str)]| {
            let mut i = Inputs::current();
            i.env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            i.home = tmp.join("home");
            i
        };
        // .npmrc doesn't set it (legacy's pnpm config reader takes only auth and network settings there)
        std::fs::write(ws.join(".npmrc"), "shamefully-hoist=true\n").unwrap();
        assert!(!shamefully_hoist(&ws, &sys(&[("npm_config_shamefully_hoist", "true")])));
        // the nearest pnpm-workspace.yaml, above the workspace too
        std::fs::write(tmp.join("repo").join("pnpm-workspace.yaml"), "shamefullyHoist: true\n").unwrap();
        assert!(shamefully_hoist(&ws, &sys(&[])));
        std::fs::write(ws.join("pnpm-workspace.yaml"), "packages: []\nshamefullyHoist: false\n").unwrap();
        assert!(!shamefully_hoist(&ws, &sys(&[])));
        // the environment over the yaml
        assert!(shamefully_hoist(&ws, &sys(&[("PNPM_CONFIG_SHAMEFULLY_HOIST", "true")])));
        assert!(shamefully_hoist(&ws, &sys(&[("pnpm_config_shamefully_hoist", "true")])));
        std::fs::write(ws.join("pnpm-workspace.yaml"), "shamefullyHoist: true\n").unwrap();
        assert!(!shamefully_hoist(&ws, &sys(&[("PNPM_CONFIG_SHAMEFULLY_HOIST", "false")])));
        // a yaml that doesn't parse: off, and said, naming the file and the error
        std::fs::write(ws.join("pnpm-workspace.yaml"), "shamefullyHoist: [true\n").unwrap();
        let (on, warning) = shamefully_hoist_checked(&ws, &sys(&[]));
        let warning = warning.expect("a warning");
        assert!(!on);
        assert!(warning.contains(&ws.join("pnpm-workspace.yaml").display().to_string()) && warning.contains("can't be parsed (") && warning.contains("shamefully-hoist is treated as off"), "{warning}");
        // ...and one that can't be read (a directory in its place)
        std::fs::remove_file(ws.join("pnpm-workspace.yaml")).unwrap();
        std::fs::create_dir(ws.join("pnpm-workspace.yaml")).unwrap();
        let (on, warning) = shamefully_hoist_checked(&ws, &sys(&[]));
        assert!(!on && warning.is_some_and(|w| w.contains("can't be read (")));
        std::fs::remove_dir(ws.join("pnpm-workspace.yaml")).unwrap();
        assert_eq!(shamefully_hoist_checked(&ws, &sys(&[])), (true, None));
        // NPM_CONFIG_WORKSPACE_DIR names the yaml's directory
        assert!(!shamefully_hoist(&ws, &sys(&[("NPM_CONFIG_WORKSPACE_DIR", tmp.join("home").to_str().unwrap())])));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn shallowest_first_and_root_slots_kept() {
        // config -> eslint-plugin-jest@27 (depth 1); deep -> mid -> eslint-plugin-jest@25 (depth 2);
        // the root declares eslint-plugin-react itself
        let nodes = s(&["config@1.0.0", "deep@1.0.0", "mid@1.0.0", "eslint-plugin-jest@27.0.0", "eslint-plugin-jest@25.0.0", "eslint-plugin-react@7.0.0", "eslint-plugin-react@6.0.0", "lodash@4.0.0"]);
        let edges = e(&[
            ("config@1.0.0", &["eslint-plugin-jest@27.0.0", "eslint-plugin-react@6.0.0", "lodash@4.0.0"]),
            ("deep@1.0.0", &["mid@1.0.0"]),
            ("mid@1.0.0", &["eslint-plugin-jest@25.0.0"]),
        ]);
        let direct = d(&["config@1.0.0", "deep@1.0.0", "eslint-plugin-react@7.0.0"]);
        let taken = names(&["config", "deep", "eslint-plugin-react"]);
        let out = plan(&nodes, &edges, &HashMap::new(), &direct, &taken, &patterns_for(false));
        assert_eq!(out, [("eslint-plugin-jest".to_string(), "eslint-plugin-jest@27.0.0".to_string())].into_iter().collect());
        // shamefully-hoist: every package the root doesn't have
        let all = plan(&nodes, &edges, &HashMap::new(), &direct, &taken, &patterns_for(true));
        assert_eq!(all.keys().map(String::as_str).collect::<Vec<_>>(), ["eslint-plugin-jest", "lodash", "mid"]);
    }

    #[test]
    fn same_depth_takes_the_smaller_dependent_id() {
        let nodes = s(&["a@1.0.0", "b@1.0.0", "eslint-plugin-x@1.0.0", "eslint-plugin-x@2.0.0"]);
        let edges = e(&[("b@1.0.0", &["eslint-plugin-x@1.0.0"]), ("a@1.0.0", &["eslint-plugin-x@2.0.0"])]);
        let out = plan(&nodes, &edges, &HashMap::new(), &d(&["b@1.0.0", "a@1.0.0"]), &HashSet::new(), &patterns_for(false));
        assert_eq!(out["eslint-plugin-x"], "eslint-plugin-x@2.0.0");
    }

    /// pnpm's walk marks a node visited when its parent's step is taken and walks each subtree whole before the next:
    /// `shared` is reached at depth 3 under `a` before `b1`'s step could put it at depth 2. Its plugin is listed at
    /// depth 3 (shared's) with c3's (also 3), and "c3" < "shared": c's version is hoisted. A shortest-path walk would
    /// list shared at depth 2 and hoist its version.
    #[test]
    fn depth_is_the_first_walks() {
        let nodes = s(&["a@1.0.0", "a1@1.0.0", "a2@1.0.0", "b@1.0.0", "b1@1.0.0", "c@1.0.0", "c1@1.0.0", "c2@1.0.0", "c3@1.0.0", "shared@1.0.0", "eslint-plugin-x@1.0.0", "eslint-plugin-x@2.0.0"]);
        let edges = e(&[
            ("a@1.0.0", &["a1@1.0.0"]),
            ("a1@1.0.0", &["a2@1.0.0"]),
            ("a2@1.0.0", &["shared@1.0.0"]),
            ("b@1.0.0", &["b1@1.0.0"]),
            ("b1@1.0.0", &["shared@1.0.0"]),
            ("shared@1.0.0", &["eslint-plugin-x@1.0.0"]),
            ("c@1.0.0", &["c1@1.0.0"]),
            ("c1@1.0.0", &["c2@1.0.0"]),
            ("c2@1.0.0", &["c3@1.0.0"]),
            ("c3@1.0.0", &["eslint-plugin-x@2.0.0"]),
        ]);
        let out = plan(&nodes, &edges, &HashMap::new(), &d(&["a@1.0.0", "b@1.0.0", "c@1.0.0"]), &HashSet::new(), &patterns_for(false));
        assert_eq!(out["eslint-plugin-x"], "eslint-plugin-x@2.0.0");
    }

    #[test]
    fn the_hidden_hoist_takes_the_nearest_version() {
        // gfm imports unified without declaring it: markdown's 9.2.2 (depth 0), not the deep 10.1.2 its id sorts before
        let nodes = s(&["gfm@1.0.0", "markdown@6.0.0", "docs@1.0.0", "mdx@2.0.0", "unified@9.2.2", "unified@10.1.2", "lone@1.0.0", "lone@2.0.0"]);
        let edges = e(&[("markdown@6.0.0", &["unified@9.2.2"]), ("docs@1.0.0", &["mdx@2.0.0"]), ("mdx@2.0.0", &["unified@10.1.2"])]);
        let direct = d(&["docs@1.0.0", "gfm@1.0.0", "markdown@6.0.0"]);
        let out = plan_hidden(&nodes, &edges, &HashMap::new(), &direct, &names(&["docs", "gfm", "markdown"]));
        // (lone: nothing leads to it)
        assert_eq!(out, d(&["lone@1.0.0", "mdx@2.0.0", "unified@9.2.2"]).into_iter().collect());
    }

    #[test]
    fn a_skipped_nodes_subtree_isnt_walked() {
        // fsevents (another platform) isn't laid out: its plugin isn't reached through it, and isn't hoisted itself
        let nodes = s(&["a@1.0.0", "b@1.0.0", "mid@1.0.0", "eslint-plugin-x@1.0.0", "eslint-plugin-x@2.0.0"]);
        let edges = e(&[
            ("a@1.0.0", &["eslint-plugin-skip@1.0.0", "fsevents@2.0.0"]),
            ("fsevents@2.0.0", &["eslint-plugin-x@1.0.0"]),
            ("b@1.0.0", &["mid@1.0.0"]),
            ("mid@1.0.0", &["eslint-plugin-x@2.0.0"]),
        ]);
        let out = plan(&nodes, &edges, &HashMap::new(), &d(&["a@1.0.0", "b@1.0.0"]), &HashSet::new(), &patterns_for(false));
        assert_eq!(out.into_iter().collect::<Vec<_>>(), [("eslint-plugin-x".to_string(), "eslint-plugin-x@2.0.0".to_string())]);
    }

    /// At depth -1 a name's first direct entry is the one hoisted: the root's choice (the plan's top vote) comes first,
    /// so with shamefully-hoist an undeclared `@types/react` is the version the peer plan chose, not the smallest id.
    #[test]
    fn depth_minus_one_takes_a_names_first_entry() {
        let nodes = s(&["@types/react@18.3.0", "@types/react@17.0.0", "lib@1.0.0"]);
        let edges = e(&[("lib@1.0.0", &["@types/react@17.0.0"])]);
        let direct = d(&["@types/react@18.3.0", "lib@1.0.0", "@types/react@17.0.0"]);
        let out = plan(&nodes, &edges, &HashMap::new(), &direct, &names(&["lib"]), &patterns_for(true));
        assert_eq!(out["@types/react"], "@types/react@18.3.0");
    }

    #[test]
    fn aliased_dependency_hoists_under_its_alias() {
        let nodes = s(&["a@1.0.0", "eslint-plugin-real@1.0.0"]);
        let edges = e(&[("a@1.0.0", &["eslint-plugin-real@1.0.0"])]);
        let aliases: HashMap<(String, String), String> = [(("a@1.0.0".to_string(), "eslint-plugin-real@1.0.0".to_string()), "eslint-plugin-alias".to_string())].into_iter().collect();
        let out = plan(&nodes, &edges, &aliases, &d(&["a@1.0.0"]), &HashSet::new(), &patterns_for(false));
        assert_eq!(out.into_iter().collect::<Vec<_>>(), [("eslint-plugin-alias".to_string(), "eslint-plugin-real@1.0.0".to_string())]);
    }
}
