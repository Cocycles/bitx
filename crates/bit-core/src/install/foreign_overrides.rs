//! What a stored dependency graph recorded of the workspace that snapped the component, not of the packages.
//!
//! pnpm applies a workspace's `overrides` to every manifest it reads, peer ranges included, and the graph is made from
//! its lockfile: a workspace overriding `react: 18.3.1` records `"react": "18.3.1"` as the peer range of every package
//! that declares `>=16.8.0`, and another version of a dependency than its dependent asks for (`topbar`, pinning testing
//! 12.1.2, on 16.2.0). The graph doesn't always say so (older ones record no `overrides`). Read as the packages' own,
//! every package "rejects" the installing workspace's react 18.2.0 and some are built against 18.3.1 beside it: two
//! Reacts in one test. Overrides are the installing workspace's to decide (its own are applied to the graphs before
//! this), so the packages' published manifests say what they accept - as legacy's install, which reads them again.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use super::parse_node_id;
use super::peers::split_node_id;
use super::range::{self, Range};
use crate::semver::Semver;

type Edges = BTreeMap<String, BTreeSet<String>>;
/// a package's published manifest, by `name@version` (None: not in the store)
type ManifestOf<'a> = &'a dyn Fn(&str) -> Option<Arc<Value>>;

/// Each package's peer ranges as its manifest declares them, in place of the ones a graph recorded. Returns the peers
/// (package, peer name) a graph had pinned to an exact version the package doesn't: where the version recorded next to
/// it was that workspace's choice too ([`settle_peers`]). `decided`: the version this install gives a package everywhere (its
/// own override, an env's `override` peer): in place of a pinned one, as pnpm applies overrides to peer ranges too.
pub fn restore_peer_ranges(peer_ranges: &mut HashMap<String, Vec<(String, String)>>, manifest_of: ManifestOf, decided: &dyn Fn(&str) -> Option<String>) -> HashSet<(String, String)> {
    let mut pinned = HashSet::new();
    for (id, ranges) in peer_ranges.iter_mut() {
        let Some(m) = manifest_of(id) else { continue };
        for (peer, recorded) in ranges.iter_mut() {
            // (one the manifest doesn't declare - a package extension's - stays as recorded)
            let Some(declared) = m["peerDependencies"][peer.as_str()].as_str().map(range::peer_range) else { continue };
            if declared == *recorded {
                continue;
            }
            let exact = Semver::parse(recorded).is_some();
            if let Some(range) = decided(peer).map(|v| range::peer_range(&v)).filter(|r| exact || r == recorded) {
                *recorded = range;
                continue;
            }
            if exact {
                pinned.insert((id.clone(), peer.clone()));
            }
            *recorded = declared;
        }
    }
    pinned
}

/// A dependency a graph recorded at a version its dependent's manifest doesn't allow.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Outside {
    /// the dependent's node
    pub node: String,
    /// the node it links
    pub dep: String,
    pub name: String,
    /// the range it should be in: its manifest's, or the version an env gives the package everywhere
    pub range: String,
}

/// The dependencies (not peers) of `edges` outside the range their dependent's manifest declares. `link_name`: the name
/// a dependent links one under (an npm alias is left alone); `decided`: a reference (dependent, name, declared range)
/// something else decides - this workspace's overrides, an aspect's one copy, a workspace component. `env_override`: the
/// version an env's `override` peer gives a package everywhere: what a dependency outside its declared range gets.
pub fn dependencies_outside(
    edges: &Edges,
    manifest_of: ManifestOf,
    link_name: &dyn Fn(&str, &str) -> Option<String>,
    decided: &dyn Fn(&str, &str, &str) -> bool,
    env_override: &dyn Fn(&str) -> Option<String>,
) -> Vec<Outside> {
    let mut out = Vec::new();
    for (node, deps) in edges {
        let base = split_node_id(node).0;
        let Some(m) = manifest_of(base) else { continue };
        for dep in deps {
            let Some((name, version)) = parse_node_id(split_node_id(dep).0) else { continue };
            if link_name(node, dep).as_deref() != Some(name.as_str()) || !m["peerDependencies"][name.as_str()].is_null() {
                continue;
            }
            let Some(declared) = m["optionalDependencies"][name.as_str()].as_str().or_else(|| m["dependencies"][name.as_str()].as_str()) else { continue };
            let (Some(r), Some(v)) = (Range::parse(declared), Semver::parse(&version)) else { continue };
            if r.satisfies(&v) || r.satisfies_including_prerelease(&v) || decided(base, &name, declared) {
                continue;
            }
            let range = env_override(&name).unwrap_or_else(|| declared.to_string());
            if range != declared && Range::parse(&range).is_none_or(|r| r.satisfies(&v)) {
                continue;
            }
            out.push(Outside { node: node.clone(), dep: dep.clone(), name, range });
        }
    }
    out
}

