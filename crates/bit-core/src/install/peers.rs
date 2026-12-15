//! Peers (and `@types`) are resolved once for the workspace: one version of each, the highest that
//! satisfies every constraint (envs' `supportedRange`, workspace pins), `@types/X` following `X`.
//! Packages that peer-depend on them are rewritten to that one copy, so peer variants collapse
//! (`@apollo/client@3.12.11(react@18.3.1)` and `…(react@17.0.2)` become one). Unsatisfiable constraints
//! are reported as conflicts; the workspace still gets one version (nesting is for apps only).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::range::Range;
use crate::semver::Semver;

/// Who asks for what: (`env teambit.cloud/envs/cloud-react@0.1.1`, `^16.8.0 || ^17.0.0`).
pub type Constraints = BTreeMap<String, Vec<(String, String)>>;

#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    pub name: String,
    pub chosen: String,
    /// constraints the chosen version doesn't satisfy
    pub unsatisfied: Vec<(String, String)>,
}

#[derive(Debug, Default)]
pub struct PeerPlan {
    /// peer name → the workspace's one version
    pub chosen: BTreeMap<String, String>,
    pub conflicts: Vec<Conflict>,
}

/// Choose one version per peer among `available` (installed versions → how many places use them): of
/// those satisfying every constraint, the one the workspace uses most (least change), then the highest;
/// when none satisfies all, the one satisfying the most (reported as a conflict). `@types/X` matches
/// `X`'s major.minor when it can (else its major).
/// `peer_ranges`: each package version's own (non-optional) peerDependencies (`react-dom@19.2.8` → react
/// `^19.2.8`). A version is a candidate only when the peers chosen before it satisfy them, so packages
/// are chosen after the peers they depend on: no react-dom whose react isn't the workspace's.
pub fn plan(
    peers: &BTreeSet<String>,
    constraints: &Constraints,
    available: &BTreeMap<String, BTreeMap<String, usize>>,
    peer_ranges: &HashMap<String, Vec<(String, String)>>,
) -> PeerPlan {
    plan_weighted(peers, constraints, available, peer_ranges, &HashMap::new())
}

