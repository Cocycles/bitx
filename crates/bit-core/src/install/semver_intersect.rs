//! Legacy's range intersection, for the root manifest it hands pnpm (dependency-resolver's deduping, which hoists the
//! range most components agree on): a port of `semver-range-intersect` 0.3.1 over node-semver 6 (`^1.2.3` desugars to
//! `>=1.2.3 <2.0.0`, no `-0`), so an intersection reads exactly as legacy writes it into the lockfile's root importer
//! (`>=18.3.0 <19.0.0`, `16.2.0`, `*`).

use std::cmp::Ordering;

use crate::semver::Semver;

#[derive(Debug, Clone, PartialEq)]
struct Comparator {
    /// `''`, `<`, `>`, `<=`, `>=` (`=` is stored as `''`, as node-semver does)
    op: &'static str,
    /// None: the ANY comparator (`*`, value `''`)
    v: Option<Semver>,
}

impl Comparator {
    fn any() -> Self {
        Comparator { op: "", v: None }
    }

    fn new(op: &'static str, v: Semver) -> Self {
        Comparator {
            op: if op == "=" { "" } else { op },
            v: Some(v),
        }
    }

    fn value(&self) -> String {
        match &self.v {
            Some(v) => format!("{}{}", self.op, v),
            None => String::new(),
        }
    }

    fn test(&self, version: &Semver) -> bool {
        let Some(v) = &self.v else { return true };
        let c = version.cmp(v);
        match self.op {
            "" => c == Ordering::Equal,
            "<" => c == Ordering::Less,
            ">" => c == Ordering::Greater,
            "<=" => c != Ordering::Greater,
            ">=" => c != Ordering::Less,
            _ => false,
        }
    }

    /// node-semver 6 `Comparator.intersects`
    fn intersects(&self, comp: &Comparator) -> bool {
        if self.op.is_empty() {
            let Some(v) = &self.v else { return true };
            return parse_range(&comp.value()).is_some_and(|r| satisfies(v, &r));
        }
        if comp.op.is_empty() {
            let Some(v) = &comp.v else { return true };
            return parse_range(&self.value()).is_some_and(|r| satisfies(v, &r));
        }
        let (a, b) = (self.v.as_ref().unwrap(), comp.v.as_ref().unwrap());
        let gt = |op: &str| op == ">=" || op == ">";
        let lt = |op: &str| op == "<=" || op == "<";
        let same_inc = gt(self.op) && gt(comp.op);
        let same_dec = lt(self.op) && lt(comp.op);
        let same_ver = a.to_string() == b.to_string();
        let inclusive =
            (self.op == ">=" || self.op == "<=") && (comp.op == ">=" || comp.op == "<=");
        let opp_less = a < b && gt(self.op) && lt(comp.op);
        let opp_greater = a > b && lt(self.op) && gt(comp.op);
        same_inc || same_dec || (same_ver && inclusive) || opp_less || opp_greater
    }
}

type Set = Vec<Comparator>;

/// A node-semver 6 Range: its comparator sets (`||`).
#[derive(Debug, Clone)]
struct Range {
    set: Vec<Set>,
}

/// `1`, `1.2`, `1.2.3-pre` with x/X/* wildcards: None = wildcard
type Partial = (Option<u64>, Option<u64>, Option<u64>, Vec<String>);

fn partial(s: &str) -> Option<Partial> {
    let s = s
        .trim()
        .trim_start_matches('v')
        .trim_start_matches('=')
        .trim_start_matches('v');
    let s = s.split('+').next()?;
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, p.split('.').map(String::from).collect()),
        None => (s, vec![]),
    };
    let mut parts = core.split('.');
    let num = |p: Option<&str>| -> Option<Option<u64>> {
        match p {
            None | Some("x") | Some("X") | Some("*") => Some(None),
            Some(n) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => {
                n.parse().ok().map(Some)
            }
            _ => None,
        }
    };
    let major = num(parts.next())?;
    let minor = num(parts.next())?;
    let patch = num(parts.next())?;
    if parts.next().is_some() {
        return None;
    }
    let (minor, patch) = if major.is_none() || minor.is_none() {
        (None, None)
    } else {
        (minor, patch)
    };
    Some((major, minor, patch, pre))
}

