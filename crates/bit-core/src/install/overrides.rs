//! The dependency-resolver's `overrides` (pnpm's): every reference to a matching package goes to the
//! override's version, wherever it's depended on.
//!
//! Keys: `name`, `name@range` (only references to versions in that range), `parent>name` /
//! `parent@range>name@range` (only the parent's own references). Values: a version or range, `-` (the
//! dependency is removed), `$name` (the version the workspace policy gives `name`).
//!
//! pnpm matches a selector's range against the range the dependent asked for; the stored graphs keep
//! resolved versions only, so here the resolved version must satisfy it (`react@17` → any 17.x).

use serde_json::Value;

use super::range::Range;
use crate::semver::Semver;

#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    pub name: String,
    pub range: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// a version or range, as written
    Spec(String),
    /// `-`
    Remove,
}

#[derive(Debug, Clone)]
pub struct Override {
    /// the key as written (bit.lock records each resolved target under it)
    pub key: String,
    pub parent: Option<Selector>,
    pub dep: Selector,
    pub target: Target,
}

/// The overrides in a workspace.jsonc (`teambit.dependencies/dependency-resolver.overrides`); `$name`
/// values resolved against its policy. Keys or values this can't use are returned as warnings.
pub fn parse(config: &Value) -> (Vec<Override>, Vec<String>) {
    let dr = &config["teambit.dependencies/dependency-resolver"];
    let policy = &dr["policy"];
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    for (key, value) in dr["overrides"].as_object().into_iter().flatten() {
        let Some(value) = value.as_str() else {
            warnings.push(format!("{key}: not a string"));
            continue;
        };
        let parts: Vec<&str> = split_parent(key).into_iter().map(str::trim).collect();
        let (parent, dep) = match parts.as_slice() {
            [dep] => (None, selector(dep)),
            [parent, dep] => (Some(selector(parent)), selector(dep)),
            _ => {
                warnings.push(format!("{key}: only one parent (parent>name) is supported"));
                continue;
            }
        };
        let target = match value {
            "-" => Target::Remove,
            v if v.starts_with('$') => {
                let name = &v[1..];
                match ["dependencies", "devDependencies", "peerDependencies"]
                    .iter()
                    .find_map(|f| {
                        policy[*f][name]
                            .as_str()
                            .or(policy[*f][name]["version"].as_str())
                    }) {
                    Some(spec) => Target::Spec(spec.to_string()),
                    None => {
                        warnings.push(format!("{key}: {v} isn't in the workspace policy"));
                        continue;
                    }
                }
            }
            v if v.contains(':') || v.contains('/') => {
                warnings.push(format!("{key}: \"{v}\" isn't a version or range (aliases, git and file specs aren't supported yet)"));
                continue;
            }
            v => Target::Spec(v.to_string()),
        };
        out.push(Override {
            key: key.clone(),
            parent,
            dep,
            target,
        });
    }
    (out, warnings)
}

/// A key split at its `parent>name` separators: a `>` after anything but a space, `|` or `@` (pnpm's parse-overrides
/// DELIMITER_REGEX, `/[^ |@]>/`), so a range's own `>` stays in it (`semver@>=7 <7.5.2`, `foo@<1 || >2`).
fn split_parent(key: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let bytes = key.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'>' && !matches!(bytes[i - 1], b' ' | b'|' | b'@') {
            parts.push(&key[start..i]);
            start = i + 1;
        }
    }
    parts.push(&key[start..]);
    parts
}

/// `name` or `name@range` (scoped names: the `@` after the first character).
fn selector(s: &str) -> Selector {
    match s[1.min(s.len())..].find('@') {
        Some(i) => Selector {
            name: s[..i + 1].to_string(),
            range: Some(s[i + 2..].to_string()).filter(|r| !r.is_empty()),
        },
        None => Selector {
            name: s.to_string(),
            range: None,
        },
    }
}

impl Selector {
    fn matches(&self, name: &str, version: &str) -> bool {
        name == self.name
            && self.range.as_deref().is_none_or(|r| {
                match (Range::parse(r), Semver::parse(version)) {
                    (Some(r), Some(v)) => r.satisfies(&v),
                    _ => r == version,
                }
            })
    }
}

impl Override {
    /// Applies to a reference to `name@version` from `dependent` (`name`, `version`; None: a workspace
    /// component or the root).
    pub fn applies(&self, dependent: Option<(&str, &str)>, name: &str, version: &str) -> bool {
        if !self.dep.matches(name, version) {
            return false;
        }
        match (&self.parent, dependent) {
            (None, _) => true,
            (Some(p), Some((dn, dv))) => p.matches(dn, dv),
            (Some(_), None) => false,
        }
    }
}

/// The override for a dependency as declared (`name: requested`, by `dependent`; None: the root or a component), as pnpm
/// applies them to manifests before resolving: a key's range selects declarations whose range lies inside it
/// (`svgo@^3` takes `^3.2.0`, not `^4`). More specific keys first.
pub fn find_for_range<'a>(
    overrides: &'a [Override],
    dependent: Option<(&str, &str)>,
    name: &str,
    requested: &str,
) -> Option<&'a Override> {
    let inside = |sel: &Selector| {
        sel.name == name
            && sel.range.as_deref().is_none_or(|r| r == requested || matches!((Range::parse(requested), Range::parse(r)), (Some(a), Some(b)) if a.subset_of(&b)))
    };
    let rank = |o: &Override| (o.parent.is_none(), o.dep.range.is_none());
    overrides
        .iter()
        .filter(|o| inside(&o.dep))
        .filter(|o| match (&o.parent, dependent) {
            (None, _) => true,
            (Some(p), Some((dn, dv))) => p.matches(dn, dv),
            (Some(_), None) => false,
        })
        .min_by_key(|o| rank(o))
}

