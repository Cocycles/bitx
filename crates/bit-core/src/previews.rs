//! Which of a component's files are its previews (legacy's compositions) and its docs: what `bitx start` mounts, a
//! build bundles and a snap records as the compositions and docs aspects' files.
//!
//! The patterns: the compositions aspect's `compositionFilePattern` from workspace.jsonc when it's set (legacy's
//! config); else legacy's default, `*.composition(s).*`, and bitx's own name for them, `*.preview.{ts,tsx,js,jsx}` -
//! strict, so a Bit aspect's `*.preview.runtime.tsx` isn't one. Both workspace modes. A snap records the preview
//! pattern among a component's dev patterns only when the component has a file it matches (version_builder), so a
//! component without one records what legacy does.

use std::path::Path;

use serde_json::Value;

use crate::fs_version::{dev_globset, DevGlobs};
use crate::workspace::Workspace;

pub const COMPOSITIONS_ASPECT: &str = "teambit.compositions/compositions";
/// legacy's default compositionFilePattern
pub const LEGACY_PATTERN: &str = "**/*.composition?(s).*";
/// bitx's name for a preview file: `button.preview.tsx`
pub const PREVIEW_PATTERN: &str = "**/*.preview.+(ts|tsx|js|jsx)";

pub const DOCS_ASPECT: &str = "teambit.docs/docs";
/// a package's README, its docs when it has no docs file (`*.docs.*`, or the docs patterns configured)
pub const README_DOCS: &str = "README.md";

/// Whether a component's README is its docs: it has one at its root, and no file its docs patterns match.
pub fn readme_is_docs<'a>(
    docs_patterns: &[String],
    mut files: impl Iterator<Item = &'a str> + Clone,
) -> bool {
    let docs = dev_globset(docs_patterns);
    files.clone().any(|f| f == README_DOCS) && !files.any(|f| docs.is_match(f))
}

/// A README without its leading title (`# name`, or a `name` / `===` heading), for the docs page, which shows the
/// component's own title above the docs; None when it doesn't start with one.
pub fn without_title(md: &str) -> Option<String> {
    let lines: Vec<&str> = md.lines().collect();
    let i = lines.iter().position(|l| !l.trim().is_empty())?;
    let first = lines[i].trim_end();
    let drop = if first == "#" || first.starts_with("# ") {
        1
    } else if lines
        .get(i + 1)
        .is_some_and(|n| !n.trim().is_empty() && n.trim().chars().all(|c| c == '='))
    {
        2
    } else {
        return None;
    };
    let rest: Vec<&str> = lines[i + drop..]
        .iter()
        .copied()
        .skip_while(|l| l.trim().is_empty())
        .collect();
    Some(rest.join("\n") + "\n")
}

/// The file the docs page imports for a compiled README (`dist/README.md`): a copy without its title next to it
/// (`README.bitx-docs.md`, rewritten only when it changes), or the README itself when it has no title or the copy
/// can't be written.
pub fn readme_docs_file(compiled: &Path) -> std::path::PathBuf {
    let Ok(src) = std::fs::read_to_string(compiled) else {
        return compiled.to_path_buf();
    };
    let Some(body) = without_title(&src) else {
        return compiled.to_path_buf();
    };
    let copy = compiled.with_file_name("README.bitx-docs.md");
    if std::fs::read_to_string(&copy).ok().as_deref() == Some(body.as_str())
        || std::fs::write(&copy, &body).is_ok()
    {
        copy
    } else {
        compiled.to_path_buf()
    }
}

/// The preview patterns of the workspace whose workspace.jsonc is `config`.
pub fn patterns(config: Option<&Value>) -> Vec<String> {
    let configured = config.map(|c| &c[COMPOSITIONS_ASPECT]["compositionFilePattern"]);
    let list: Vec<String> = match configured {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|p| p.as_str().map(String::from))
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    };
    if !list.is_empty() {
        return list;
    }
    vec![LEGACY_PATTERN.to_string(), PREVIEW_PATTERN.to_string()]
}

/// The preview patterns of the workspace at `root` (its workspace.jsonc read here).
pub fn patterns_at(root: &Path) -> Vec<String> {
    let config = Workspace::find(root)
        .ok()
        .and_then(|ws| ws.config().ok().flatten());
    patterns(config.as_ref())
}

/// Matches a component's preview files by its workspace-relative or component-relative path.
pub struct Matcher(DevGlobs);

impl Matcher {
    pub fn new(patterns: &[String]) -> Self {
        Matcher(dev_globset(patterns))
    }

    pub fn at(root: &Path) -> Self {
        Self::new(&patterns_at(root))
    }

    /// a JS/TS module (not a declaration file) the patterns match: a preview is mounted, so only modules count
    pub fn is_preview(&self, rel: &str) -> bool {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let module = [".ts", ".tsx", ".js", ".jsx"]
            .iter()
            .any(|e| name.ends_with(e))
            && !name.ends_with(".d.ts");
        module && self.0.is_match(rel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preview_files_are_compositions_next_to_legacys() {
        let m = Matcher::new(&patterns(None));
        for yes in [
            "button.preview.tsx",
            "ui/button/button.preview.jsx",
            "a.preview.ts",
            "a.composition.tsx",
            "a.compositions.js",
        ] {
            assert!(m.is_preview(yes), "{yes}");
        }
        for no in [
            "button.preview.runtime.tsx",
            "button.preview.mdx",
            "button.preview.d.ts",
            "preview.tsx",
            "button.tsx",
            "a.composition.mdx",
        ] {
            assert!(!m.is_preview(no), "{no}");
        }
    }

    #[test]
    fn a_readme_is_the_docs_of_a_component_without_a_docs_file() {
        let legacy = vec!["**/*.docs.*".to_string()];
        assert!(readme_is_docs(
            &legacy,
            ["README.md", "src/index.ts"].into_iter()
        ));
        assert!(!readme_is_docs(
            &legacy,
            ["README.md", "src/oven.docs.mdx"].into_iter()
        ));
        assert!(!readme_is_docs(&legacy, ["src/index.ts"].into_iter()));
        // only the component's own README, at its root
        assert!(!readme_is_docs(&legacy, ["src/README.md"].into_iter()));
    }

    #[test]
    fn the_docs_page_gets_the_readme_without_its_title() {
        assert_eq!(
            without_title("# @slice/oven\n\nTurns dough into pizza.\n").as_deref(),
            Some("Turns dough into pizza.\n")
        );
        assert_eq!(
            without_title("\n\nOven\n====\n\nHot.\n").as_deref(),
            Some("Hot.\n")
        );
        // a README that starts with something else is left as it is
        assert_eq!(without_title("Turns dough into pizza.\n# Later\n"), None);
        assert_eq!(without_title("## Usage\n"), None);
        assert_eq!(without_title(""), None);
    }

    #[test]
    fn configured_pattern_wins() {
        let cfg =
            json!({ COMPOSITIONS_ASPECT: { "compositionFilePattern": ["**/*.example.tsx"] } });
        let m = Matcher::new(&patterns(Some(&cfg)));
        assert!(m.is_preview("button.example.tsx"));
        assert!(!m.is_preview("button.composition.tsx") && !m.is_preview("button.preview.tsx"));
        let cfg = json!({ COMPOSITIONS_ASPECT: { "compositionFilePattern": "**/*.example.tsx" } });
        assert_eq!(patterns(Some(&cfg)), vec!["**/*.example.tsx".to_string()]);
    }
}
