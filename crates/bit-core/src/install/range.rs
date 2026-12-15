//! npm semver ranges (node-semver semantics): `^`, `~`, x-ranges, partial versions, hyphen ranges,
//! comparator sets joined by `||`, and the pre-release rule (a pre-release only matches a set that names
//! a pre-release of the same major.minor.patch).

use crate::semver::Semver;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Gte,
    Gt,
    Lte,
    Lt,
    Eq,
}

#[derive(Debug, Clone)]
struct Comparator {
    op: Op,
    v: Semver,
}

#[derive(Debug, Clone)]
pub struct Range {
    /// alternatives (`||`); an empty set matches any release
    sets: Vec<Vec<Comparator>>,
}

fn sv(major: u64, minor: u64, patch: u64, pre: &[&str]) -> Semver {
    Semver {
        major,
        minor,
        patch,
        pre: pre.iter().map(|s| s.to_string()).collect(),
    }
}

/// `1`, `1.2`, `1.2.3-beta`, with `x`/`X`/`*` wildcards: (major, minor, patch, pre), None = wildcard.
type Partial = (Option<u64>, Option<u64>, Option<u64>, Vec<String>);

fn parse_partial(s: &str) -> Option<Partial> {
    let s = s.trim().trim_start_matches(['v', '=']);
    let s = s.split('+').next()?;
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, p.split('.').map(String::from).collect()),
        None => (s, vec![]),
    };
    let mut parts = core.split('.');
    let num = |p: Option<&str>| -> Option<Option<u64>> {
        match p {
            None | Some("x") | Some("X") | Some("*") | Some("") => Some(None),
            Some(n) => n.parse().ok().map(Some),
        }
    };
    let major = num(parts.next())?;
    let minor = num(parts.next())?;
    let patch = num(parts.next())?;
    if parts.next().is_some() {
        return None;
    }
    // once a part is a wildcard the rest are too
    let (minor, patch) = if major.is_none() {
        (None, None)
    } else if minor.is_none() {
        (None, None)
    } else {
        (minor, patch)
    };
    Some((major, minor, patch, pre))
}

fn lower(p: &Partial) -> Semver {
    let pre: Vec<&str> = p.3.iter().map(String::as_str).collect();
    sv(p.0.unwrap_or(0), p.1.unwrap_or(0), p.2.unwrap_or(0), &pre)
}

/// The exclusive upper bound of an x-range: `1` → `<2.0.0-0`, `1.2` → `<1.3.0-0`.
fn x_upper(p: &Partial) -> Option<Semver> {
    match (p.0, p.1, p.2) {
        (None, _, _) => None,
        (Some(m), None, _) => Some(sv(m + 1, 0, 0, &["0"])),
        (Some(m), Some(n), None) => Some(sv(m, n + 1, 0, &["0"])),
        _ => None,
    }
}

fn desugar(token: &str, out: &mut Vec<Comparator>) -> Option<()> {
    let t = token.trim();
    if t.is_empty() || t == "*" || t == "x" || t == "X" || t == "latest" {
        return Some(());
    }
    if let Some(rest) = t.strip_prefix('^') {
        let p = parse_partial(rest)?;
        let lo = lower(&p);
        let hi = match (p.0, p.1, p.2) {
            (None, _, _) => return Some(()),
            (Some(0), None, _) => sv(1, 0, 0, &["0"]),
            (Some(0), Some(0), None) => sv(0, 1, 0, &["0"]),
            (Some(0), Some(0), Some(z)) => sv(0, 0, z + 1, &["0"]),
            (Some(0), Some(n), _) => sv(0, n + 1, 0, &["0"]),
            (Some(m), _, _) => sv(m + 1, 0, 0, &["0"]),
        };
        out.push(Comparator { op: Op::Gte, v: lo });
        out.push(Comparator { op: Op::Lt, v: hi });
        return Some(());
    }
    if let Some(rest) = t.strip_prefix("~>").or_else(|| t.strip_prefix('~')) {
        let p = parse_partial(rest)?;
        let lo = lower(&p);
        let hi = match (p.0, p.1) {
            (None, _) => return Some(()),
            (Some(m), None) => sv(m + 1, 0, 0, &["0"]),
            (Some(m), Some(n)) => sv(m, n + 1, 0, &["0"]),
        };
        out.push(Comparator { op: Op::Gte, v: lo });
        out.push(Comparator { op: Op::Lt, v: hi });
        return Some(());
    }
    for (prefix, op) in [
        (">=", Op::Gte),
        ("<=", Op::Lte),
        (">", Op::Gt),
        ("<", Op::Lt),
        ("=", Op::Eq),
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let p = parse_partial(rest)?;
            if p.0.is_none() {
                // `>=*` matches all, `<*` nothing
                if matches!(op, Op::Lt | Op::Gt) {
                    out.push(Comparator {
                        op: Op::Lt,
                        v: sv(0, 0, 0, &["0"]),
                    });
                }
                return Some(());
            }
            let full = p.2.is_some();
            match op {
                Op::Gte | Op::Lt => out.push(Comparator { op, v: lower(&p) }),
                Op::Gt if full => out.push(Comparator { op, v: lower(&p) }),
                Op::Gt => out.push(Comparator {
                    op: Op::Gte,
                    v: x_upper(&p)?,
                }),
                Op::Lte if full => out.push(Comparator { op, v: lower(&p) }),
                Op::Lte => out.push(Comparator {
                    op: Op::Lt,
                    v: x_upper(&p)?,
                }),
                Op::Eq => return desugar(rest, out),
            }
            if op == Op::Lt && !full {
                // `<1.2` → `<1.2.0-0`
                out.last_mut().unwrap().v.pre = vec!["0".into()];
            }
            return Some(());
        }
    }
    // a bare version or x-range
    let p = parse_partial(t)?;
    match x_upper(&p) {
        Some(hi) => {
            out.push(Comparator {
                op: Op::Gte,
                v: lower(&p),
            });
            out.push(Comparator { op: Op::Lt, v: hi });
        }
        None if p.0.is_none() => {}
        None => out.push(Comparator {
            op: Op::Eq,
            v: lower(&p),
        }),
    }
    Some(())
}