/// The first override for this reference: more specific keys (with a parent, then with a range) first,
/// like pnpm.
pub fn find<'a>(
    overrides: &'a [Override],
    dependent: Option<(&str, &str)>,
    name: &str,
    version: &str,
) -> Option<&'a Override> {
    let rank = |o: &Override| (o.parent.is_none(), o.dep.range.is_none());
    overrides
        .iter()
        .filter(|o| o.applies(dependent, name, version))
        .min_by_key(|o| rank(o))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_and_matches() {
        let cfg = json!({ "teambit.dependencies/dependency-resolver": {
            "policy": { "dependencies": { "lodash": "^4.17.21" } },
            "overrides": { "react": "18.3.1", "react@17": "19.1.0", "@types/node": "22.10.5", "svgo@^3": "^3.3.5",
                           "foo>bar@1": "1.2.0", "trim@0": "-", "lodash": "$lodash", "x": "npm:y@1" }
        }});
        let (o, warnings) = parse(&cfg);
        assert_eq!(warnings.len(), 1);
        assert_eq!(o.len(), 7);
        let target = |dependent, name, v| find(&o, dependent, name, v).map(|o| o.target.clone());
        // the ranged key wins over the plain one for 17.x
        assert_eq!(
            target(None, "react", "17.0.2"),
            Some(Target::Spec("19.1.0".into()))
        );
        assert_eq!(
            target(None, "react", "19.1.0"),
            Some(Target::Spec("18.3.1".into()))
        );
        assert_eq!(
            target(None, "@types/node", "20.1.0"),
            Some(Target::Spec("22.10.5".into()))
        );
        assert_eq!(
            target(None, "svgo", "3.3.3"),
            Some(Target::Spec("^3.3.5".into()))
        );
        assert_eq!(target(None, "svgo", "4.0.2"), None);
        // a parent selector: only that parent's references
        assert_eq!(
            target(Some(("foo", "2.0.0")), "bar", "1.0.0"),
            Some(Target::Spec("1.2.0".into()))
        );
        assert_eq!(target(Some(("baz", "1.0.0")), "bar", "1.0.0"), None);
        assert_eq!(target(None, "bar", "1.0.0"), None);
        assert_eq!(target(None, "trim", "0.0.1"), Some(Target::Remove));
        assert_eq!(
            target(None, "lodash", "4.17.0"),
            Some(Target::Spec("^4.17.21".into()))
        );
        // declared ranges, as pnpm matches them
        let declared =
            |dependent, name, r| find_for_range(&o, dependent, name, r).map(|o| o.target.clone());
        assert_eq!(
            declared(None, "svgo", "^3.2.0"),
            Some(Target::Spec("^3.3.5".into()))
        );
        assert_eq!(declared(None, "svgo", "^4.0.0"), None);
        assert_eq!(
            declared(None, "react", "^17.0.2"),
            Some(Target::Spec("19.1.0".into()))
        );
        assert_eq!(
            declared(None, "react", "^16.8.0 || ^17.0.0"),
            Some(Target::Spec("18.3.1".into()))
        );
        assert_eq!(
            declared(Some(("foo", "2.0.0")), "bar", "^1.0.0"),
            Some(Target::Spec("1.2.0".into()))
        );
    }

    /// A range's own `>` isn't a parent separator (bit's workspace.jsonc: `"semver@>=7 <7.5.2": "^7.7.1"`).
    #[test]
    fn ranges_with_greater_than() {
        let cfg = json!({ "teambit.dependencies/dependency-resolver": {
            "overrides": { "semver@>=7 <7.5.2": "^7.7.1", "postcss@>=8 <8.5.23": "8.5.25", "foo@>1>bar@<1 || >2": "3.0.0" }
        }});
        let (o, warnings) = parse(&cfg);
        assert!(warnings.is_empty(), "{warnings:?}");
        let semver = o.iter().find(|o| o.key.starts_with("semver")).unwrap();
        assert_eq!(
            (semver.parent.clone(), semver.dep.clone()),
            (
                None,
                Selector {
                    name: "semver".into(),
                    range: Some(">=7 <7.5.2".into())
                }
            )
        );
        let target = |dependent, name, v| find(&o, dependent, name, v).map(|o| o.target.clone());
        assert_eq!(
            target(None, "semver", "7.3.8"),
            Some(Target::Spec("^7.7.1".into()))
        );
        assert_eq!(target(None, "semver", "7.6.0"), None);
        assert_eq!(
            target(None, "postcss", "8.4.31"),
            Some(Target::Spec("8.5.25".into()))
        );
        let nested = o.iter().find(|o| o.key.starts_with("foo")).unwrap();
        assert_eq!(
            nested.parent,
            Some(Selector {
                name: "foo".into(),
                range: Some(">1".into())
            })
        );
        assert_eq!(
            nested.dep,
            Selector {
                name: "bar".into(),
                range: Some("<1 || >2".into())
            }
        );
    }
}