fn sv(major: u64, minor: u64, patch: u64, pre: &[String]) -> Semver {
    Semver {
        major,
        minor,
        patch,
        pre: pre.to_vec(),
    }
}

/// One comparator token (operators already attached to their version) → comparators, as node-semver 6's
/// replaceCaret/replaceTilde/replaceXRange do.
fn desugar(token: &str, out: &mut Set) -> Option<()> {
    let t = token.trim();
    if t.is_empty() || t == "*" || t == "x" || t == "X" {
        out.push(Comparator::any());
        return Some(());
    }
    if let Some(rest) = t.strip_prefix('^') {
        let p = partial(rest)?;
        match p {
            (None, _, _, _) => out.push(Comparator::any()),
            (Some(m), None, _, _) => {
                out.push(Comparator::new(">=", sv(m, 0, 0, &[])));
                out.push(Comparator::new("<", sv(m + 1, 0, 0, &[])));
            }
            (Some(m), Some(n), None, _) => {
                out.push(Comparator::new(">=", sv(m, n, 0, &[])));
                out.push(Comparator::new(
                    "<",
                    if m == 0 {
                        sv(0, n + 1, 0, &[])
                    } else {
                        sv(m + 1, 0, 0, &[])
                    },
                ));
            }
            (Some(m), Some(n), Some(pt), pre) => {
                out.push(Comparator::new(">=", sv(m, n, pt, &pre)));
                let upper = if m != 0 {
                    sv(m + 1, 0, 0, &[])
                } else if n != 0 {
                    sv(0, n + 1, 0, &[])
                } else {
                    sv(0, 0, pt + 1, &[])
                };
                out.push(Comparator::new("<", upper));
            }
        }
        return Some(());
    }
    if let Some(rest) = t
        .strip_prefix('~')
        .map(|r| r.strip_prefix('>').unwrap_or(r))
    {
        let p = partial(rest)?;
        match p {
            (None, _, _, _) => out.push(Comparator::any()),
            (Some(m), None, _, _) => {
                out.push(Comparator::new(">=", sv(m, 0, 0, &[])));
                out.push(Comparator::new("<", sv(m + 1, 0, 0, &[])));
            }
            (Some(m), Some(n), None, _) => {
                out.push(Comparator::new(">=", sv(m, n, 0, &[])));
                out.push(Comparator::new("<", sv(m, n + 1, 0, &[])));
            }
            (Some(m), Some(n), Some(pt), pre) => {
                out.push(Comparator::new(">=", sv(m, n, pt, &pre)));
                out.push(Comparator::new("<", sv(m, n + 1, 0, &[])));
            }
        }
        return Some(());
    }
    let (op, rest): (&'static str, &str) = ["<=", ">=", "<", ">", "="]
        .iter()
        .find_map(|o| t.strip_prefix(*o).map(|r| (*o, r)))
        .unwrap_or(("", t));
    let p = partial(rest)?;
    match (op, p) {
        // full versions
        (op, (Some(m), Some(n), Some(pt), pre)) => {
            out.push(Comparator::new(op, sv(m, n, pt, &pre)))
        }
        // x-ranges
        (">" | "<", (None, _, _, _)) => out.push(Comparator::new("<", sv(0, 0, 0, &[]))),
        (_, (None, _, _, _)) => out.push(Comparator::any()),
        (">", (Some(m), None, _, _)) => out.push(Comparator::new(">=", sv(m + 1, 0, 0, &[]))),
        (">", (Some(m), Some(n), None, _)) => out.push(Comparator::new(">=", sv(m, n + 1, 0, &[]))),
        ("<=", (Some(m), None, _, _)) => out.push(Comparator::new("<", sv(m + 1, 0, 0, &[]))),
        ("<=", (Some(m), Some(n), None, _)) => out.push(Comparator::new("<", sv(m, n + 1, 0, &[]))),
        (">=", (Some(m), n, _, _)) => {
            out.push(Comparator::new(">=", sv(m, n.unwrap_or(0), 0, &[])))
        }
        ("<", (Some(m), n, _, _)) => out.push(Comparator::new("<", sv(m, n.unwrap_or(0), 0, &[]))),
        (_, (Some(m), None, _, _)) => {
            out.push(Comparator::new(">=", sv(m, 0, 0, &[])));
            out.push(Comparator::new("<", sv(m + 1, 0, 0, &[])));
        }
        (_, (Some(m), Some(n), None, _)) => {
            out.push(Comparator::new(">=", sv(m, n, 0, &[])));
            out.push(Comparator::new("<", sv(m, n + 1, 0, &[])));
        }
    }
    Some(())
}

/// node-semver 6 `new Range(s)`; None where it throws.
fn parse_range(s: &str) -> Option<Range> {
    let mut sets = Vec::new();
    for alt in s.split("||") {
        let alt = alt.trim();
        let mut set = Set::new();
        // hyphen range `a - b`
        if let Some((a, b)) = alt.split_once(" - ") {
            let pa = partial(a)?;
            match pa {
                (None, _, _, _) => {}
                (Some(m), n, pt, pre) => set.push(Comparator::new(
                    ">=",
                    sv(
                        m,
                        n.unwrap_or(0),
                        pt.unwrap_or(0),
                        if pt.is_some() { &pre } else { &[] },
                    ),
                )),
            }
            match partial(b)? {
                (None, _, _, _) => {}
                (Some(m), None, _, _) => set.push(Comparator::new("<", sv(m + 1, 0, 0, &[]))),
                (Some(m), Some(n), None, _) => set.push(Comparator::new("<", sv(m, n + 1, 0, &[]))),
                (Some(m), Some(n), Some(pt), pre) => {
                    set.push(Comparator::new("<=", sv(m, n, pt, &pre)))
                }
            }
            if set.is_empty() {
                set.push(Comparator::any());
            }
            sets.push(set);
            continue;
        }
        // operators attached to their versions (`>= 1.2.3` → `>=1.2.3`)
        let mut tokens: Vec<String> = Vec::new();
        let mut pending = String::new();
        for w in alt.split_whitespace() {
            if ["<", ">", "<=", ">=", "=", "~", "^", "~>"].contains(&w) {
                pending.push_str(w);
                continue;
            }
            tokens.push(format!("{pending}{w}"));
            pending.clear();
        }
        if tokens.is_empty() {
            tokens.push(String::new());
        }
        for t in &tokens {
            desugar(t, &mut set)?;
        }
        // (node-semver drops the ANY comparators of a set that has others)
        if set.len() > 1 {
            set.retain(|c| c.v.is_some());
        }
        sets.push(set);
    }
    Some(Range { set: sets })
}

fn satisfies(v: &Semver, r: &Range) -> bool {
    r.set.iter().any(|set| {
        if !set.iter().all(|c| c.test(v)) {
            return false;
        }
        if v.pre.is_empty() {
            return true;
        }
        // a pre-release only matches a set naming a pre-release of the same major.minor.patch
        set.iter().any(|c| {
            c.v.as_ref().is_some_and(|cv| {
                !cv.pre.is_empty()
                    && cv.major == v.major
                    && cv.minor == v.minor
                    && cv.patch == v.patch
            })
        })
    })
}

fn satisfiable(set: &Set) -> bool {
    let mut rest = set.clone();
    let mut test = rest.pop();
    while let Some(t) = test {
        if !rest.iter().all(|o| t.intersects(o)) {
            return false;
        }
        test = rest.pop();
    }
    true
}

fn ranges_intersect(a: &Range, b: &Range) -> bool {
    a.set.iter().any(|sa| {
        satisfiable(sa)
            && b.set.iter().any(|sb| {
                satisfiable(sb) && sa.iter().all(|ca| sb.iter().all(|cb| ca.intersects(cb)))
            })
    })
}

/// `semver.intersects(a, b)` over the strings the intersector builds
fn str_intersects(a: &str, b: &str) -> bool {
    match (parse_range(a), parse_range(b)) {
        (Some(a), Some(b)) => ranges_intersect(&a, &b),
        _ => false,
    }
}

fn is_pre(c: &Comparator) -> bool {
    c.v.as_ref().is_some_and(|v| !v.pre.is_empty())
}

fn ver_str(c: &Comparator) -> String {
    c.v.as_ref().map(|v| v.to_string()).unwrap_or_default()
}

fn strip_pre(v: &Semver) -> Semver {
    Semver {
        pre: vec![],
        ..v.clone()
    }
}

fn cmp_main(a: &Semver, b: &Semver) -> Ordering {
    (a.major, a.minor, a.patch).cmp(&(b.major, b.minor, b.patch))
}

/// utils.getLowerBoundComparator
fn lower_bound(list: &[Comparator], single: bool) -> Comparator {
    let valid: Vec<&Comparator> = list
        .iter()
        .filter(|c| c.op == ">" || c.op == ">=" || c.v.is_none())
        .collect();
    let le: Vec<String> = list.iter().filter(|c| c.op == "<=").map(ver_str).collect();
    let Some(first) = valid.first() else {
        return Comparator::any();
    };
    valid[1..].iter().fold((*first).clone(), |a, b| {
        let (Some(va), Some(vb)) = (&a.v, &b.v) else {
            let (x, other_any) = if a.v.is_none() {
                ((*b).clone(), true)
            } else {
                (a.clone(), true)
            };
            let _ = other_any;
            if a.v.is_none() && b.v.is_none() {
                return a;
            }
            if !single && is_pre(&x) && !(x.op == ">=" && le.contains(&ver_str(&x))) {
                return Comparator::new(">=", strip_pre(x.v.as_ref().unwrap()));
            }
            return x;
        };
        let c = va.cmp(vb);
        if a.op == b.op || c != Ordering::Equal {
            if !single {
                let m = cmp_main(va, vb);
                if m != Ordering::Equal && !va.pre.is_empty() && !vb.pre.is_empty() {
                    return if m == Ordering::Greater {
                        Comparator::new(a.op, strip_pre(va))
                    } else {
                        Comparator::new(b.op, strip_pre(vb))
                    };
                }
            }
            if c == Ordering::Greater {
                a
            } else {
                (*b).clone()
            }
        } else if a.op == ">" {
            a
        } else {
            (*b).clone()
        }
    })
}

/// utils.getUpperBoundComparator
fn upper_bound(list: &[Comparator], single: bool) -> Comparator {
    let valid: Vec<&Comparator> = list
        .iter()
        .filter(|c| c.op == "<" || c.op == "<=" || c.v.is_none())
        .collect();
    let ge: Vec<String> = list.iter().filter(|c| c.op == ">=").map(ver_str).collect();
    let Some(first) = valid.first() else {
        return Comparator::any();
    };
    valid[1..].iter().fold((*first).clone(), |a, b| {
        let (Some(va), Some(vb)) = (&a.v, &b.v) else {
            if a.v.is_none() && b.v.is_none() {
                return a;
            }
            let x = if a.v.is_none() {
                (*b).clone()
            } else {
                a.clone()
            };
            if !single && is_pre(&x) && !(x.op == "<=" && ge.contains(&ver_str(&x))) {
                return Comparator::new("<", strip_pre(x.v.as_ref().unwrap()));
            }
            return x;
        };
        let c = va.cmp(vb);
        if a.op == b.op || c != Ordering::Equal {
            if !single {
                let m = cmp_main(va, vb);
                if m != Ordering::Equal && !va.pre.is_empty() && !vb.pre.is_empty() {
                    return if m == Ordering::Less {
                        Comparator::new("<", strip_pre(va))
                    } else {
                        Comparator::new("<", strip_pre(vb))
                    };
                }
            }
            if c == Ordering::Less {
                a
            } else {
                (*b).clone()
            }
        } else if a.op == "<" {
            a
        } else {
            (*b).clone()
        }
    })
}

/// utils.isSameVersionEqualsLikeComparator
fn same_version_equals_like(a: &Comparator, b: &Comparator) -> bool {
    let (va, vb) = (ver_str(a), ver_str(b));
    let eq_like = |op: &str| op.is_empty() || op.contains('=');
    !va.is_empty() && va == vb && eq_like(a.op) && eq_like(b.op)
}

fn strip_op(c: &Comparator) -> Comparator {
    match &c.v {
        Some(v) => Comparator::new("", v.clone()),
        None => c.clone(),
    }
}

#[derive(Debug, Clone)]
enum Single {
    Ver(Comparator),
    Range(Comparator, Comparator),
}

impl std::fmt::Display for Single {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Single::Ver(c) => write!(f, "{}", c.value()),
            Single::Range(lo, hi) => {
                let parts: Vec<String> = [lo.value(), hi.value()]
                    .into_iter()
                    .filter(|v| !v.is_empty())
                    .collect();
                write!(f, "{}", parts.join(" "))
            }
        }
    }
}