impl Range {
    pub fn parse(s: &str) -> Option<Range> {
        let mut sets = Vec::new();
        for alt in s.split("||") {
            let alt = alt.trim();
            let mut set = Vec::new();
            if let Some((a, b)) = alt.split_once(" - ") {
                let lo = parse_partial(a)?;
                set.push(Comparator {
                    op: Op::Gte,
                    v: lower(&lo),
                });
                let hi = parse_partial(b)?;
                match x_upper(&hi) {
                    Some(u) => set.push(Comparator { op: Op::Lt, v: u }),
                    None if hi.0.is_some() => set.push(Comparator {
                        op: Op::Lte,
                        v: lower(&hi),
                    }),
                    None => {}
                }
            } else {
                // `>= 1.2` → `>=1.2`
                let mut tokens: Vec<String> = Vec::new();
                let mut pending_op = String::new();
                for tok in alt.split_whitespace() {
                    if matches!(tok, ">=" | "<=" | ">" | "<" | "=" | "~" | "^") {
                        pending_op = tok.to_string();
                        continue;
                    }
                    tokens.push(format!("{pending_op}{tok}"));
                    pending_op.clear();
                }
                for tok in tokens {
                    desugar(&tok, &mut set)?;
                }
            }
            sets.push(set);
        }
        Some(Range { sets })
    }

    pub fn satisfies(&self, v: &Semver) -> bool {
        self.sets.iter().any(|set| {
            let ok = set.iter().all(|c| {
                let ord = v.cmp(&c.v);
                match c.op {
                    Op::Gte => ord.is_ge(),
                    Op::Gt => ord.is_gt(),
                    Op::Lte => ord.is_le(),
                    Op::Lt => ord.is_lt(),
                    Op::Eq => ord.is_eq(),
                }
            });
            if !ok {
                return false;
            }
            if v.pre.is_empty() {
                return true;
            }
            set.iter().any(|c| {
                !c.v.pre.is_empty()
                    && (c.v.major, c.v.minor, c.v.patch) == (v.major, v.minor, v.patch)
            })
        })
    }

    /// `satisfies` with node-semver's `includePrerelease`: a prerelease is compared like any version (legacy's
    /// getExactVersionBySemverRange resolves a component dependency's range this way).
    pub fn satisfies_including_prerelease(&self, v: &Semver) -> bool {
        self.sets.iter().any(|set| {
            set.iter().all(|c| {
                let ord = v.cmp(&c.v);
                match c.op {
                    Op::Gte => ord.is_ge(),
                    Op::Gt => ord.is_gt(),
                    Op::Lte => ord.is_le(),
                    Op::Lt => ord.is_lt(),
                    Op::Eq => ord.is_eq(),
                }
            })
        })
    }