/// `plan`, with each constraint's weight (`weights`: who → how many components it speaks for, e.g. an env → the
/// components using it; 1 when absent). When no version satisfies every constraint, the one satisfying the heaviest
/// share wins - the envs most of the workspace uses, like legacy - before how much the plan happens to use each.
pub fn plan_weighted(
    peers: &BTreeSet<String>,
    constraints: &Constraints,
    available: &BTreeMap<String, BTreeMap<String, usize>>,
    peer_ranges: &HashMap<String, Vec<(String, String)>>,
    weights: &HashMap<String, usize>,
) -> PeerPlan {
    let mut out = PeerPlan::default();
    let parse = |v: &str| Semver::parse(v);
    for name in order(peers, available, peer_ranges) {
        let name = &name;
        let Some(versions) = available.get(name) else {
            continue;
        };
        let mut cands: Vec<(Semver, &String)> = versions
            .keys()
            .filter_map(|v| parse(v).map(|s| (s, v)))
            .collect();
        cands.sort_by(|a, b| b.0.cmp(&a.0)); // highest first
        if cands.is_empty() {
            continue;
        }
        // only versions whose own peers are satisfied by what's chosen (when any is available)
        let compatible = |v: &str| {
            peer_ranges
                .get(&format!("{name}@{v}"))
                .into_iter()
                .flatten()
                .all(|(q, range)| {
                    match (
                        out.chosen.get(q).and_then(|c| parse(c)),
                        Range::parse(range),
                    ) {
                        (Some(c), Some(r)) => r.satisfies(&c),
                        _ => true,
                    }
                })
        };
        if cands.iter().any(|(_, v)| compatible(v)) {
            cands.retain(|(_, v)| compatible(v));
        }
        // @types/X follows X (an @types package doesn't declare it) - a hard rule unless the @types package is
        // declared itself (an env's @types/jest is what its specs are written against, whatever jest is)
        let mut rules: Vec<(String, String)> = constraints.get(name).cloned().unwrap_or_default();
        let declared_itself = !rules.is_empty();
        if let Some(base) = types_target(name) {
            if let Some(v) = out.chosen.get(&base).and_then(|v| parse(v)) {
                let mm = format!("~{}.{}.0", v.major, v.minor);
                let rule = if cands
                    .iter()
                    .any(|(s, _)| Range::parse(&mm).is_some_and(|r| r.satisfies(s)))
                {
                    mm
                } else {
                    format!("^{}.0.0", v.major)
                };
                // following is a hard rule: only versions that match the leader are candidates (when any is
                // available); the other constraints choose among them
                if let Some(r) = Range::parse(&rule).filter(|_| !declared_itself) {
                    if cands.iter().any(|(s, _)| r.satisfies(s)) {
                        cands.retain(|(s, _)| r.satisfies(s));
                    }
                }
                rules.push((format!("{base}@{v}"), rule));
            }
        }
        // the workspace's own pin (workspace.jsonc) is the root's version, like legacy: when an available version
        // satisfies it, only those are candidates (envs wanting another one are reported, and keep theirs nested)
        for (_, r) in rules.iter().filter(|(who, _)| who == "workspace.jsonc") {
            if let Some(r) = Range::parse(r) {
                if cands.iter().any(|(s, _)| r.satisfies(s)) {
                    cands.retain(|(s, _)| r.satisfies(s));
                }
            }
        }
        let parsed: Vec<(String, String, Option<Range>)> = rules
            .iter()
            .map(|(who, r)| (who.clone(), r.clone(), Range::parse(r)))
            .collect();
        let satisfied = |s: &Semver| {
            parsed
                .iter()
                .filter(|(_, _, r)| r.as_ref().is_none_or(|r| r.satisfies(s)))
                .count()
        };
        // (no weights: every version weighs the same, and the least-change rule below decides as it always did)
        let weight = |s: &Semver| -> usize {
            if weights.is_empty() {
                return 0;
            }
            parsed
                .iter()
                .filter(|(_, _, r)| r.as_ref().is_none_or(|r| r.satisfies(s)))
                .map(|(who, _, _)| weights.get(who).copied().unwrap_or(1))
                .sum()
        };
        let uses = |v: &String| versions.get(v).copied().unwrap_or(0);
        let all = parsed.len();
        // a version satisfying everyone: the most used of those; none: keep what the workspace uses most (least
        // change) - except @types, whose declarations are what code is written against: the one satisfying the
        // most of them. the conflict is reported
        let types_pkg = name.starts_with("@types/");
        let best = match cands
            .iter()
            .filter(|c| satisfied(&c.0) == all)
            .max_by(|a, b| uses(a.1).cmp(&uses(b.1)).then(a.0.cmp(&b.0)))
        {
            Some(b) => b,
            None if types_pkg => cands
                .iter()
                .max_by(|a, b| {
                    satisfied(&a.0)
                        .cmp(&satisfied(&b.0))
                        .then(uses(a.1).cmp(&uses(b.1)))
                        .then(a.0.cmp(&b.0))
                })
                .unwrap(),
            None => cands
                .iter()
                .max_by(|a, b| {
                    weight(&a.0)
                        .cmp(&weight(&b.0))
                        .then(uses(a.1).cmp(&uses(b.1)))
                        .then(satisfied(&a.0).cmp(&satisfied(&b.0)))
                        .then(a.0.cmp(&b.0))
                })
                .unwrap(),
        };
        let unsatisfied: Vec<(String, String)> = parsed
            .iter()
            .filter(|(_, _, r)| r.as_ref().is_some_and(|r| !r.satisfies(&best.0)))
            .map(|(w, r, _)| (w.clone(), r.clone()))
            .collect();
        if !unsatisfied.is_empty() {
            out.conflicts.push(Conflict {
                name: name.clone(),
                chosen: best.1.clone(),
                unsatisfied,
            });
        }
        out.chosen.insert(name.clone(), best.1.clone());
    }
    out
}