impl Single {
    /// `new SingleRange(lower, upper)`: None where it throws (the bounds don't intersect)
    fn range(lo: Comparator, hi: Comparator) -> Option<Single> {
        lo.intersects(&hi).then_some(Single::Range(lo, hi))
    }

    fn intersect(&self, other: &Single) -> Option<Single> {
        let (a, b) = (self.to_string(), other.to_string());
        if !str_intersects(&a, &b) {
            return None;
        }
        match (self, other) {
            (Single::Ver(_), _) => Some(self.clone()),
            (Single::Range(..), Single::Ver(_)) => Some(other.clone()),
            (Single::Range(l1, u1), Single::Range(l2, u2)) => {
                let lows = [l1.clone(), l2.clone()];
                let ups = [u1.clone(), u2.clone()];
                let lo_list: Vec<Comparator> = lows
                    .iter()
                    .cloned()
                    .chain(ups.iter().filter(|c| c.v.is_some()).cloned())
                    .collect();
                let up_list: Vec<Comparator> = ups
                    .iter()
                    .cloned()
                    .chain(lows.iter().filter(|c| c.v.is_some()).cloned())
                    .collect();
                let lo = lower_bound(&lo_list, false);
                let hi = upper_bound(&up_list, false);
                if same_version_equals_like(&lo, &hi) {
                    return Some(Single::Ver(strip_op(&lo)));
                }
                Single::range(lo, hi)
            }
        }
    }

