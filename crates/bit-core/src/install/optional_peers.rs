//! Optional peers, resolved the way pnpm does: from the packages above a dependent (its parent's dependencies, then
//! theirs, up to the importer), never installed when nothing above provides them. A package reached in contexts that
//! provide different versions (or none) becomes one variant per context, named with its peers like pnpm's
//! (`@typescript-eslint/parser@6.19.1(typescript@5.5.3)`); one reached in a single context keeps its suffix-free id.
//!
//! The importers: the workspace root (what is linked at `node_modules/<name>`: the components' dependencies) for the
//! root's packages and the components' own; an env is its own importer (legacy's env root), seeing only the workspace
//! policy's packages (pnpm's `resolvePeersFromWorkspaceRoot`) - so the env's eslint parser gets no typescript unless
//! the env depends on one, as in a capsule, and Node finds the env's own copy.
//!
//! Required peers keep their workspace version (`peers.rs`) - except one whose declared range rejects it
//! (react-swipeable's `"react": "^16.8.3 || ^17"` in a React 19 workspace): pnpm still resolves it from the context, out
//! of range (it only warns), so it's one instance with its dependents' copy. Those are resolved here like optional
//! ones, but keep the version they have when nothing above provides one (autoInstallPeers installed it).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use super::parse_node_id;
use super::peers::split_node_id;

/// The install's graph and what this pass needs to know about it.
pub struct Graph<'a> {
    /// node id → its dependency node ids
    pub edges: &'a BTreeMap<String, BTreeSet<String>>,
    /// package id (`name@version`) → its optional peer names
    pub optional: &'a HashMap<String, BTreeSet<String>>,
    /// package id (`name@version`) → its required peer names that resolve from the context too (see above)
    pub required: &'a HashMap<String, BTreeSet<String>>,
    /// the name a dependent links a dependency under (an npm alias, else the dependency's name)
    pub link_name: &'a dyn Fn(&str, &str) -> String,
    /// nodes never rewritten (workspace components, other platforms' binaries)
    pub fixed: &'a dyn Fn(&str) -> bool,
}

/// Where a start node is installed from.
pub struct Starts<'a> {
    /// name → node linked at the workspace root
    pub root: &'a BTreeMap<String, String>,
    /// names the workspace policy declares (the root importer's own dependencies)
    pub policy: &'a BTreeSet<String>,
    /// package ids (`name@version`) of envs: their own importers
    pub envs: &'a HashSet<String>,
    /// other nodes something outside the graph links to (components' own copies): the root's context
    pub extra: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Resolved {
    /// the rewritten graph: node id → dependencies
    pub edges: BTreeMap<String, BTreeSet<String>>,
    /// a start node's id → the id it has now (only those that changed)
    pub renamed: HashMap<String, String>,
}

/// A node in a context: the original node and what its missing peer names resolve to (another virtual node, or none).
struct VNode {
    orig: String,
    resolved: Vec<Option<usize>>,
    deps: Vec<usize>,
}

struct Pass<'a> {
    g: &'a Graph<'a>,
    /// node → peer names its subtree needs from above it (its own optional peers, and its dependencies' not provided
    /// in between), in name order
    missing: HashMap<String, Vec<String>>,
    /// every name some node's subtree needs from above (the only ones a context records)
    wanted: HashSet<String>,
    nodes: Vec<VNode>,
    interned: HashMap<(String, Vec<Option<usize>>), usize>,
    /// original nodes reached in some context
    reached: HashSet<String>,
}

