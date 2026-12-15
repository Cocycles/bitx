//! The "bitx" check run's annotations: what a reviewer should look at, on its line in the pull request's diff.
//!
//! - an API change that can break consumers (or needs a review): at its declaration in the head commit, else at
//!   the diff hunk that removed it (a removed export has no line left in the head), else at the component's entry;
//! - a TypeScript, lint or test failure of the build (this job's `--build`, or Ripple CI's), when its file and line
//!   are known.
//!
//! Paths are the repository's (a workspace below the repository's root gets its prefix), and only files that exist
//! in the checkout are annotated: GitHub drops an annotation on a path it doesn't have.

use std::collections::BTreeMap;
use std::path::Path;

use bit_core::api::{ApiChange, BREAKING, REVIEW};
use bit_core::ci_format::{self, Level};
use serde_json::{json, Value};

/// One annotation of the check run (GitHub's `output.annotations[]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Site {
    /// the repository's path
    pub path: String,
    pub line: u64,
    /// notice, warning or failure
    pub level: &'static str,
    pub title: String,
    pub message: String,
}

impl Site {
    pub fn to_json(&self) -> Value {
        json!({ "path": self.path, "start_line": self.line, "end_line": self.line, "annotation_level": self.level, "title": self.title, "message": self.message })
    }

    /// The same annotation, whichever post it came with: GitHub appends a check run's annotations on every update,
    /// so each is sent once.
    pub fn key(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.path, self.line, self.title, self.message
        )
    }
}

/// An API change's place in the head commit, before the run's policy gives it a level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApiSite {
    pub path: String,
    pub line: u64,
    /// breaking or review
    pub verdict: String,
    pub title: String,
    pub message: String,
}

/// The workspace's directory in its git repository, with a trailing `/` (empty at the repository's root).
pub(crate) fn repo_prefix(root: &Path) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--show-prefix"])
        .stderr(std::process::Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => String::new(),
    }
}

const CODE: &[&str] = &[
    ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".rs",
];
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    "out",
    "target",
    "coverage",
    ".git",
];

/// A component's source files (workspace-relative, `/`), its entry first, tests and stories after the rest.
fn sources(ws_root: &Path, root_dir: &str, entry: &str) -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let p = e.path();
            match e.file_type() {
                Ok(t)
                    if t.is_dir()
                        && !SKIP_DIRS.contains(&name.as_str())
                        && !name.starts_with('.') =>
                {
                    walk(&p, out)
                }
                Ok(t)
                    if t.is_file()
                        && CODE.iter().any(|x| name.ends_with(x))
                        && !name.ends_with(".d.ts") =>
                {
                    out.push(p)
                }
                _ => {}
            }
        }
    }
    let mut files = Vec::new();
    walk(&ws_root.join(root_dir), &mut files);
    let rel = |p: &Path| {
        p.strip_prefix(ws_root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    };
    let entry = format!(
        "{}/{}",
        root_dir.trim_end_matches('/'),
        entry.trim_start_matches("./")
    );
    let rank = |f: &str| {
        let test = [".spec.", ".test.", ".stories.", ".composition.", ".docs."]
            .iter()
            .any(|t| f.contains(t))
            || f.contains("/__tests__/");
        (f != entry, test)
    };
    let mut out: Vec<(String, String)> = files
        .iter()
        .filter_map(|p| Some((rel(p), std::fs::read_to_string(p).ok()?)))
        .collect();
    out.sort_by(|a, b| rank(&a.0).cmp(&rank(&b.0)).then(a.0.cmp(&b.0)));
    out
}

const DECLARATIONS: &[&str] = &[
    "function",
    "class",
    "interface",
    "type",
    "enum",
    "const",
    "let",
    "var",
    "namespace",
    "fn",
    "struct",
    "trait",
    "mod",
    "def",
];

fn words(line: &str) -> Vec<&str> {
    line.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .filter(|w| !w.is_empty())
        .collect()
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("//") || t.starts_with('*') || t.starts_with("/*") || t.starts_with('#')
}

