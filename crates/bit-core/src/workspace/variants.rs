//! workspace.jsonc's `teambit.workspace/variants`: which patterns match a component, and how specifically.

use serde_json::Value;

use crate::deps::core_aspects::{is_core_env, ENVS_ASPECT};
use crate::models::ComponentId;

pub fn variant_aspect_config(workspace_config: &Value, id: &ComponentId, root_dir: &str, aspect: &str) -> Option<Value> {
    let variants = workspace_config["teambit.workspace/variants"].as_object()?;
    let mut best: Option<(usize, &Value)> = None;
    for (pattern, cfg) in variants {
        let Some(c) = cfg.get(aspect) else { continue };
        if let Some(spec) = variant_specificity(pattern, id, root_dir) {
            // later patterns win ties, like legacy's reversed stable sort
            if best.is_none_or(|(b, _)| spec >= b) {
                best = Some((spec, c));
            }
        }
    }
    best.map(|(_, c)| c.clone())
}

/// Whether a variants pattern matches, as legacy's `isMatchPattern`: a specificity score (higher = more
/// specific), `None` when no item matches or a `!` item excludes the component. Items are comma separated:
/// `*` (everything, least specific), `{glob}` matched against the component name without its scope
/// (`*` within one namespace level, `**` across: `{*/**}` = names with a namespace), or a directory the
/// rootDir is inside of.
/// Whether workspace.jsonc's variants configure an env for the component at `root_dir` - one aimed at it, not the
/// catch-all `*` (which sets the JavaScript default and never meant a crate or a Python project): the envs aspect, or
/// an env configured by its own id (legacy's findFirstEnv: a key that's one of Bit's core envs).
pub(crate) fn variant_sets_env(workspace_config: &Value, id: &ComponentId, root_dir: &str) -> bool {
    let Some(variants) = workspace_config["teambit.workspace/variants"].as_object() else { return false };
    variants.iter().any(|(pattern, cfg)| {
        pattern.trim() != "*"
            && variant_specificity(pattern, id, root_dir).is_some()
            && cfg.as_object().is_some_and(|c| c.keys().any(|k| k == ENVS_ASPECT || is_core_env(k)))
    })
}

pub(crate) fn variant_specificity(pattern: &str, id: &ComponentId, root_dir: &str) -> Option<usize> {
    let mut best: Option<usize> = None;
    let mut excluded = false;
    for raw in pattern.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (neg, p) = match raw.strip_prefix('!') {
            Some(p) => (true, p.trim()),
            None => (false, raw),
        };
        let spec = if p == "*" {
            Some(0)
        } else if p.starts_with('{') {
            name_pattern_specificity(&id.name, p)
        } else {
            // a directory: the component's rootDir is it or inside it; each level is one unit
            let dir = p.trim_end_matches('/');
            (root_dir == dir || root_dir.starts_with(&format!("{dir}/"))).then(|| dir.split('/').count() * 1000)
        };
        if let Some(spec) = spec {
            if neg {
                excluded = true;
            } else {
                best = best.max(Some(spec));
            }
        }
    }
    if excluded {
        None
    } else {
        best
    }
}

/// `{glob}` against a component name (minimatch: `*` stays within a level, `**` spans levels). Legacy's
/// specificity, scaled by 1000: an exact level counts 1, a `*` at level i i/10, a `**` at level i i/20.
fn name_pattern_specificity(name: &str, item: &str) -> Option<usize> {
    let p = item.replacen('{', "", 1).replacen('}', "", 1);
    let p = p.trim().trim_end_matches('/').trim();
    let glob = globset::GlobBuilder::new(p).literal_separator(true).build().ok()?;
    if !glob.compile_matcher().is_match(name) {
        return None;
    }
    Some(
        p.split('/')
            .enumerate()
            .map(|(i, part)| match part {
                "**" => i * 50,
                "*" => i * 100,
                _ => 1000,
            })
            .sum(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants() {
        let id = ComponentId::new("acme.ui", "ui/button");
        assert!(variant_specificity("*", &id, "comps/ui/button").is_some());
        assert!(variant_specificity("{comps/**}", &id, "comps/ui/button").is_none());
        assert!(variant_specificity("comps/ui", &id, "comps/ui/button").is_some());
        assert!(variant_specificity("comps, !comps/ui", &id, "comps/ui/button").is_none());
        // `{}` is matched against the name, like legacy's minimatch
        let plain = ComponentId::new("teambit.bit", "get-bit-version");
        assert!(variant_specificity("{*/**}", &plain, "components/bit/get-bit-version").is_none());
        assert!(variant_specificity("{*/**}", &id, "comps/ui/button").is_some());
        assert!(variant_specificity("{ui/*}", &id, "x").is_some());
        assert!(variant_specificity("{ui/*}", &ComponentId::new("s", "ui/a/b"), "x").is_none());
        assert!(variant_specificity("{ui/**}", &ComponentId::new("s", "ui/a/b"), "x").is_some());
        assert!(variant_specificity("{ui/**}", &ComponentId::new("s", "ui"), "x").is_none());
        assert!(variant_specificity("{*}", &id, "x").is_none());
        // a directory pattern isn't a name
        assert!(variant_specificity("ui/button", &id, "comps/ui/button").is_none());
        // more specific wins: an exact level beats a wildcard, a deeper dir beats a shallower one
        assert!(variant_specificity("{ui/button}", &id, "x") > variant_specificity("{ui/*}", &id, "x"));
        assert!(variant_specificity("comps/ui", &id, "comps/ui/button") > variant_specificity("comps", &id, "comps/ui/button"));
    }
}