/// The order to choose peers in: a package after the peers its versions peer-depend on (react before
/// react-dom), @types/X after X; otherwise by name, so the plan is the same every time.
fn order(
    peers: &BTreeSet<String>,
    available: &BTreeMap<String, BTreeMap<String, usize>>,
    peer_ranges: &HashMap<String, Vec<(String, String)>>,
) -> Vec<String> {
    let deps_of = |name: &String| -> BTreeSet<String> {
        let mut d: BTreeSet<String> = BTreeSet::new();
        for v in available.get(name).into_iter().flat_map(|m| m.keys()) {
            for (q, _) in peer_ranges
                .get(&format!("{name}@{v}"))
                .into_iter()
                .flatten()
            {
                if q != name && peers.contains(q) {
                    d.insert(q.clone());
                }
            }
        }
        if let Some(base) = types_target(name).filter(|b| peers.contains(b)) {
            d.insert(base);
        }
        d
    };
    let deps: BTreeMap<&String, BTreeSet<String>> = peers.iter().map(|n| (n, deps_of(n))).collect();
    let mut done: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<String> = Vec::new();
    while out.len() < peers.len() {
        // the first (by name) whose peers are chosen; a cycle takes the first remaining
        let next = peers
            .iter()
            .find(|n| !done.contains(*n) && deps[n].iter().all(|d| done.contains(d)))
            .or_else(|| peers.iter().find(|n| !done.contains(*n)))
            .unwrap()
            .clone();
        done.insert(next.clone());
        out.push(next);
    }
    out
}

/// `@types/react` → `react`, `@types/babel__core` → `@babel/core`.
pub fn types_target(name: &str) -> Option<String> {
    let rest = name.strip_prefix("@types/")?;
    Some(match rest.split_once("__") {
        Some((scope, pkg)) => format!("@{scope}/{pkg}"),
        None => rest.to_string(),
    })
}

/// `name@ver(p@v)(q@w(r@x))` → (`name@ver`, [`p@v`, `q@w(r@x)`]).
pub fn split_node_id(id: &str) -> (&str, Vec<&str>) {
    let Some(start) = id.find('(') else {
        return (id, vec![]);
    };
    let base = &id[..start];
    let mut groups = Vec::new();
    let (mut depth, mut from) = (0usize, 0usize);
    for (i, c) in id[start..].char_indices() {
        match c {
            '(' => {
                if depth == 0 {
                    from = start + i + 1;
                }
                depth += 1;
            }
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    groups.push(&id[from..start + i]);
                }
            }
            _ => {}
        }
    }
    (base, groups)
}