/// The line declares `name` (`export function name(`, `class name`, `pub fn name`).
fn declares(line: &str, name: &str) -> bool {
    if is_comment(line) {
        return false;
    }
    let w = words(line);
    w.windows(2)
        .any(|p| DECLARATIONS.contains(&p[0]) && p[1] == name)
        || (name == "default" && line.contains("export default"))
}

/// The line declares the member `name` of the type it's in (`name(`, `name?:`, `readonly name:`, `get name()`).
fn declares_member(line: &str, name: &str) -> bool {
    if is_comment(line) {
        return false;
    }
    let mut t = line.trim_start();
    loop {
        let before = t;
        for m in [
            "public ",
            "private ",
            "protected ",
            "readonly ",
            "static ",
            "async ",
            "get ",
            "set ",
            "abstract ",
            "override ",
            "declare ",
            "pub ",
            "fn ",
            "const ",
        ] {
            t = t.strip_prefix(m).unwrap_or(t).trim_start();
        }
        if t == before {
            break;
        }
    }
    t.strip_prefix(name).is_some_and(|rest| {
        rest.starts_with(['(', ':', '?', '<', '!', '=', ' ', ';', ',']) || rest.is_empty()
    })
}

/// Where `name` (`Export`, `Owner.member`, `./sub:Export`) is declared in `files`: (path, line).
fn find_declaration(files: &[(String, String)], name: &str) -> Option<(String, u64)> {
    let name = name
        .split_once(':')
        .filter(|(s, _)| s.starts_with("./"))
        .map(|(_, n)| n)
        .unwrap_or(name);
    let (owner, member) = match name.split_once('.') {
        Some((o, m)) => (o, Some(m)),
        None => (name, None),
    };
    for (path, src) in files {
        let lines: Vec<&str> = src.lines().collect();
        let Some(i) = lines.iter().position(|l| declares(l, owner)) else {
            continue;
        };
        let Some(m) = member else {
            return Some((path.clone(), i as u64 + 1));
        };
        for (j, l) in lines.iter().enumerate().skip(i + 1).take(400) {
            if declares_member(l, m) {
                return Some((path.clone(), j as u64 + 1));
            }
            // the type's closing brace at the start of a line: the member isn't in it
            if l.starts_with('}') {
                break;
            }
        }
        return Some((path.clone(), i as u64 + 1));
    }
    None
}

/// Whether a file can declare a component's API: source code, not its docs, tests, compositions or stories.
fn is_api_source(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let code = [
        "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "rs", "py", "java", "kt", "go",
    ]
    .iter()
    .any(|e| name.ends_with(&format!(".{e}")));
    code && ![
        ".spec.",
        ".test.",
        ".docs.",
        ".composition.",
        ".compositions.",
        ".stories.",
        ".preview.",
    ]
    .iter()
    .any(|m| name.contains(m))
}

/// A diff's lines: (repository path, line on the head side, removed?, text). A removed line sits where the hunk
/// is on the head side - the line it was removed before.
fn diff_lines(ws_root: &Path, base: &str, dir: &str) -> Vec<(String, u64, bool, String)> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(ws_root)
        .args(["diff", "-U0", "--no-color", "--no-renames", base, "--", dir])
        .stderr(std::process::Stdio::null())
        .output();
    let Ok(o) = out else { return Vec::new() };
    let text = String::from_utf8_lossy(&o.stdout);
    let mut lines = Vec::new();
    let (mut file, mut next) = (String::new(), 0u64);
    for l in text.lines() {
        if let Some(p) = l.strip_prefix("+++ ") {
            file = p.strip_prefix("b/").unwrap_or(p).to_string();
        } else if let Some(h) = l.strip_prefix("@@ ") {
            // `@@ -a,b +c,d @@`
            let new = h
                .split_whitespace()
                .find(|w| w.starts_with('+'))
                .unwrap_or("+1");
            next = new
                .trim_start_matches('+')
                .split(',')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
        } else if l.starts_with("---") {
        } else if let Some(t) = l.strip_prefix('+') {
            lines.push((file.clone(), next, false, t.to_string()));
            next += 1;
        } else if let Some(t) = l.strip_prefix('-') {
            lines.push((file.clone(), next.max(1), true, t.to_string()));
        }
    }
    lines
}