    fn merge(&self, other: &Single) -> Option<Single> {
        if !str_intersects(&self.to_string(), &other.to_string()) {
            return None;
        }
        match (self, other) {
            (Single::Ver(_), _) => Some(other.clone()),
            (Single::Range(..), Single::Ver(_)) => Some(self.clone()),
            (Single::Range(l1, u1), Single::Range(l2, u2)) => {
                let lo = merge_bound(l1, l2, true)?;
                let hi = merge_bound(u1, u2, false)?;
                Single::range(lo, hi)
            }
        }
    }
}

/// SingleRange.merge's bound pickers: the looser of two lower (`lower`) or upper bounds
fn merge_bound(a: &Comparator, b: &Comparator, lower: bool) -> Option<Comparator> {
    let (Some(va), Some(vb)) = (&a.v, &b.v) else {
        let other = if a.v.is_none() { b } else { a };
        if is_pre(other) {
            return None;
        }
        return Some(if a.v.is_none() { a.clone() } else { b.clone() });
    };
    let m = cmp_main(va, vb);
    if lower {
        if (m == Ordering::Less && !vb.pre.is_empty())
            || (m == Ordering::Greater && !va.pre.is_empty())
        {
            return None;
        }
    } else if (m == Ordering::Greater && !vb.pre.is_empty())
        || (m == Ordering::Less && !va.pre.is_empty())
    {
        return None;
    }
    let c = va.cmp(vb);
    if a.op == b.op || c != Ordering::Equal {
        let pick_a = if lower {
            c == Ordering::Less
        } else {
            c == Ordering::Greater
        };
        Some(if pick_a { a.clone() } else { b.clone() })
    } else {
        let inclusive = if lower { ">=" } else { "<=" };
        Some(if a.op == inclusive {
            a.clone()
        } else {
            b.clone()
        })
    }
}

