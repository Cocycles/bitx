//! Bit's component patterns, read one way by every command (legacy `filterIdsFromPoolIdsByPattern`, which
//! `bit pattern`, `lane merge`, `_merge-lane`, `remove`, `reset` and the rest share):
//!
//! - a pattern is a comma-separated list of terms; commas inside `{a,b}` belong to the glob;
//! - a term is an id, a name or a glob (`scope/*` one level, `scope/**` any depth), matched against `scope/name`
//!   and the name alone; a `@version` suffix is ignored;
//! - `!term` excludes. Terms apply in order, as multimatch does: an include adds what it matches, an exclusion
//!   takes it away again (`**, !scope/x`). Exclusions alone exclude from everything (`!scope/x`);
//! - ` AND ` joins conditions within a term (`scope/** AND $modified`);
//! - `$` state filters (`$new`, `$modified`, `$env:<id>`, …) need the workspace: the caller answers them
//!   (`deprecation::filter_ids`), and without one they match nothing ([`Pattern::matches`]) or are refused
//!   ([`Pattern::filter`], legacy's "supported on the workspace only").
//!
//! (Legacy splits on every comma, so `{a,b}` braces break there; and it unions `$`/`AND` terms after the
//! exclusions, so `$modified, !x` still lists x. Here every term takes its turn in order.)

use anyhow::Result;

use crate::error::{invalid_input, not_found};

use crate::models::ComponentId;

/// One comma-separated term: its ` AND `-joined conditions, and whether `!` makes it an exclusion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term<'a> {
    pub exclude: bool,
    pub conditions: Vec<&'a str>,
}

/// A parsed pattern.
#[derive(Debug, Clone)]
pub struct Pattern<'a> {
    pub source: &'a str,
    pub terms: Vec<Term<'a>>,
}

impl<'a> Pattern<'a> {
    pub fn parse(source: &'a str) -> Self {
        let terms = split_terms(source)
            .into_iter()
            .filter_map(|t| {
                let (exclude, body) = match t.strip_prefix('!') {
                    Some(rest) => (true, rest.trim()),
                    None => (false, t),
                };
                let conditions: Vec<&str> = body.split(" AND ").map(str::trim).filter(|c| !c.is_empty()).collect();
                (!conditions.is_empty()).then_some(Term { exclude, conditions })
            })
            .collect();
        Self { source, terms }
    }

    /// No term at all (`""`, `","`, `"!"`): matches nothing.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Exclusions only (`!scope/x`): everything but them.
    pub fn only_excludes(&self) -> bool {
        !self.terms.is_empty() && self.terms.iter().all(|t| t.exclude)
    }

    /// The first `$` state filter, if any.
    pub fn state_filter(&self) -> Option<&'a str> {
        self.terms.iter().flat_map(|t| t.conditions.iter().copied()).find(|c| c.starts_with('$'))
    }

    /// Whether a component matches, `condition` answering each condition for it (an id, a glob or a `$` filter).
    pub fn matches_with(&self, mut condition: impl FnMut(&str) -> Result<bool>) -> Result<bool> {
        let mut hit = self.only_excludes();
        for t in &self.terms {
            // an include only matters while `id` is out, an exclusion while it's in
            if hit != t.exclude {
                continue;
            }
            let mut all = true;
            for c in &t.conditions {
                if !condition(c)? {
                    all = false;
                    break;
                }
            }
            if all {
                hit = !t.exclude;
            }
        }
        Ok(hit)
    }

    /// Whether `id` matches, without a workspace: `$` state filters match nothing.
    pub fn matches(&self, id: &ComponentId) -> bool {
        self.matches_with(|c| Ok(matches_condition(id, c))).unwrap_or(false)
    }

    /// The ids of `pool` the pattern matches, without a workspace (legacy's scope `filterIdsFromPoolIdsByPattern`):
    /// each include's matches in the pool's order, then the next one's, exclusions taking theirs away. A `$` state
    /// filter is refused, as legacy refuses it outside a workspace. An empty result isn't an error here.
    pub fn filter(&self, pool: &[ComponentId]) -> Result<Vec<ComponentId>> {
        if let Some(state) = self.state_filter() {
            return Err(invalid_input(format!("filter by a state ({state}) is currently supported on the workspace only")));
        }
        let term_matches = |t: &Term, id: &ComponentId| t.conditions.iter().all(|c| matches_condition(id, c));
        let mut out: Vec<ComponentId> = if self.only_excludes() { pool.to_vec() } else { Vec::new() };
        for t in &self.terms {
            if t.exclude {
                out.retain(|id| !term_matches(t, id));
            } else {
                for id in pool.iter().filter(|id| term_matches(t, id)) {
                    if !out.contains(id) {
                        out.push(id.clone());
                    }
                }
            }
        }
        Ok(out)
    }

    /// For commands that remove or reset what they match: exclusions alone would match every component.
    pub fn refuse_only_excludes(&self) -> Result<()> {
        if !self.only_excludes() {
            return Ok(());
        }
        let example = self.terms.iter().map(|t| format!("!{}", t.conditions.join(" AND "))).collect::<Vec<_>>().join(", ");
        Err(invalid_input(format!("a pattern of only exclusions would match every component; add what to include, e.g. '**, {example}'")))
    }
}