/// The node id with every converged peer in its suffix set to the workspace version (recursively).
pub fn canonical_id(id: &str, chosen: &BTreeMap<String, String>) -> String {
    let (base, groups) = split_node_id(id);
    let mut out = base.to_string();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for g in groups {
        let canon = canonical_id(g, chosen);
        let (gbase, _) = split_node_id(&canon);
        let name = super::parse_node_id(gbase)
            .map(|(n, _)| n)
            .unwrap_or_default();
        let canon = match chosen.get(&name) {
            Some(v) => format!("{name}@{v}"),
            None => canon,
        };
        if seen.insert(canon.clone()) {
            out.push('(');
            out.push_str(&canon);
            out.push(')');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooses_one_version_satisfying_every_env() {
        let peers: BTreeSet<String> = ["react", "@types/react"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut c = Constraints::new();
        c.insert(
            "react".into(),
            vec![
                ("env cloud-react".into(), "^16.8.0 || ^17.0.0".into()),
                ("env aspect".into(), "~17.0.2".into()),
                ("env mdx".into(), "^17.0.0 || ^18.0.0".into()),
            ],
        );
        let mut avail = BTreeMap::new();
        avail.insert(
            "react".to_string(),
            [("17.0.2", 3), ("18.3.1", 90), ("19.1.0", 2)]
                .iter()
                .map(|(v, n)| (v.to_string(), *n))
                .collect(),
        );
        avail.insert(
            "@types/react".to_string(),
            [("17.0.80", 1), ("18.3.28", 40), ("18.3.29", 9)]
                .iter()
                .map(|(v, n)| (v.to_string(), *n))
                .collect(),
        );
        let p = plan(&peers, &c, &avail, &HashMap::new());
        assert_eq!(p.chosen["react"], "17.0.2");
        assert_eq!(p.chosen["@types/react"], "17.0.80");
        assert!(p.conflicts.is_empty());
    }

    #[test]
    fn the_workspace_pin_wins_over_envs() {
        let peers: BTreeSet<String> = ["chai".to_string()].into();
        let mut c = Constraints::new();
        c.entry("chai".into())
            .or_default()
            .push(("env a".into(), "5.2.1".into()));
        c.entry("chai".into())
            .or_default()
            .push(("env b".into(), "5.2.1".into()));
        c.entry("chai".into())
            .or_default()
            .push(("workspace.jsonc".into(), "4.3.0".into()));
        let available: BTreeMap<String, BTreeMap<String, usize>> = [(
            "chai".to_string(),
            [("5.2.1".to_string(), 40), ("4.3.0".to_string(), 3)].into(),
        )]
        .into();
        let p = plan(&peers, &c, &available, &HashMap::new());
        assert_eq!(p.chosen["chai"], "4.3.0");
        assert_eq!(p.conflicts.len(), 1);
    }

    #[test]
    fn reports_conflicts_and_still_picks_one() {
        let peers: BTreeSet<String> = ["react".to_string()].into();
        let mut c = Constraints::new();
        c.insert(
            "react".into(),
            vec![
                ("env old".into(), "~17.0.2".into()),
                ("env new".into(), "^18.0.0".into()),
                ("env newer".into(), "^18.2.0".into()),
            ],
        );
        let mut avail = BTreeMap::new();
        avail.insert(
            "react".to_string(),
            [("17.0.2", 1), ("18.3.1", 5)]
                .iter()
                .map(|(v, n)| (v.to_string(), *n))
                .collect(),
        );
        let p = plan(&peers, &c, &avail, &HashMap::new());
        assert_eq!(p.chosen["react"], "18.3.1");
        assert_eq!(
            p.conflicts[0].unsatisfied,
            vec![("env old".to_string(), "~17.0.2".to_string())]
        );
        // no version satisfies all: the workspace keeps what it uses most
        avail.insert(
            "react".to_string(),
            [("17.0.2", 9), ("18.3.1", 5)]
                .iter()
                .map(|(v, n)| (v.to_string(), *n))
                .collect(),
        );
        assert_eq!(
            plan(&peers, &c, &avail, &HashMap::new()).chosen["react"],
            "17.0.2"
        );
    }

    #[test]
    fn declared_types_choose_their_version() {
        // components declare @types/jest 26 (their env's) more than 29; jest itself is 29
        let peers: BTreeSet<String> = ["jest", "@types/jest"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut c = Constraints::new();
        c.insert(
            "@types/jest".into(),
            vec![
                ("a".into(), "26.0.20".into()),
                ("b".into(), "^26.0.0".into()),
                ("d".into(), "26.0.20".into()),
                ("c".into(), "^29.2.2".into()),
            ],
        );
        let mut avail: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        avail.insert(
            "jest".into(),
            [("29.7.0".to_string(), 10)].into_iter().collect(),
        );
        avail.insert(
            "@types/jest".into(),
            [("26.0.20".to_string(), 2), ("29.5.14".to_string(), 30)]
                .into_iter()
                .collect(),
        );
        let p = plan(&peers, &c, &avail, &HashMap::new());
        assert_eq!(p.chosen["@types/jest"], "26.0.20");
    }

    #[test]
    fn a_peer_matches_the_peers_it_depends_on() {
        let peers: BTreeSet<String> = ["react", "react-dom"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut c = Constraints::new();
        c.insert(
            "react".into(),
            vec![
                ("env a".into(), "^17.0.0 || ^18.0.0".into()),
                ("env b".into(), "~19.2.0".into()),
            ],
        );
        c.insert(
            "react-dom".into(),
            vec![
                ("env a".into(), "^17.0.0 || ^18.0.0".into()),
                ("env b".into(), "~19.2.0".into()),
            ],
        );
        let mut avail: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        avail.insert(
            "react".into(),
            [("18.3.1".to_string(), 10), ("19.2.9".to_string(), 20)]
                .into_iter()
                .collect(),
        );
        avail.insert(
            "react-dom".into(),
            [("18.3.1".to_string(), 30), ("19.2.8".to_string(), 5)]
                .into_iter()
                .collect(),
        );
        let mut pr: HashMap<String, Vec<(String, String)>> = HashMap::new();
        pr.insert(
            "react-dom@18.3.1".into(),
            vec![("react".into(), "^18.3.1".into())],
        );
        pr.insert(
            "react-dom@19.2.8".into(),
            vec![("react".into(), "^19.2.8".into())],
        );
        let p = plan(&peers, &c, &avail, &pr);
        assert_eq!(p.chosen["react"], "19.2.9");
        assert_eq!(p.chosen["react-dom"], "19.2.8");
    }

    #[test]
    fn unconstrained_peers_keep_the_most_used_version() {
        let peers: BTreeSet<String> = ["@types/node".to_string()].into();
        let mut avail = BTreeMap::new();
        avail.insert(
            "@types/node".to_string(),
            [("20.12.10", 50), ("22.10.5", 3)]
                .iter()
                .map(|(v, n)| (v.to_string(), *n))
                .collect(),
        );
        assert_eq!(
            plan(&peers, &Constraints::new(), &avail, &HashMap::new()).chosen["@types/node"],
            "20.12.10"
        );
    }

    #[test]
    fn unsatisfiable_peers_follow_the_envs_most_components_use() {
        let peers: BTreeSet<String> = ["react".to_string()].into();
        let mut c = Constraints::new();
        c.insert(
            "react".into(),
            vec![
                ("env acme/main-env@1.0.0".into(), "19.0.0".into()),
                (
                    "env bitdev.general/readme-env@2.0.2".into(),
                    "^17.0.0 || ^18.0.0".into(),
                ),
            ],
        );
        // the plan uses 18 a bit more, but 108 components' env asks for 19 and one component's env for 18
        let avail: BTreeMap<String, BTreeMap<String, usize>> = [(
            "react".to_string(),
            [("18.3.1".to_string(), 285), ("19.0.0".to_string(), 280)].into(),
        )]
        .into();
        let weights: HashMap<String, usize> = [
            ("env acme/main-env@1.0.0".to_string(), 108),
            ("env bitdev.general/readme-env@2.0.2".to_string(), 1),
        ]
        .into();
        let p = plan_weighted(&peers, &c, &avail, &HashMap::new(), &weights);
        assert_eq!(p.chosen["react"], "19.0.0");
        assert_eq!(p.conflicts.len(), 1);
        // unweighted: the plan's usage decides, as before
        assert_eq!(
            plan(&peers, &c, &avail, &HashMap::new()).chosen["react"],
            "18.3.1"
        );
    }

    #[test]
    fn rewrites_peer_suffixes() {
        let mut chosen = BTreeMap::new();
        chosen.insert("react".to_string(), "17.0.2".to_string());
        chosen.insert("@types/react".to_string(), "17.0.80".to_string());
        assert_eq!(
            canonical_id("@floating-ui/react-dom@0.7.2(@types/react@18.3.29)(react-dom@18.3.1(react@18.3.1))(react@18.3.1)", &chosen),
            "@floating-ui/react-dom@0.7.2(@types/react@17.0.80)(react-dom@18.3.1(react@17.0.2))(react@17.0.2)"
        );
        assert_eq!(
            types_target("@types/babel__core").as_deref(),
            Some("@babel/core")
        );
    }
}