/// createSingleRange
fn single_of(set: &Set) -> Option<Single> {
    let mut eqs: Vec<&Comparator> = Vec::new();
    for c in set.iter().filter(|c| c.v.is_some() && c.op.is_empty()) {
        if !eqs.iter().any(|e| e.value() == c.value()) {
            eqs.push(c);
        }
    }
    match eqs.len() {
        0 => {
            let lo = lower_bound(set, true);
            let hi = upper_bound(set, true);
            if same_version_equals_like(&lo, &hi) {
                return Some(Single::Ver(strip_op(&lo)));
            }
            Single::range(lo, hi)
        }
        1 => Some(Single::Ver(eqs[0].clone())),
        _ => None,
    }
}

/// multi-range's normalizeSingleRangeList (Option: a set createSingleRange couldn't build stays a null entry)
fn normalize(list: Vec<Option<Single>>) -> Vec<Option<Single>> {
    let mut acc: Vec<Option<Single>> = Vec::new();
    for single in list {
        let Some(single) = single else {
            acc.push(None);
            continue;
        };
        let mut insert_first = false;
        let mut remove: Vec<usize> = Vec::new();
        let mut append: Option<Single> = Some(single);
        for (i, inserted) in acc.iter().enumerate() {
            let (Some(ins), Some(app)) = (inserted, &append) else {
                continue;
            };
            if let Some(merged) = ins.merge(app) {
                if merged.to_string() == ins.to_string() {
                    append = None;
                } else {
                    remove.push(i);
                    if matches!(ins, Single::Range(..)) && matches!(app, Single::Range(..)) {
                        insert_first = true;
                    }
                    append = Some(merged);
                }
            }
        }
        let kept: Vec<Option<Single>> = acc
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !remove.contains(i))
            .map(|(_, s)| s)
            .collect();
        acc = match append {
            Some(a) if insert_first => std::iter::once(Some(a)).chain(kept).collect(),
            Some(a) => kept.into_iter().chain(std::iter::once(Some(a))).collect(),
            None => kept,
        };
    }
    acc
}