/// A peer only packages a graph had pinned to it link (`pinned`, from [`restore_peer_ranges`]) - no other package, and
/// not the root, which `starts` and `at_root` say - was the overrides' version: it goes to the highest version the
/// install's other packages depend on that all of them accept, as pnpm resolves a peer nothing provides
/// (user-event's `@testing-library/dom: >=7.21.4` is the dom the testing library has, not a second one). With none,
/// it stays. `provided`: a peer the workspace gives its packages - their recorded link to it isn't what they get, so it
/// keeps nothing in use (`starts` has the workspace's version). `given`: the version of a package the workspace's root
/// has, which tells a target's variants apart. (The ids naming the peer follow in the optional peers pass:
/// `optional_peers::groups_following`.)
#[allow(clippy::too_many_arguments)]
pub fn settle_peers(
    edges: &mut Edges,
    starts: Vec<String>,
    pinned: &HashSet<(String, String)>,
    peer_ranges: &HashMap<String, Vec<(String, String)>>,
    at_root: &dyn Fn(&str) -> bool,
    provided: &dyn Fn(&str) -> bool,
    given: &dyn Fn(&str) -> Option<String>,
) -> usize {
    if pinned.is_empty() {
        return 0;
    }
    let mut reached: BTreeSet<String> = BTreeSet::new();
    let mut stack = starts;
    while let Some(id) = stack.pop() {
        if reached.insert(id.clone()) {
            let peers = peer_ranges.get(split_node_id(&id).0);
            let from_workspace = |dep: &str| parse_node_id(split_node_id(dep).0).is_some_and(|(name, _)| provided(&name) && peers.is_some_and(|ps| ps.iter().any(|(p, _)| *p == name)));
            stack.extend(edges.get(&id).into_iter().flatten().filter(|d| !from_workspace(d)).cloned());
        }
    }
    let is_pinned = |node: &str, name: &str| pinned.contains(&(split_node_id(node).0.to_string(), name.to_string()));
    // peer name → its nodes something else depends on; and the ones only pinned peers link, with those dependents
    let mut held: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut only_pinned: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for node in &reached {
        for dep in edges.get(node).into_iter().flatten() {
            let Some((name, _)) = parse_node_id(split_node_id(dep).0) else { continue };
            if is_pinned(node, &name) {
                only_pinned.entry((name, dep.clone())).or_default().push(node.clone());
            } else {
                held.entry(name).or_default().insert(dep.clone());
            }
        }
    }
    let version_of = |id: &str| parse_node_id(split_node_id(id).0).and_then(|(_, v)| Semver::parse(&v));
    let mut moved = 0;
    for ((name, dep), dependents) in only_pinned {
        let held = held.get(&name);
        let same_version = |id: &String| split_node_id(id).0 == split_node_id(&dep).0;
        if at_root(&name) || held.is_some_and(|h| h.iter().any(same_version)) {
            continue;
        }
        // what the version has to fit: the dependents' ranges, and those of the packages on top of them that peer on it
        // and link none themselves (they share the dependents' copy)
        let on_top = reached.iter().filter(|p| {
            let deps = edges.get(*p);
            deps.is_some_and(|ds| dependents.iter().any(|d| ds.contains(d))) && !deps.into_iter().flatten().any(|d| parse_node_id(split_node_id(d).0).is_some_and(|(n, _)| n == name))
        });
        let ranges: Option<Vec<Range>> =
            dependents.iter().chain(on_top).flat_map(|n| peer_ranges.get(split_node_id(n).0).into_iter().flatten()).filter(|(q, _)| *q == name).map(|(_, r)| Range::parse(r)).collect();
        // (a range that can't be read says nothing of another version: the recorded one stays)
        let Some(ranges) = ranges else { continue };
        // (a version whose own peers the workspace's versions don't fit isn't one to share)
        let fits_workspace = |id: &str| {
            peer_ranges.get(split_node_id(id).0).into_iter().flatten().all(|(q, r)| match (given(q).and_then(|v| Semver::parse(&v)), Range::parse(r)) {
                (Some(v), Some(r)) => r.satisfies(&v),
                _ => true,
            })
        };
        let candidates: Vec<(Semver, &String)> =
            held.into_iter().flatten().filter_map(|id| Some((version_of(id)?, id))).filter(|(v, id)| ranges.iter().all(|r| r.satisfies(v)) && fits_workspace(id)).collect();
        let Some(version) = candidates.iter().map(|(v, _)| v).max().cloned() else { continue };
        for node in &dependents {
            // the variant built against the peers the dependent is (else the workspace's), then the shortest id, then the
            // first by name
            let mine = groups_of(node);
            let other_peers = |id: &str| groups_of(id).into_iter().filter(|(q, v)| mine.get(q).cloned().or_else(|| given(q)).is_some_and(|have| have != *v)).count();
            let target = candidates.iter().filter(|(v, _)| *v == version).map(|(_, id)| *id).min_by_key(|id| (other_peers(id), id.len(), *id)).cloned();
            let Some(target) = target.filter(|t| t != node) else { continue };
            if let Some(deps) = edges.get_mut(node) {
                deps.remove(&dep);
                deps.insert(target);
                moved += 1;
            }
        }
    }
    moved
}