/// The API changes a reviewer should see on their line: the breaking ones and the ones to review, each where it's
/// declared in the head commit (a removed one: where the diff from `base` removed it).
pub(crate) fn api_sites(
    ws: &bit_core::workspace::Workspace,
    base: Option<&str>,
    changes: &BTreeMap<String, Vec<ApiChange>>,
) -> Vec<ApiSite> {
    let Ok(bitmap) = ws.bitmap() else {
        return Vec::new();
    };
    let prefix = repo_prefix(&ws.root);
    let mut out = Vec::new();
    for (id, cs) in changes {
        let relevant: Vec<&ApiChange> = cs
            .iter()
            .filter(|c| c.verdict == BREAKING || c.verdict == REVIEW)
            .collect();
        if relevant.is_empty() {
            continue;
        }
        let Some(e) = bitmap.entries.iter().find(|e| e.id().to_string() == *id) else {
            continue;
        };
        let root_dir = e.root_dir().to_string();
        let files = sources(&ws.root, &root_dir, e.main_file());
        let diff = base
            .map(|b| diff_lines(&ws.root, b, &root_dir))
            .unwrap_or_default();
        let entry = files.first().map(|(p, _)| p.clone());
        for c in relevant {
            let short = c.name.rsplit(['.', ':']).next().unwrap_or(&c.name);
            // (in source files only - a README's code sample or a test naming it isn't where it's declared - a line
            // declaring it first)
            let in_diff = |removed: bool| {
                let named: Vec<&(String, u64, bool, String)> = diff
                    .iter()
                    .filter(|(f, _, r, t)| {
                        *r == removed && is_api_source(f) && words(t).contains(&short)
                    })
                    .collect();
                named
                    .iter()
                    .find(|(_, _, _, t)| declares(t, short))
                    .or(named.first())
                    .map(|(f, l, _, _)| (f.clone(), *l))
            };
            let ws_path = |p: String| format!("{prefix}{p}");
            let at = if c.change == "removed" {
                in_diff(true)
                    .or_else(|| find_declaration(&files, &c.name).map(|(p, l)| (ws_path(p), l)))
                    .or_else(|| entry.clone().map(|p| (ws_path(p), 1)))
            } else {
                find_declaration(&files, &c.name)
                    .map(|(p, l)| (ws_path(p), l))
                    .or_else(|| in_diff(false))
            };
            let Some((path, line)) = at else { continue };
            let what = c
                .reason
                .clone()
                .unwrap_or_else(|| format!("{} {}", c.kind, c.change));
            let title = if c.verdict == BREAKING {
                format!("Breaking API change · {id}")
            } else {
                format!("API change to review · {id}")
            };
            let mut message = format!("{}: {}", c.name, what.replace('`', ""));
            if let Some(a) = c.after.as_deref().filter(|_| c.change != "removed") {
                message.push_str(&format!("\nnow: {}", bit_core::api::one_line(a)));
            }
            if let Some(b) = c.before.as_deref() {
                message.push_str(&format!("\nwas: {}", bit_core::api::one_line(b)));
            }
            out.push(ApiSite {
                path,
                line,
                verdict: c.verdict.clone(),
                title,
                message,
            });
        }
    }
    out
}

/// The build's failures with a file and line: this job's `--build`, then Ripple CI's failed containers (their
/// components' files in this workspace).
pub(crate) fn build_sites(
    ws: &bit_core::workspace::Workspace,
    local: Option<&super::report::LocalBuild>,
    ripple: &[&super::report::Job],
) -> Vec<Site> {
    let prefix = repo_prefix(&ws.root);
    let level = |l: Level| {
        if l == Level::Error {
            "failure"
        } else {
            "warning"
        }
    };
    let mut found: Vec<ci_format::Annotation> = Vec::new();
    if let Some(l) = local {
        found.extend(ci_format::build_annotations(ws, &l.report.tasks, l.loose));
    }
    found.extend(ripple_annotations(ws, ripple));
    found
        .into_iter()
        .filter_map(|a| {
            let (file, line) = (a.file?, a.line?);
            ws.root.join(&file).is_file().then(|| Site {
                path: format!("{prefix}{file}"),
                line,
                level: level(a.level),
                title: a.title,
                message: a.message,
            })
        })
        .collect()
}