#[derive(Debug, Clone)]
struct Multi {
    set: Vec<Single>,
}

impl Multi {
    fn of(list: Vec<Option<Single>>) -> Multi {
        Multi {
            set: normalize(list).into_iter().flatten().collect(),
        }
    }

    fn intersect(&self, other: &Multi) -> Multi {
        if !self.set.is_empty() && !other.set.is_empty() {
            let list: Vec<Option<Single>> = self
                .set
                .iter()
                .flat_map(|a| other.set.iter().map(move |b| a.intersect(b)))
                .filter(Option::is_some)
                .collect();
            Multi::of(list)
        } else if !self.set.is_empty() {
            self.clone()
        } else {
            other.clone()
        }
    }

    fn render(&self) -> String {
        let mut seen: Vec<String> = Vec::new();
        for s in &self.set {
            let s = s.to_string();
            if !seen.contains(&s) {
                seen.push(s);
            }
        }
        seen.join(" || ")
    }
}

/// `intersect(...ranges)` of semver-range-intersect: the range all of them allow, as legacy writes it, or None when
/// they don't intersect (or one isn't a range).
pub fn intersect(ranges: &[&str]) -> Option<String> {
    let parsed: Vec<Range> = ranges
        .iter()
        .map(|r| parse_range(r))
        .collect::<Option<Vec<_>>>()?;
    for (i, a) in parsed.iter().enumerate() {
        if !parsed[i + 1..].iter().all(|b| ranges_intersect(a, b)) {
            return None;
        }
    }
    let result = parsed
        .iter()
        .map(|r| Multi::of(r.set.iter().map(single_of).collect()))
        .fold(Multi { set: vec![] }, |a, b| a.intersect(&b));
    if result.set.is_empty() {
        return None;
    }
    let s = result.render();
    Some(if s.is_empty() { "*".to_string() } else { s })
}