/// The peers a variant's id names: package → version.
fn groups_of(id: &str) -> HashMap<String, String> {
    split_node_id(id).1.iter().filter_map(|g| parse_node_id(split_node_id(g).0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn edges(pairs: &[(&str, &[&str])]) -> Edges {
        pairs.iter().map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect())).collect()
    }

    fn ranges(l: &[(&str, &str, &str)]) -> HashMap<String, Vec<(String, String)>> {
        let mut out: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for (id, q, r) in l {
            out.entry(id.to_string()).or_default().push((q.to_string(), r.to_string()));
        }
        out
    }

    #[test]
    fn peer_ranges_are_the_manifests() {
        let manifest_of = |id: &str| match id {
            "styled@11.0.0" => Some(Arc::new(json!({ "peerDependencies": { "react": ">=16.8.0" } }))),
            "kit@9.0.0" => Some(Arc::new(json!({ "peerDependencies": { "react": "^18.0.0" } }))),
            _ => None,
        };
        let mut r = ranges(&[("styled@11.0.0", "react", "18.3.1"), ("styled@11.0.0", "extended", "*"), ("kit@9.0.0", "react", "^18.0.0"), ("unknown@1.0.0", "react", "18.3.1")]);
        let pinned = restore_peer_ranges(&mut r, &manifest_of, &|_| None);
        assert_eq!(pinned, HashSet::from([("styled@11.0.0".to_string(), "react".to_string())]));
        assert_eq!(r, ranges(&[("styled@11.0.0", "react", ">=16.8.0"), ("styled@11.0.0", "extended", "*"), ("kit@9.0.0", "react", "^18.0.0"), ("unknown@1.0.0", "react", "18.3.1")]));
        // a version this install gives react everywhere (an override): the pinned range is that one, no other changes
        for recorded in ["18.3.1", "18.2.0"] {
            let mut r = ranges(&[("styled@11.0.0", "react", recorded), ("kit@9.0.0", "react", "^18.0.0")]);
            assert_eq!(restore_peer_ranges(&mut r, &manifest_of, &|name| (name == "react").then(|| "18.2.0".to_string())), HashSet::new());
            assert_eq!(r, ranges(&[("styled@11.0.0", "react", "18.2.0"), ("kit@9.0.0", "react", "^18.0.0")]));
        }
    }

    #[test]
    fn a_dependency_outside_its_dependents_range() {
        let e = edges(&[("topbar@3.0.0(react@18.2.0)", &["testing@16.0.0", "ansi@4.0.0", "react@18.2.0", "util@1.2.0", "mine@2.0.0"])]);
        let manifest_of = |_: &str| Some(Arc::new(json!({ "dependencies": { "testing": "12.0.0", "ansi-cjs": "npm:ansi@^4", "util": "^1.0.0", "mine": "1.0.0" }, "peerDependencies": { "react": "^17" } })));
        let link = |_: &str, d: &str| Some(if d.starts_with("ansi@") { "ansi-cjs".to_string() } else { parse_node_id(d).unwrap().0 });
        let out = dependencies_outside(&e, &manifest_of, &link, &|_, name, _| name == "mine", &|_| None);
        assert_eq!(out, [Outside { node: "topbar@3.0.0(react@18.2.0)".into(), dep: "testing@16.0.0".into(), name: "testing".into(), range: "12.0.0".into() }]);
        // an env's `override` peer: that version stays, another goes to it - and one inside its declared range isn't moved
        for (env, expected) in [("16.0.0", None), ("13.0.0", Some("13.0.0"))] {
            let out = dependencies_outside(&e, &manifest_of, &link, &|_, name, _| name == "mine", &|name| matches!(name, "testing" | "util").then(|| env.to_string()));
            assert_eq!(out.iter().map(|o| (o.name.as_str(), o.range.as_str())).collect::<Vec<_>>(), expected.map(|r| ("testing", r)).into_iter().collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_peer_only_the_overrides_brought_goes_to_the_version_in_use() {
        let graph = || edges(&[("events@12.0.0(dom@10.0.0)", &["dom@10.0.0"]), ("testing@13.0.0", &["dom@8.0.0"]), ("testing@16.0.0", &["dom@10.0.0"])]);
        let pinned = HashSet::from([("events@12.0.0".to_string(), "dom".to_string())]);
        let starts = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (events, dom8, dom10) = ("events@12.0.0(dom@10.0.0)", BTreeSet::from(["dom@8.0.0".to_string()]), BTreeSet::from(["dom@10.0.0".to_string()]));
        let settle = |e: &mut Edges, s: &[&str], range: &str, at_root: bool| settle_peers(e, starts(s), &pinned, &ranges(&[("events@12.0.0", "dom", range)]), &|_| at_root, &|_| false, &|_| None);
        let mut e = graph();
        assert_eq!(settle(&mut e, &[events, "testing@13.0.0"], ">=7.0.0", false), 1);
        assert_eq!(e[events], dom8);
        // another package of the install depends on it, the range rejects the other, the root has the peer: it stays
        for (s, range, at_root) in [(&[events, "testing@13.0.0", "testing@16.0.0"][..], ">=7.0.0", false), (&[events, "testing@13.0.0"][..], ">=9.0.0", false), (&[events, "testing@13.0.0"][..], ">=7.0.0", true)] {
            let mut e = graph();
            assert_eq!(settle(&mut e, s, range, at_root), 0);
            assert_eq!(e[events], dom10);
        }
        // a theme's recorded link to the testing library it peers on keeps nothing in use when the workspace provides it
        for (provided, moved) in [(true, 1), (false, 0)] {
            let mut e = graph();
            e.insert("theme@1.0.0".to_string(), BTreeSet::from(["testing@16.0.0".to_string()]));
            let peers = ranges(&[("events@12.0.0", "dom", ">=7.0.0"), ("theme@1.0.0", "testing", ">=12.0.0")]);
            assert_eq!(settle_peers(&mut e, starts(&[events, "testing@13.0.0", "theme@1.0.0"]), &pinned, &peers, &|_| false, &|name| provided && name == "testing", &|_| None), moved);
        }
    }

    #[test]
    fn a_settled_peer_is_the_variant_on_the_same_peers() {
        let events = "events@12.0.0(dom@10.0.0)(react@18.2.0)";
        let graph = |events: &str| {
            edges(&[(events, &["dom@10.0.0"]), ("a@1.0.0", &["dom@8.0.0(react@17.0.2)"]), ("b@1.0.0", &["dom@8.0.0(react@18.2.0)"]), ("top@1.0.0", &[events])])
        };
        let pinned = HashSet::from([("events@12.0.0".to_string(), "dom".to_string())]);
        let settle = |events: &str, given: Option<&str>, extra: &[(&str, &str, &str)]| {
            let mut e = graph(events);
            let peers = ranges(&[&[("events@12.0.0", "dom", ">=7.0.0")], extra].concat());
            let starts = [events, "a@1.0.0", "b@1.0.0", "top@1.0.0"].iter().map(|s| s.to_string()).collect();
            settle_peers(&mut e, starts, &pinned, &peers, &|_| false, &|_| false, &|name| given.filter(|_| name == "react").map(String::from));
            e[events].iter().next().unwrap().clone()
        };
        // the react the dependent is built against, else the workspace's
        assert_eq!(settle(events, None, &[]), "dom@8.0.0(react@18.2.0)");
        assert_eq!(settle("events@12.0.0(dom@10.0.0)", Some("18.2.0"), &[]), "dom@8.0.0(react@18.2.0)");
        // a package on top of it needs another dom; the dom can't take the workspace's react; a range nothing reads
        assert_eq!(settle(events, None, &[("top@1.0.0", "dom", ">=9.0.0")]), "dom@10.0.0");
        assert_eq!(settle(events, Some("18.2.0"), &[("dom@8.0.0", "react", "^17.0.0")]), "dom@10.0.0");
        assert_eq!(settle(events, None, &[("events@12.0.0", "dom", "not a range")]), "dom@10.0.0");
    }
}