/// Ripple CI's failed containers' errors with a file and line in this workspace (workspace-relative paths): parsed
/// from their whole logs, at their components' files. A superseded build has none.
pub(crate) fn ripple_annotations(
    ws: &bit_core::workspace::Workspace,
    ripple: &[&super::report::Job],
) -> Vec<ci_format::Annotation> {
    let bitmap = ws.bitmap().ok();
    let paths = ci_format::PathMap::new(&ws.root);
    let mut found = Vec::new();
    for j in ripple
        .iter()
        .filter(|j| j.state != super::report::BuildState::Superseded)
    {
        for f in j.report.iter().flat_map(|r| &r.failed) {
            let Some(id) = f
                .component_ids
                .first()
                .map(|c| bit_core::ripple::strip_component_version(c).to_string())
            else {
                continue;
            };
            let Some(root) = bitmap
                .as_ref()
                .and_then(|b| b.entries.iter().find(|e| e.id().to_string() == id))
                .map(|e| e.root_dir().to_string())
            else {
                continue;
            };
            let text = f.error_lines(true).join("\n");
            found.extend(ci_format::annotations(
                &ci_format::parse_any(&text),
                &paths,
                &id,
                Some(&root),
                "Ripple CI",
                None,
            ));
        }
    }
    found
        .retain(|a| a.line.is_some() && a.file.as_ref().is_some_and(|f| ws.root.join(f).is_file()));
    // (the build log's text: never a secret on the pull request)
    for a in &mut found {
        a.message = super::report::redact_log(&a.message);
        a.title = super::report::redact_log(&a.title);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<(String, String)> {
        vec![
            ("cart/index.ts".into(), "export { Cart } from './cart';\nexport function formatPrice(amount: number, currency: string) {\n  return '';\n}\n".into()),
            ("cart/cart.ts".into(), "// the class Cart below\nexport class Cart {\n  items: Item[] = [];\n  readonly total?: number;\n  get count() { return 0; }\n}\n".into()),
        ]
    }

    #[test]
    fn declarations_and_members_are_found_on_their_line() {
        assert_eq!(
            find_declaration(&files(), "formatPrice"),
            Some(("cart/index.ts".into(), 2))
        );
        assert_eq!(
            find_declaration(&files(), "Cart"),
            Some(("cart/cart.ts".into(), 2)),
            "not the comment naming it"
        );
        assert_eq!(
            find_declaration(&files(), "Cart.total"),
            Some(("cart/cart.ts".into(), 4))
        );
        assert_eq!(
            find_declaration(&files(), "Cart.count"),
            Some(("cart/cart.ts".into(), 5))
        );
        // a member that's gone: its type's line
        assert_eq!(
            find_declaration(&files(), "Cart.gone"),
            Some(("cart/cart.ts".into(), 2))
        );
        assert_eq!(
            find_declaration(&files(), "./sub:formatPrice"),
            Some(("cart/index.ts".into(), 2))
        );
        assert_eq!(find_declaration(&files(), "missing"), None);
    }

    #[test]
    fn api_changes_are_placed_in_source_files() {
        assert!(
            is_api_source("packages/dough/src/index.ts")
                && is_api_source("a/b.tsx")
                && is_api_source("lib.rs")
        );
        assert!(
            !is_api_source("packages/dough/README.md")
                && !is_api_source("a/b.spec.ts")
                && !is_api_source("a/b.docs.mdx")
                && !is_api_source("a/b.composition.tsx")
        );
    }

    #[test]
    fn annotations_are_sent_once() {
        let s = Site {
            path: "a.ts".into(),
            line: 3,
            level: "warning",
            title: "t".into(),
            message: "m".into(),
        };
        assert_eq!(
            s.to_json(),
            json!({ "path": "a.ts", "start_line": 3, "end_line": 3, "annotation_level": "warning", "title": "t", "message": "m" })
        );
        assert_eq!(s.key(), s.clone().key());
    }
}