/// Whether `id` matches one condition: an id or name (a `@version` suffix ignored) or a glob, against `scope/name`
/// and the name alone. A `$` state filter needs the workspace and matches nothing here.
pub fn matches_condition(id: &ComponentId, cond: &str) -> bool {
    if cond.starts_with('$') {
        return false;
    }
    let p = match cond.rfind('@').filter(|i| *i > 0) {
        Some(i) => &cond[..i],
        None => cond,
    };
    let full = id.to_string();
    if !p.contains(['*', '?', '[', '{', '\\']) {
        return p == full || p == id.name;
    }
    match globset::GlobBuilder::new(p).literal_separator(true).build() {
        Ok(g) => {
            let m = g.compile_matcher();
            m.is_match(&full) || m.is_match(&id.name)
        }
        Err(_) => false,
    }
}

/// Legacy's workspace isPattern: not a plain id or name (a glob, a list, an exclusion, a state filter or AND).
pub fn is_pattern(s: &str) -> bool {
    s.contains(['*', '?', '{', '[', ',', '!', '$']) || s.contains(" AND ")
}

/// Legacy's NoIdMatchPattern.
pub fn no_match(pattern: &str) -> anyhow::Error {
    not_found(format!("unable to find any component matching the \"{pattern}\" pattern"))
}