    /// The lowest version the range allows (semver's minVersion): per alternative, the highest lower bound
    /// (`>x` as the next patch), when the alternative allows it.
    pub fn min_version(&self) -> Option<Semver> {
        self.sets
            .iter()
            .filter_map(|set| {
                let mut lo = Semver::parse("0.0.0")?;
                for c in set {
                    let bound = match c.op {
                        Op::Gte | Op::Eq => c.v.clone(),
                        Op::Gt => Semver::parse(&format!(
                            "{}.{}.{}",
                            c.v.major,
                            c.v.minor,
                            c.v.patch + 1
                        ))?,
                        Op::Lt | Op::Lte => continue,
                    };
                    if bound > lo {
                        lo = bound;
                    }
                }
                self.satisfies(&lo).then_some(lo)
            })
            .min()
    }

    /// Whether every version this range allows the other one allows too (semver's `subset`, by bounds: each
    /// alternative's interval inside one of the other's).
    pub fn subset_of(&self, other: &Range) -> bool {
        let others: Vec<Interval> = other.sets.iter().map(|s| interval(s)).collect();
        self.sets
            .iter()
            .map(|s| interval(s))
            .all(|mine| mine.is_empty() || others.iter().any(|o| o.contains(&mine)))
    }

    /// The highest of `versions` the range allows.
    pub fn max_satisfying<'a>(
        &self,
        versions: impl IntoIterator<Item = &'a str>,
    ) -> Option<&'a str> {
        versions
            .into_iter()
            .filter_map(|s| Semver::parse(s).map(|v| (v, s)))
            .filter(|(v, _)| self.satisfies(v))
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, s)| s)
    }
}

/// The range a resolved version is checked against for a `peerDependencies` value, as pnpm reads it
/// (`get_peer_version_range`, @pnpm/deps.peer-range): each `||` alternative that isn't a valid range becomes `*` - a
/// `workspace:`/`npm:`/named-registry spec its version body - so `eslint: "<9 && ^8.0.0"` and
/// `tailwindcss: ">=3.0.0 || insiders"` (a dist-tag) accept any version, never "not installed".
pub fn peer_range(spec: &str) -> String {
    if spec.contains("||") {
        return spec
            .split("||")
            .map(|part| peer_range(part.trim()))
            .collect::<Vec<_>>()
            .join(" || ");
    }
    let spec = spec.trim();
    if let Some(rest) = spec.strip_prefix("workspace:") {
        return if Range::parse(rest).is_some() && !rest.is_empty() && !matches!(rest, "^" | "~") {
            rest.to_string()
        } else {
            "*".to_string()
        };
    }
    if strict_range(spec) {
        return spec.to_string();
    }
    if let Some(colon) = spec.find(':').filter(|&c| c > 0) {
        let body = &spec[colon + 1..];
        if strict_range(body) {
            return body.to_string();
        }
        if let Some(at) = body.rfind('@').filter(|&at| at > 0) {
            if strict_range(&body[at + 1..]) {
                return body[at + 1..].to_string();
            }
        }
    }
    "*".to_string()
}

/// Whether `s` is a range node-semver accepts (strictly): this parser's ranges, minus the dist-tag `latest` it
/// reads as `*` for an unversioned import.
fn strict_range(s: &str) -> bool {
    !s.split("||")
        .any(|alt| alt.split_whitespace().any(|t| t == "latest"))
        && Range::parse(s).is_some()
}

/// A comparator set as bounds: (version, inclusive), None = unbounded.
struct Interval {
    lo: Option<(Semver, bool)>,
    hi: Option<(Semver, bool)>,
}

fn interval(set: &[Comparator]) -> Interval {
    let mut out = Interval { lo: None, hi: None };
    // the tighter of two bounds (ties: the exclusive one)
    let tighter_lo = |cur: &Option<(Semver, bool)>, v: &Semver, inc: bool| {
        cur.as_ref()
            .is_none_or(|(c, ci)| v > c || (v == c && *ci && !inc))
    };
    let tighter_hi = |cur: &Option<(Semver, bool)>, v: &Semver, inc: bool| {
        cur.as_ref()
            .is_none_or(|(c, ci)| v < c || (v == c && *ci && !inc))
    };
    for c in set {
        let (lo, hi) = match c.op {
            Op::Gte => (Some(true), None),
            Op::Gt => (Some(false), None),
            Op::Lte => (None, Some(true)),
            Op::Lt => (None, Some(false)),
            Op::Eq => (Some(true), Some(true)),
        };
        if let Some(inc) = lo.filter(|inc| tighter_lo(&out.lo, &c.v, *inc)) {
            out.lo = Some((c.v.clone(), inc));
        }
        if let Some(inc) = hi.filter(|inc| tighter_hi(&out.hi, &c.v, *inc)) {
            out.hi = Some((c.v.clone(), inc));
        }
    }
    out
}