/// semver 7's `validRange` (dedupe's isRange): Some(is a range, not one exact version) for a parsable range; None
/// for what isn't one (a hash, `workspace:`, `npm:`).
pub fn is_range(spec: &str) -> Option<bool> {
    let r = parse_range(spec)?;
    if spec.trim() == "*" || spec.trim().is_empty() {
        return Some(true);
    }
    // one comparator set with one `=` comparator: an exact version
    Some(
        !(r.set.len() == 1
            && r.set[0].len() == 1
            && r.set[0][0].op.is_empty()
            && r.set[0][0].v.is_some()),
    )
}

/// node-semver `gt` on two versions (dedupe's most-common-version tie break)
pub fn version_gt(a: &str, b: &str) -> bool {
    match (
        Semver::parse(a.trim_start_matches(['v', '='])),
        Semver::parse(b.trim_start_matches(['v', '='])),
    ) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersections_read_as_legacy_writes_them() {
        assert_eq!(
            intersect(&["^18.3.0 || ^19.2.0", "^18.3.0"]).as_deref(),
            Some(">=18.3.0 <19.0.0")
        );
        assert_eq!(
            intersect(&["~6.6.3", "^6.6.3"]).as_deref(),
            Some(">=6.6.3 <6.7.0")
        );
        assert_eq!(intersect(&["16.2.0", "^16.2.0"]).as_deref(), Some("16.2.0"));
        assert_eq!(intersect(&["^1.0.0", "^2.0.0"]), None);
        assert_eq!(
            intersect(&["*", "^1.2.0"]).as_deref(),
            Some(">=1.2.0 <2.0.0")
        );
        assert_eq!(
            intersect(&["^3.6.5", "^3.0.0"]).as_deref(),
            Some(">=3.6.5 <4.0.0")
        );
        assert_eq!(
            intersect(&["^18.11.9"]).as_deref(),
            Some(">=18.11.9 <19.0.0")
        );
        assert_eq!(
            intersect(&["~29.5.0", "^29.0.0"]).as_deref(),
            Some(">=29.5.0 <29.6.0")
        );
        // (each checked against semver-range-intersect 0.3.1 itself)
        assert_eq!(
            intersect(&["^18.3.0 || ^19.2.0", "~19.2.0"]).as_deref(),
            Some(">=19.2.0 <19.3.0")
        );
        assert_eq!(
            intersect(&["^18.3.0 || ^19.2.0", "^18.3.0 || ^19.2.0"]).as_deref(),
            Some(">=18.3.0 <19.0.0 || >=19.2.0 <20.0.0")
        );
        assert_eq!(
            intersect(&[">=1.2.3", "<2"]).as_deref(),
            Some(">=1.2.3 <2.0.0")
        );
        assert_eq!(
            intersect(&["1.x", "^1.5.0-beta.1"]).as_deref(),
            Some(">=1.5.0-beta.1 <2.0.0")
        );
        assert_eq!(intersect(&["^0.0.3"]).as_deref(), Some(">=0.0.3 <0.0.4"));
        assert_eq!(
            intersect(&["^17.0.0 || ^18.0.0 || ^19.0.0", "^18.0.0"]).as_deref(),
            Some(">=18.0.0 <19.0.0")
        );
    }

    #[test]
    fn exact_versions_are_not_ranges() {
        assert_eq!(is_range("1.2.3"), Some(false));
        assert_eq!(is_range("^1.2.3"), Some(true));
        assert_eq!(is_range("*"), Some(true));
        assert_eq!(is_range("workspace:*"), None);
    }
}