/// The comma-separated terms, trimmed (empty ones included); commas inside `{a,b}` - and escaped ones - belong to
/// the glob. Unbalanced braces: every comma splits, as legacy splits.
fn split_terms(s: &str) -> Vec<&str> {
    let mut terms = Vec::new();
    let (mut depth, mut start, mut escaped) = (0usize, 0usize, false);
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                terms.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth > 0 {
        return s.split(',').map(str::trim).collect();
    }
    terms.push(s[start..].trim());
    terms
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> ComponentId {
        let (scope, name) = s.split_once('/').unwrap();
        ComponentId::new(scope, name)
    }
    fn m(i: &str, p: &str) -> bool {
        Pattern::parse(p).matches(&id(i))
    }
    fn names(ids: Vec<ComponentId>) -> Vec<String> {
        ids.into_iter().map(|i| i.to_string()).collect()
    }

    #[test]
    fn splits_terms_keeping_braces_and_escapes() {
        assert_eq!(split_terms("a, b ,c"), ["a", "b", "c"]);
        assert_eq!(split_terms("s/{a,b}/**, !s/x"), ["s/{a,b}/**", "!s/x"]);
        assert_eq!(split_terms("s/{a,{b,c}}, t"), ["s/{a,{b,c}}", "t"]);
        assert_eq!(split_terms(r"s/a\,b, t"), [r"s/a\,b", "t"]);
        // unbalanced: legacy's plain split
        assert_eq!(split_terms("s/{a, b"), ["s/{a", "b"]);
        assert_eq!(split_terms("a,,b,"), ["a", "", "b", ""]);
    }

    #[test]
    fn parses_terms() {
        let p = Pattern::parse(" s/** ,, ! s/x , s/a AND $new ,!");
        assert_eq!(p.terms, [Term { exclude: false, conditions: vec!["s/**"] }, Term { exclude: true, conditions: vec!["s/x"] }, Term { exclude: false, conditions: vec!["s/a", "$new"] }]);
        assert_eq!(p.state_filter(), Some("$new"));
        assert!(Pattern::parse("").is_empty() && Pattern::parse(" , !").is_empty());
        assert!(Pattern::parse("!a, !b").only_excludes() && !Pattern::parse("!a, b").only_excludes() && !Pattern::parse("").only_excludes());
    }

    #[test]
    fn matches_like_legacy() {
        // ids, names and versions
        assert!(m("s/ui/button", "s/ui/button") && m("s/ui/button", "ui/button") && m("s/ui/button", "s/ui/button@1.0.0"));
        assert!(m("s/ui/button", "s/ui/**@^1.0.0") && !m("s/ui/button", "s/ui"));
        // lists, exclusions, AND, braces
        assert!(m("s/a", "t/b, s/a") && m("t/b", "t/b, s/a") && !m("s/c", "t/b, s/a"));
        assert!(!m("s/a", "**, !s/a") && m("s/b", "**, !s/a"));
        assert!(!m("s/a", "!s/a") && m("s/b", "!s/a") && m("s/b", "!s/a@1.0.0, !s/c"));
        assert!(m("s/ui/a", "s/** AND ui/*") && !m("s/x", "s/** AND ui/*"));
        assert!(m("s/a", "s/{a,b}") && m("s/b", "s/{a,b}") && !m("s/c", "s/{a,b}"));
        assert!(m("s/a", "s/{a,b}, !s/b") && !m("s/b", "s/{a,b}, !s/b"));
        // in order, as multimatch: an include after an exclusion adds it back
        assert!(m("s/a", "!s/a, s/**") && m("s/a", "s/**, !s/a, s/a") && !m("s/a", "s/a, !s/**"));
        // nothing, and state filters without a workspace
        assert!(!m("s/a", "") && !m("s/a", ",") && !m("s/a", "!") && !m("s/a", "$modified") && !m("s/a", "s/a AND $new"));
        assert!(m("s/a", "$modified, s/a"));
    }

    #[test]
    fn filter_keeps_multimatch_order_and_refuses_state_filters() {
        let pool = [id("s/a"), id("s/ui/b"), id("t/c")];
        let p = |s| Pattern::parse(s).filter(&pool).unwrap();
        assert_eq!(names(p("t/c, s/a@abc")), ["t/c", "s/a"]);
        assert_eq!(names(p("!s/a")), ["s/ui/b", "t/c"]);
        assert_eq!(names(p("**, !s/**")), ["t/c"]);
        assert_eq!(names(p("s/{a,ui/b}")), ["s/a", "s/ui/b"]);
        assert_eq!(names(p("!t/c, s/**")), ["s/a", "s/ui/b"]);
        assert!(p("x/y").is_empty());
        let err = Pattern::parse("s/**, $modified").filter(&pool).unwrap_err().to_string();
        assert_eq!(err, "filter by a state ($modified) is currently supported on the workspace only");
    }

    #[test]
    fn refuses_only_exclusions() {
        let err = Pattern::parse("!s/x, !s/y").refuse_only_excludes().unwrap_err().to_string();
        assert_eq!(err, "a pattern of only exclusions would match every component; add what to include, e.g. '**, !s/x, !s/y'");
        assert!(Pattern::parse("**, !s/x").refuse_only_excludes().is_ok() && Pattern::parse("").refuse_only_excludes().is_ok());
        assert_eq!(no_match("s/x").to_string(), "unable to find any component matching the \"s/x\" pattern");
    }
}