impl Interval {
    fn is_empty(&self) -> bool {
        match (&self.lo, &self.hi) {
            (Some((l, li)), Some((h, hi))) => l > h || (l == h && !(*li && *hi)),
            _ => false,
        }
    }

    fn contains(&self, inner: &Interval) -> bool {
        let lo_ok = match (&self.lo, &inner.lo) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some((o, oi)), Some((i, ii))) => i > o || (i == o && (*oi || !*ii)),
        };
        let hi_ok = match (&self.hi, &inner.hi) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some((o, oi)), Some((i, ii))) => i < o || (i == o && (*oi || !*ii)),
        };
        lo_ok && hi_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subsets() {
        let sub = |a: &str, b: &str| {
            Range::parse(a)
                .unwrap()
                .subset_of(&Range::parse(b).unwrap())
        };
        assert!(sub("^18.2.0", "^18.0.0") && sub("18.3.1", "^18.0.0") && sub("~18.3.0", ">=18"));
        assert!(!sub("^17.0.0", "^18.0.0") && !sub("*", "^18.0.0") && !sub(">=16", "^18.0.0"));
        assert!(
            sub("^3.0.0", "^3") && sub("^1 || ^3", "^1 || ^3.0.0") && !sub("^1 || ^4", "^1 || ^3")
        );
        assert!(sub("^18.0.0", "*"));
    }

    #[test]
    fn min_version() {
        let m = |r: &str| {
            Range::parse(r)
                .and_then(|r| r.min_version())
                .map(|v| v.to_string())
        };
        assert_eq!(m("~0.0.7").as_deref(), Some("0.0.7"));
        assert_eq!(m("^1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(m(">1.2.3").as_deref(), Some("1.2.4"));
        assert_eq!(m("1.x || >=2.5.0").as_deref(), Some("1.0.0"));
    }
    fn sat(r: &str, v: &str) -> bool {
        Range::parse(r)
            .unwrap_or_else(|| panic!("parse {r}"))
            .satisfies(&Semver::parse(v).unwrap())
    }
    #[test]
    fn npm_ranges() {
        assert!(sat("^1.2.3", "1.9.0") && !sat("^1.2.3", "2.0.0") && !sat("^1.2.3", "1.2.2"));
        assert!(sat("^0.2.3", "0.2.9") && !sat("^0.2.3", "0.3.0"));
        assert!(sat("^0.0.3", "0.0.3") && !sat("^0.0.3", "0.0.4"));
        assert!(sat("~1.2.3", "1.2.9") && !sat("~1.2.3", "1.3.0"));
        assert!(sat("~1", "1.9.9") && !sat("~1", "2.0.0"));
        assert!(sat("1.x", "1.4.0") && sat("1", "1.0.0") && !sat("1.2", "1.3.0"));
        assert!(sat("*", "3.0.0") && sat("", "0.1.0") && !sat("*", "1.0.0-beta"));
        assert!(sat(">=1.2.3 <2", "1.5.0") && !sat(">=1.2.3 <2", "2.0.0"));
        assert!(sat(">= 1.2", "1.2.0") && sat("<1.2", "1.1.9") && !sat("<1.2", "1.2.0-alpha"));
        assert!(sat("1.2.3 - 2.3", "2.3.9") && !sat("1.2.3 - 2.3", "2.4.0"));
        assert!(sat("^1 || ^3", "3.1.0") && !sat("^1 || ^3", "2.0.0"));
        assert!(sat("^1.0.0-beta.1", "1.0.0-beta.2") && !sat("^1.0.0", "1.1.0-beta.1"));
        assert!(sat("1.2.3", "1.2.3") && !sat("1.2.3", "1.2.4"));
        assert_eq!(
            Range::parse("^4.17.0")
                .unwrap()
                .max_satisfying(["4.16.0", "4.17.21", "5.0.0"]),
            Some("4.17.21")
        );
    }

    #[test]
    fn peer_ranges_as_pnpm_reads_them() {
        assert_eq!(peer_range("^8.0.0"), "^8.0.0");
        assert_eq!(peer_range("<9 && ^8.0.0"), "*");
        assert_eq!(peer_range(">=3.0.0 || insiders"), ">=3.0.0 || *");
        assert!(
            sat(&peer_range(">=3.0.0 || insiders"), "3.4.1")
                && sat(&peer_range("<9 && ^8.0.0"), "9.1.0")
        );
        assert_eq!(peer_range("workspace:^1.2.0"), "^1.2.0");
        assert_eq!(peer_range("workspace:^"), "*");
        assert_eq!(peer_range("npm:bar@^5"), "^5");
        assert_eq!(peer_range("latest"), "*");
        assert_eq!(peer_range("^16 || ^17"), "^16 || ^17");
    }
}