pub fn resolve(g: &Graph, starts: &Starts) -> Resolved {
    let missing = missing_peers(g);
    let wanted: HashSet<String> = missing.values().flatten().cloned().collect();
    let mut p = Pass { g, missing, wanted, nodes: Vec::new(), interned: HashMap::new(), reached: HashSet::new() };
    let is_env = |id: &str| starts.envs.contains(split_node_id(id).0);

    // the root's packages see each other (the root importer's dependencies)
    let mut root_scope: BTreeMap<String, usize> = BTreeMap::new();
    let mut root_out: BTreeMap<String, usize> = BTreeMap::new();
    let roots: Vec<(String, String)> = starts.root.iter().filter(|(_, id)| !is_env(id)).map(|(n, id)| (n.clone(), id.clone())).collect();
    p.visit_siblings(&roots, &mut root_scope, &mut root_out);
    // envs: their own importers, with the policy's packages
    let policy_scope: BTreeMap<String, usize> = root_scope.iter().filter(|(n, _)| starts.policy.contains(*n)).map(|(n, v)| (n.clone(), *v)).collect();
    let mut start_of: BTreeMap<String, usize> = BTreeMap::new();
    for (name, id) in starts.root.iter().filter(|(_, id)| is_env(id)) {
        let v = p.visit(id, &policy_scope);
        root_out.insert(name.clone(), v);
    }
    for (name, id) in starts.root {
        start_of.entry(id.clone()).or_insert(root_out[name]);
    }
    // the rest: envs not at the root, components' own copies, and whatever nothing reached (each in its importer's
    // context, so every node of the graph is laid out)
    let extra: HashSet<&String> = starts.extra.iter().collect();
    for id in starts.extra.iter().chain(g.edges.keys()) {
        if start_of.contains_key(id) || (!extra.contains(id) && !is_env(id) && p.reached.contains(id.as_str())) {
            continue;
        }
        let v = if is_env(id) { p.visit(id, &policy_scope) } else { p.visit(id, &root_scope) };
        start_of.insert(id.clone(), v);
    }
    p.emit(&start_of)
}

impl Pass<'_> {
    fn name(id: &str) -> String {
        parse_node_id(id).map(|(n, _)| n).unwrap_or_default()
    }

    fn optional(&self, id: &str) -> Option<&BTreeSet<String>> {
        self.g.optional.get(split_node_id(id).0)
    }

    fn required(&self, id: &str) -> Option<&BTreeSet<String>> {
        self.g.required.get(split_node_id(id).0)
    }

    /// A node's required context peer `q` resolved to something other than what its id records: it needs its own id.
    fn rewired(&self, v: usize) -> bool {
        let n = &self.nodes[v];
        let Some(required) = self.required(&n.orig) else { return false };
        let missing = self.missing.get(&n.orig).cloned().unwrap_or_default();
        let groups = split_node_id(&n.orig).1;
        missing.iter().zip(&n.resolved).any(|(q, r)| {
            let Some(p) = r.filter(|_| required.contains(q)) else { return false };
            let provider = split_node_id(&self.nodes[p].orig).0;
            !groups.contains(&provider)
        })
    }

    /// The node in `scope`'s context.
    fn visit(&mut self, orig: &str, scope: &BTreeMap<String, usize>) -> usize {
        let missing = self.missing.get(orig).cloned().unwrap_or_default();
        let resolved: Vec<Option<usize>> = missing.iter().map(|q| scope.get(q).copied()).collect();
        let key = (orig.to_string(), resolved.clone());
        if let Some(&v) = self.interned.get(&key) {
            return v;
        }
        let v = self.nodes.len();
        self.nodes.push(VNode { orig: orig.to_string(), resolved: resolved.clone(), deps: Vec::new() });
        self.interned.insert(key, v);
        self.reached.insert(orig.to_string());
        // (a workspace component's or another platform's package: its dependencies as they are)
        let fixed = (self.g.fixed)(orig);
        // the peers it gets from above: its optional ones, and its required context peers something above provides
        let mut from_above = if fixed { BTreeSet::new() } else { self.optional(orig).cloned().unwrap_or_default() };
        if !fixed {
            let required = self.required(orig).cloned().unwrap_or_default();
            from_above.extend(missing.iter().zip(&resolved).filter(|(q, r)| r.is_some() && required.contains(*q)).map(|(q, _)| q.clone()));
        }
        // its dependencies (not its peers from above) see each other and it
        let mut child_scope = scope.clone();
        let me = Self::name(orig);
        if self.wanted.contains(&me) {
            child_scope.insert(me, v);
        }
        let children: Vec<(String, String)> = self
            .g
            .edges
            .get(orig)
            .into_iter()
            .flatten()
            .map(|d| ((self.g.link_name)(orig, d), d.clone()))
            .filter(|(link, _)| !from_above.contains(link))
            .collect();
        let mut out: BTreeMap<String, usize> = BTreeMap::new();
        self.visit_siblings(&children, &mut child_scope, &mut out);
        let mut deps: Vec<usize> = out.into_values().collect();
        for (q, r) in missing.iter().zip(&resolved) {
            if let (true, Some(p)) = (from_above.contains(q), r) {
                deps.push(*p);
            }
        }
        self.nodes[v].deps = deps;
        v
    }

    /// Siblings (one parent's dependencies, or the root's): those whose subtrees need nothing from above first, then
    /// the others twice - once to learn what each sibling is in this context, once with all of them known.
    fn visit_siblings(&mut self, children: &[(String, String)], scope: &mut BTreeMap<String, usize>, out: &mut BTreeMap<String, usize>) {
        let empty = BTreeMap::new();
        let mut pending: Vec<&(String, String)> = Vec::new();
        for c in children {
            if self.missing.get(&c.1).is_none_or(|m| m.is_empty()) {
                let v = self.visit(&c.1, &empty);
                if self.wanted.contains(&c.0) {
                    scope.insert(c.0.clone(), v);
                }
                out.insert(c.0.clone(), v);
            } else {
                pending.push(c);
            }
        }
        for round in 0..2 {
            for (link, id) in &pending {
                let v = self.visit(id, scope);
                if self.wanted.contains(link) {
                    scope.insert(link.clone(), v);
                }
                if round == 1 {
                    out.insert(link.clone(), v);
                }
            }
        }
    }

    /// The graph the starts reach, each virtual node under an id: the original's when it's the only context of that
    /// node, else the base id with the peers this context resolved.
    fn emit(&self, start_of: &BTreeMap<String, usize>) -> Resolved {
        let mut reach: Vec<usize> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::new();
        let mut queue: VecDeque<usize> = start_of.values().copied().collect();
        while let Some(v) = queue.pop_front() {
            if seen.insert(v) {
                reach.push(v);
                queue.extend(self.nodes[v].deps.iter().copied());
            }
        }
        reach.sort();
        let mut contexts: HashMap<&str, usize> = HashMap::new();
        for &v in &reach {
            *contexts.entry(self.nodes[v].orig.as_str()).or_default() += 1;
        }
        let mut id_of: HashMap<usize, String> = HashMap::new();
        for &v in &reach {
            let n = &self.nodes[v];
            let id = if contexts[n.orig.as_str()] == 1 && !self.rewired(v) { n.orig.clone() } else { self.variant_id(v) };
            id_of.insert(v, id);
        }
        // ...and its peer groups name the versions it links: a node kept under its original id (one context) whose
        // optional peer this context resolved to another version (`vite@8(@types/node@18)` given the root's
        // @types/node 22), or whose peer is laid out as another variant here (`css-loader(webpack@5(postcss@8.4))`
        // linking the `webpack@5(postcss@8.5)` this context made), would name one version in its directory and link
        // another. Renamed until no group changes: a renamed peer renames the ids that nest it
        for _ in 0..8 {
            let mut changed = false;
            for &v in &reach {
                let deps: Vec<&String> = self.nodes[v].deps.iter().map(|d| &id_of[d]).collect();
                let id = &id_of[&v];
                let followed = groups_following(id, &deps);
                if followed != *id {
                    id_of.insert(v, followed);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut out = Resolved::default();
        for &v in &reach {
            let id = &id_of[&v];
            // (two contexts named alike - peers resolved to variants of one package, or one renamed to the versions it
            // links - are one node: the one with the most dependencies, then the first - never a copy without a peer
            // the other links)
            let deps: BTreeSet<String> = self.nodes[v].deps.iter().map(|d| id_of[d].clone()).filter(|d| d != id).collect();
            if out.edges.get(id).is_some_and(|have| have.len() >= deps.len()) {
                continue;
            }
            out.edges.insert(id.clone(), deps);
        }
        for (orig, v) in start_of {
            if id_of[v] != *orig {
                out.renamed.insert(orig.clone(), id_of[v].clone());
            }
        }
        out
    }

    /// `name@version` with the original's other peer groups and this context's resolved peers, sorted.
    fn variant_id(&self, v: usize) -> String {
        let n = &self.nodes[v];
        let missing = self.missing.get(&n.orig).cloned().unwrap_or_default();
        let (base, groups) = split_node_id(&n.orig);
        // (a required peer nothing above provides keeps its version)
        let required = self.required(&n.orig);
        let kept = |q: &String| required.is_some_and(|r| r.contains(q)) && missing.iter().zip(&n.resolved).any(|(m, r)| m == q && r.is_none());
        let mut set: BTreeSet<String> = groups.iter().filter(|g| { let q = Self::name(g); !missing.contains(&q) || kept(&q) }).map(|g| g.to_string()).collect();
        for (q, r) in missing.iter().zip(&n.resolved) {
            if let Some(p) = r {
                let provider = split_node_id(&self.nodes[*p].orig).0;
                let version = parse_node_id(provider).map(|(_, v)| v).unwrap_or_default();
                set.insert(format!("{q}@{version}"));
            }
        }
        format!("{base}{}", set.iter().map(|g| format!("({g})")).collect::<String>())
    }
}

/// `id` with each peer group following the dependency of that name it links ([`group_following`]); groups naming
/// nothing it links (an optional peer nothing above provides) stay as they are.
fn groups_following(id: &str, deps: &[&String]) -> String {
    let (base, groups) = split_node_id(id);
    let mut out = base.to_string();
    for g in groups {
        let name = Pass::name(g);
        let linked = deps.iter().find(|d| Pass::name(d) == name);
        out.push('(');
        out.push_str(&linked.map_or_else(|| g.to_string(), |d| group_following(g, d)));
        out.push(')');
    }
    out
}

/// A peer group (`webpack@5.106.2(postcss@8.4.19)`) as the node it names (`webpack@5.106.2(postcss@8.5.14)(…)`):
/// the node's version, and each nested group at the node's - in the group's order, so a group that already agrees is
/// unchanged. A nested group the node has none of goes: the node was laid out where nothing provides that peer
/// (`webpack@5.106.2(postcss@8.4.19)` naming the `webpack@5.106.2` a context without postcss made - the slot it links
/// has no postcss 8.4.19, and the name would say it has).
fn group_following(group: &str, node: &str) -> String {
    let (gbase, nested) = split_node_id(group);
    let (nbase, node_groups) = split_node_id(node);
    let mut out = if Pass::name(gbase) == Pass::name(nbase) { nbase.to_string() } else { gbase.to_string() };
    for h in nested {
        let name = Pass::name(h);
        if let Some(x) = node_groups.iter().find(|x| Pass::name(x) == name) {
            out.push('(');
            out.push_str(&group_following(h, x));
            out.push(')');
        }
    }
    out
}

/// node → the peer names its subtree needs from above: its own optional (and required context) peers, and what its
/// dependencies need that it doesn't provide (its own name, its dependencies' names). Worked up from the nodes with them.
fn missing_peers(g: &Graph) -> HashMap<String, Vec<String>> {
    let mut missing: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut provided: HashMap<&str, HashSet<String>> = HashMap::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut ids: BTreeSet<&String> = g.edges.keys().collect();
    ids.extend(g.edges.values().flatten());
    for id in &ids {
        if (g.fixed)(id) {
            continue;
        }
        let base = split_node_id(id).0;
        let own: Option<BTreeSet<String>> = match (g.optional.get(base), g.required.get(base)) {
            (None, None) => None,
            (o, r) => Some(o.into_iter().chain(r).flatten().cloned().collect()),
        };
        let mut names: HashSet<String> = HashSet::new();
        names.insert(Pass::name(id));
        for d in g.edges.get(*id).into_iter().flatten() {
            let link = (g.link_name)(id, d);
            if own.as_ref().is_some_and(|o| o.contains(&link)) {
                continue;
            }
            names.insert(link);
            parents.entry(d.as_str()).or_default().push(id.as_str());
        }
        provided.insert(id.as_str(), names);
        if let Some(own) = own.filter(|o| !o.is_empty()) {
            missing.insert(id.to_string(), own);
            queue.push_back(id.to_string());
        }
    }
    while let Some(n) = queue.pop_front() {
        let need: Vec<String> = missing.get(&n).map(|m| m.iter().cloned().collect()).unwrap_or_default();
        for p in parents.get(n.as_str()).into_iter().flatten() {
            let mut grew = false;
            for q in &need {
                if provided.get(p).is_some_and(|names| names.contains(q)) {
                    continue;
                }
                grew |= missing.entry(p.to_string()).or_default().insert(q.clone());
            }
            if grew {
                queue.push_back(p.to_string());
            }
        }
    }
    missing.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(pairs: &[(&str, &[&str])]) -> BTreeMap<String, BTreeSet<String>> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect())).collect()
    }

    fn run(edges: &BTreeMap<String, BTreeSet<String>>, optional: &[(&str, &[&str])], root: &[(&str, &str)], envs: &[&str]) -> Resolved {
        run_required(edges, optional, &[], root, envs)
    }

    fn run_required(edges: &BTreeMap<String, BTreeSet<String>>, optional: &[(&str, &[&str])], required: &[(&str, &[&str])], root: &[(&str, &str)], envs: &[&str]) -> Resolved {
        let names = |l: &[(&str, &[&str])]| -> HashMap<String, BTreeSet<String>> { l.iter().map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect())).collect() };
        let optional = names(optional);
        let required = names(required);
        let link = |_: &str, d: &str| parse_node_id(d).map(|(n, _)| n).unwrap_or_default();
        let fixed = |_: &str| false;
        let g = Graph { edges, optional: &optional, required: &required, link_name: &link, fixed: &fixed };
        let root: BTreeMap<String, String> = root.iter().map(|(n, id)| (n.to_string(), id.to_string())).collect();
        let envs: HashSet<String> = envs.iter().map(|s| s.to_string()).collect();
        resolve(&g, &Starts { root: &root, policy: &BTreeSet::new(), envs: &envs, extra: vec![] })
    }

    #[test]
    fn an_optional_peer_comes_from_the_parent_or_is_not_linked() {
        // (a lock that merged peer variants listed every typescript on the parser)
        let edges = graph(&[
            ("env-a@1.0.0", &["parser@6.0.0", "typescript@5.5.3"]),
            ("env-b@1.0.0", &["parser@6.0.0", "typescript@6.0.3"]),
            ("env-c@1.0.0", &["parser@6.0.0"]),
            ("parser@6.0.0", &["estree@6.0.0", "typescript@5.5.3", "typescript@6.0.3"]),
            ("estree@6.0.0", &["typescript@5.5.3", "typescript@6.0.3"]),
        ]);
        let optional = [("parser@6.0.0", &["typescript"][..]), ("estree@6.0.0", &["typescript"][..])];
        let r = run(&edges, &optional, &[("env-a", "env-a@1.0.0"), ("env-b", "env-b@1.0.0"), ("env-c", "env-c@1.0.0")], &[]);
        let deps = |id: &str| r.edges.get(id).cloned().unwrap_or_else(|| panic!("{id} in {:#?}", r.edges));
        assert!(deps("env-a@1.0.0").contains("parser@6.0.0(typescript@5.5.3)"));
        assert!(deps("env-b@1.0.0").contains("parser@6.0.0(typescript@6.0.3)"));
        assert!(deps("env-c@1.0.0").contains("parser@6.0.0"));
        assert_eq!(deps("parser@6.0.0(typescript@5.5.3)"), ["estree@6.0.0(typescript@5.5.3)", "typescript@5.5.3"].iter().map(|s| s.to_string()).collect());
        assert_eq!(deps("estree@6.0.0(typescript@6.0.3)"), ["typescript@6.0.3".to_string()].into());
        // nothing above env-c provides typescript: not linked at all
        assert_eq!(deps("parser@6.0.0"), ["estree@6.0.0".to_string()].into());
        assert!(deps("estree@6.0.0").is_empty());
    }

    #[test]
    fn one_context_keeps_the_id_and_envs_dont_see_the_root() {
        let edges = graph(&[("env@1.0.0", &["parser@6.0.0"]), ("parser@6.0.0", &["typescript@5.9.2"]), ("app@1.0.0", &[])]);
        let optional = [("parser@6.0.0", &["typescript"][..])];
        // typescript is at the root; the env is its own importer
        let r = run(&edges, &optional, &[("env", "env@1.0.0"), ("typescript", "typescript@5.9.2"), ("app", "app@1.0.0")], &["env@1.0.0"]);
        assert_eq!(r.edges["env@1.0.0"], ["parser@6.0.0".to_string()].into());
        assert!(r.edges["parser@6.0.0"].is_empty(), "{:#?}", r.edges);
        assert!(r.renamed.is_empty());
    }

    #[test]
    fn the_root_provides_to_its_packages() {
        let edges = graph(&[("parser@6.0.0", &[]), ("typescript@5.9.2", &[])]);
        let optional = [("parser@6.0.0", &["typescript"][..])];
        let r = run(&edges, &optional, &[("parser", "parser@6.0.0"), ("typescript", "typescript@5.9.2")], &[]);
        assert_eq!(r.edges["parser@6.0.0"], ["typescript@5.9.2".to_string()].into());
    }

    #[test]
    fn a_required_context_peer_follows_its_context_and_keeps_its_version_without_one() {
        // swipe's react range rejects the root's 19: a stored graph left it with 18
        let edges = graph(&[
            ("swipe@6.0.0(react@18.0.0)", &["react@18.0.0"]),
            ("theme@1.0.0(react@18.0.0)", &["brand@1.0.0(react@18.0.0)", "react@18.0.0"]),
            ("brand@1.0.0(react@18.0.0)", &["react@18.0.0"]),
            ("old-lib@1.0.0", &["react@17.0.0", "swipe@6.0.0(react@18.0.0)"]),
            ("env@1.0.0", &["swipe@6.0.0(react@18.0.0)"]),
            ("react@19.0.0", &[]),
        ]);
        let required = [("swipe@6.0.0", &["react"][..]), ("theme@1.0.0", &["react"][..]), ("brand@1.0.0", &["react"][..])];
        let root = [("swipe", "swipe@6.0.0(react@18.0.0)"), ("theme", "theme@1.0.0(react@18.0.0)"), ("old-lib", "old-lib@1.0.0"), ("env", "env@1.0.0"), ("react", "react@19.0.0")];
        let r = run_required(&edges, &[], &required, &root, &["env@1.0.0"]);
        let set = |l: &[&str]| -> BTreeSet<String> { l.iter().map(|s| s.to_string()).collect() };
        // the root's: its react, renamed for it; their dependencies too
        assert_eq!(r.renamed["swipe@6.0.0(react@18.0.0)"], "swipe@6.0.0(react@19.0.0)");
        assert_eq!(r.edges["swipe@6.0.0(react@19.0.0)"], set(&["react@19.0.0"]));
        assert_eq!(r.edges[&r.renamed["theme@1.0.0(react@18.0.0)"]], set(&["brand@1.0.0(react@19.0.0)", "react@19.0.0"]));
        assert_eq!(r.edges["brand@1.0.0(react@19.0.0)"], set(&["react@19.0.0"]));
        // a package depending on another react provides it
        assert_eq!(r.edges["old-lib@1.0.0"], set(&["react@17.0.0", "swipe@6.0.0(react@17.0.0)"]));
        // nothing above the env's provides one (the env is its own importer): it keeps what it had
        assert_eq!(r.edges["env@1.0.0"], set(&["swipe@6.0.0(react@18.0.0)"]));
        assert_eq!(r.edges["swipe@6.0.0(react@18.0.0)"], set(&["react@18.0.0"]));
    }

    #[test]
    fn a_variant_in_one_context_is_named_after_the_optional_peer_it_resolves_to() {
        // (a stored graph's variant, recorded where types 18 was its context, reached here from the root only)
        let edges = graph(&[("bundler@8.0.0(types@18.0.0)", &["types@18.0.0"]), ("types@22.0.0", &[])]);
        let optional = [("bundler@8.0.0", &["types"][..])];
        let r = run(&edges, &optional, &[("bundler", "bundler@8.0.0(types@18.0.0)"), ("types", "types@22.0.0")], &[]);
        assert_eq!(r.renamed["bundler@8.0.0(types@18.0.0)"], "bundler@8.0.0(types@22.0.0)", "{:#?}", r.edges);
        assert_eq!(r.edges["bundler@8.0.0(types@22.0.0)"], ["types@22.0.0".to_string()].into());
        assert!(!r.edges.contains_key("bundler@8.0.0(types@18.0.0)"), "{:#?}", r.edges);
    }

    #[test]
    fn a_nested_peer_group_names_the_variant_it_links() {
        // the loader's own css is 8.5; its bundler (a required peer, laid out under it) gets the minifier's optional
        // css from it - a variant other than the one the legacy-recorded group names (css 8.4); the root's bundler
        // has none
        let edges = graph(&[
            ("loader@6.0.0(bundler@5.0.0(css@8.4.0))", &["bundler@5.0.0", "css@8.5.0"]),
            ("bundler@5.0.0", &["minifier@5.0.0"]),
            ("minifier@5.0.0", &["bundler@5.0.0"]),
        ]);
        let optional = [("minifier@5.0.0", &["css"][..])];
        let r = run(&edges, &optional, &[("loader", "loader@6.0.0(bundler@5.0.0(css@8.4.0))"), ("bundler", "bundler@5.0.0")], &[]);
        let loader = &r.renamed["loader@6.0.0(bundler@5.0.0(css@8.4.0))"];
        assert_eq!(loader, "loader@6.0.0(bundler@5.0.0(css@8.5.0))", "{:#?}", r.edges);
        assert_eq!(r.edges[loader], ["bundler@5.0.0(css@8.5.0)", "css@8.5.0"].iter().map(|s| s.to_string()).collect());
    }

    #[test]
    fn a_nested_peer_the_linked_variant_has_none_of_leaves_the_name() {
        // a graph recorded the middleware where css 8.4 was the bundler's context; at the root nothing provides css, so
        // its bundler is the variant with none (the app's, beside its css, the one with 8.4) - and the middleware's id,
        // which nests it, names it so
        let edges = graph(&[
            ("app@1.0.0", &["bundler@5.0.0(css@8.4.0)", "css@8.4.0"]),
            ("middleware@5.0.0(bundler@5.0.0(css@8.4.0))", &["bundler@5.0.0(css@8.4.0)"]),
            ("bundler@5.0.0(css@8.4.0)", &["minifier@5.0.0(bundler@5.0.0(css@8.4.0))(css@8.4.0)"]),
            ("minifier@5.0.0(bundler@5.0.0(css@8.4.0))(css@8.4.0)", &["bundler@5.0.0(css@8.4.0)", "css@8.4.0"]),
        ]);
        let optional = [("minifier@5.0.0", &["css"][..])];
        let r = run(&edges, &optional, &[("app", "app@1.0.0"), ("middleware", "middleware@5.0.0(bundler@5.0.0(css@8.4.0))")], &[]);
        let middleware = r.renamed.get("middleware@5.0.0(bundler@5.0.0(css@8.4.0))").cloned().unwrap_or_else(|| panic!("{:#?}", r.edges));
        assert_eq!(middleware, "middleware@5.0.0(bundler@5.0.0)", "{:#?}", r.edges);
        assert_eq!(r.edges[&middleware], ["bundler@5.0.0".to_string()].into(), "{:#?}", r.edges);
        assert_eq!(r.edges["bundler@5.0.0"], ["minifier@5.0.0(bundler@5.0.0)".to_string()].into(), "{:#?}", r.edges);
        // (the app's bundler: css 8.4 in its context, and so in the minifier's id)
        assert!(r.edges["app@1.0.0"].contains("bundler@5.0.0(css@8.4.0)"), "{:#?}", r.edges);
        assert!(r.edges["bundler@5.0.0(css@8.4.0)"].contains("minifier@5.0.0(bundler@5.0.0(css@8.4.0))(css@8.4.0)"), "{:#?}", r.edges);
    }

    #[test]
    fn a_group_follows_only_what_the_node_has() {
        assert_eq!(group_following("webpack@5.0.0(postcss@8.4.0)", "webpack@5.0.0(esbuild@0.14.0)(postcss@8.5.0)"), "webpack@5.0.0(postcss@8.5.0)");
        // (agreeing already: unchanged)
        assert_eq!(group_following("webpack@5.0.0(postcss@8.5.0)", "webpack@5.0.0(esbuild@0.14.0)(postcss@8.5.0)"), "webpack@5.0.0(postcss@8.5.0)");
        // (a nested peer the node has none of - laid out where nothing provides it - goes, at every depth)
        assert_eq!(group_following("webpack@5.0.0(postcss@8.5.0)(zod@3.0.0)", "webpack@5.0.0(postcss@8.5.0)"), "webpack@5.0.0(postcss@8.5.0)");
        assert_eq!(group_following("webpack@5.0.0(postcss@8.4.0)", "webpack@5.0.0"), "webpack@5.0.0");
        assert_eq!(group_following("plugin@1.0.0(webpack@5.0.0(postcss@8.4.0))", "plugin@1.0.0(webpack@5.0.0)"), "plugin@1.0.0(webpack@5.0.0)");
        assert_eq!(group_following("webpack@5.0.0", "webpack@5.0.0(postcss@8.5.0)"), "webpack@5.0.0");
        let deps = ["react@19.0.0".to_string(), "react-dom@19.0.0(react@19.0.0)".to_string()];
        let deps: Vec<&String> = deps.iter().collect();
        // (a group naming nothing it links stays)
        assert_eq!(groups_following("hooks@8.0.0(react-dom@19.1.0)(react@18.0.0)(renderer@19.0.0)", &deps), "hooks@8.0.0(react-dom@19.0.0)(react@19.0.0)(renderer@19.0.0)");
    }
}
