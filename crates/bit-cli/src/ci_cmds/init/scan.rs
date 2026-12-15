//! Existing Bit CI in a repository, and `--migrate` taking it over.
//!
//! The scan reads every CI file of every provider - GitHub's `.github/workflows/*.y*ml`, `.gitlab-ci.yml` and the
//! local files it `include:`s, `azure-pipelines.yml` and the templates it references, `bitbucket-pipelines.yml` -
//! for Bit steps (`bit-tasks/`, `bit ci `, `bitx ci `, `bvm install`, `teambit/bit-git-sync`) outside bitx's managed
//! blocks, and for managed blocks in a file other than the one being written. Each is a second exporter: two
//! pipelines snapping and tagging the same components race each other.
//!
//! Migrating disables what it found, at the smallest unit that keeps the file working: a GitHub workflow whose jobs
//! are all Bit's is renamed to `*.disabled` (GitHub runs `.yml`/`.yaml` only), else its Bit jobs are commented out;
//! elsewhere the Bit job (GitLab), step (Azure, Bitbucket) or list item is commented out - and its parent too when
//! nothing would be left of it, or it can't do without it (a job's `steps:`), and whatever uses it by anchor or
//! `extends:`. Another file's managed block is removed.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{bail, Result};

use super::managed;
use super::outline::{flow_scalars, unquote, Node, Outline};
use super::Provider;

const PATTERNS: [&str; 5] = [
    "bit-tasks/",
    "bit ci ",
    "bitx ci ",
    "bvm install",
    "teambit/bit-git-sync",
];

/// A CI file of the repository.
pub struct CiFile {
    /// from the repository root, `/`-separated
    pub rel: String,
    pub provider: Provider,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// a Bit step outside bitx's blocks
    Legacy,
    /// a bitx managed block (in a file other than the one being written)
    Managed,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub rel: String,
    /// 1-based
    pub line: usize,
    pub text: String,
    pub kind: Kind,
}

/// Every CI file of every provider, in a stable order.
pub fn ci_files(repo_root: &Path) -> Vec<CiFile> {
    let mut out: Vec<CiFile> = Vec::new();
    let add = |out: &mut Vec<CiFile>, rel: String, provider: Provider| -> Option<String> {
        if out.iter().any(|f| f.rel == rel) {
            return None;
        }
        let text = std::fs::read_to_string(repo_root.join(&rel)).ok()?;
        out.push(CiFile {
            rel,
            provider,
            text: text.clone(),
        });
        Some(text)
    };
    let mut workflows: Vec<String> = std::fs::read_dir(repo_root.join(".github/workflows"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.path().is_file()
                && e.path()
                    .extension()
                    .is_some_and(|x| x == "yml" || x == "yaml")
        })
        .map(|e| format!(".github/workflows/{}", e.file_name().to_string_lossy()))
        .collect();
    workflows.sort();
    for rel in workflows {
        add(&mut out, rel, Provider::GitHub);
    }
    let mut queue = vec![
        (Provider::GitLab, Provider::GitLab.rel().to_string()),
        (Provider::Azure, Provider::Azure.rel().to_string()),
    ];
    while let Some((provider, rel)) = queue.pop() {
        let Some(text) = add(&mut out, rel.clone(), provider) else {
            continue;
        };
        let o = Outline::new(&text);
        let refs = match provider {
            Provider::GitLab => gitlab_includes(&o, repo_root),
            _ => azure_templates(&o, &rel, repo_root),
        };
        queue.extend(refs.into_iter().rev().map(|r| (provider, r)));
    }
    add(
        &mut out,
        Provider::Bitbucket.rel().to_string(),
        Provider::Bitbucket,
    );
    out
}

/// The local files a GitLab pipeline `include:`s (globs expanded), from the repository root.
fn gitlab_includes(o: &Outline, repo_root: &Path) -> Vec<String> {
    let Some(inc) = o.child(None, "include") else {
        return Vec::new();
    };
    let mut locals = flow_scalars(&o.inline_value(inc));
    for c in o.children(Some(inc)) {
        if o.is_item(c) {
            match o.child(Some(c), "local") {
                Some(l) => locals.push(unquote(&o.inline_value(l))),
                None if o
                    .children(Some(c))
                    .first()
                    .is_some_and(|k| o.key(*k).is_none()) =>
                {
                    locals.push(o.item_scalar(c))
                }
                None => {}
            }
        } else if o.key(c).as_deref() == Some("local") {
            locals.push(unquote(&o.inline_value(c)));
        }
    }
    locals
        .into_iter()
        .filter(|l| !l.is_empty() && !l.contains("://") && !l.contains('$'))
        .flat_map(|l| expand(repo_root, l.trim_start_matches('/')))
        .collect()
}

/// The local templates an Azure pipeline references (`template: x.yml`; `x.yml@repo` is another repository's).
fn azure_templates(o: &Outline, rel: &str, repo_root: &Path) -> Vec<String> {
    let dir = Path::new(rel)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    (0..o.len())
        .filter(|&i| o.structural(i))
        .filter_map(|i| {
            let t = o.text(i).trim_start();
            let t = t.strip_prefix("- ").unwrap_or(t);
            let v = unquote(super::outline::strip_comment(t.strip_prefix("template:")?));
            if v.is_empty() || v.contains(['@', '$', '{']) {
                return None;
            }
            let joined = match v.strip_prefix('/') {
                Some(abs) => abs.to_string(),
                None if dir.is_empty() => v,
                None => format!("{dir}/{v}"),
            };
            let norm = normalize(&joined)?;
            repo_root.join(&norm).is_file().then_some(norm)
        })
        .collect()
}

/// `a/./b/../c` → `a/c`; None when it climbs out of the repository.
fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// A path, or the files a glob in it matches (walked from its literal directory).
fn expand(repo_root: &Path, pattern: &str) -> Vec<String> {
    if !pattern.contains(['*', '?', '[']) {
        return normalize(pattern)
            .filter(|p| repo_root.join(p).is_file())
            .into_iter()
            .collect();
    }
    let Ok(glob) = globset::GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
    else {
        return Vec::new();
    };
    let base: Vec<&str> = pattern
        .split('/')
        .take_while(|c| !c.contains(['*', '?', '[']))
        .collect();
    let mut found = Vec::new();
    let mut stack = vec![base.join("/")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(repo_root.join(&dir)) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let rel = if dir.is_empty() {
                name.clone()
            } else {
                format!("{dir}/{name}")
            };
            if e.path().is_dir() {
                if name != ".git" && name != "node_modules" {
                    stack.push(rel);
                }
            } else if glob.is_match(&rel) {
                found.push(rel);
            }
        }
    }
    found.sort();
    found
}

/// Whether a line runs Bit: one of the patterns, `bit ci ` as its own word.
fn is_bit_line(line: &str) -> bool {
    PATTERNS.iter().any(|p| {
        line.match_indices(p).any(|(i, _)| {
            *p != "bit ci "
                || i == 0
                || !line[..i].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
    })
}

/// The Bit steps outside managed blocks in every file, and the managed blocks of files other than `target`.
pub fn findings(files: &[CiFile], target: &str) -> Result<Vec<Finding>> {
    let mut out = Vec::new();
    for f in files {
        let blocks = managed::blocks(&f.text).map_err(|e| anyhow::anyhow!("{}: {e}", f.rel))?;
        let inside = |i: usize| blocks.iter().any(|b| b.start <= i && i < b.end);
        let o = Outline::new(&f.text);
        for i in (0..o.len()).filter(|&i| o.structural(i) && !inside(i) && is_bit_line(o.text(i))) {
            out.push(Finding {
                rel: f.rel.clone(),
                line: i + 1,
                text: o.text(i).trim().to_string(),
                kind: Kind::Legacy,
            });
        }
        if f.rel != target {
            out.extend(blocks.iter().map(|b| Finding {
                rel: f.rel.clone(),
                line: b.start + 1,
                text: "a bitx ci managed block".into(),
                kind: Kind::Managed,
            }));
        }
    }
    Ok(out)
}

/// What `--migrate` does to a file.
#[derive(Debug, PartialEq)]
pub enum Edit {
    /// the new text (empty: the whole file is replaced by bitx's)
    Rewrite(String),
    /// renamed to `<file>.disabled`
    Disable,
}

#[derive(Debug)]
pub struct Migration {
    pub edits: Vec<(String, Edit)>,
    /// what it does, one line each
    pub actions: Vec<String>,
}

/// The migration of every file with findings; `target` is the file `bitx ci init` writes.
pub fn migrate(files: &[CiFile], findings: &[Finding], target: &str) -> Result<Migration> {
    let mut m = Migration {
        edits: Vec::new(),
        actions: Vec::new(),
    };
    for f in files {
        let mine: Vec<&Finding> = findings.iter().filter(|x| x.rel == f.rel).collect();
        if mine.is_empty() {
            continue;
        }
        let mut text = f.text.clone();
        if mine.iter().any(|x| x.kind == Kind::Managed) {
            let blocks = managed::blocks(&text)?;
            text = managed::strip(&text, &blocks).text;
            m.actions
                .push(format!("remove the bitx ci block from {}", f.rel));
        }
        let lines: Vec<usize> = {
            let o = Outline::new(&text);
            (0..o.len())
                .filter(|&i| o.structural(i) && is_bit_line(o.text(i)))
                .collect()
        };
        if lines.is_empty() {
            m.edits.push((f.rel.clone(), Edit::Rewrite(text)));
            continue;
        }
        let o = Outline::new(&text);
        let units = match f.provider {
            Provider::GitHub => match github_jobs(&o, &lines, &f.rel)? {
                Some(jobs) => jobs,
                None if f.rel == target => {
                    m.actions.push(format!(
                        "replace {} (every job in it is Bit's) with bitx's workflow",
                        f.rel
                    ));
                    m.edits.push((f.rel.clone(), Edit::Rewrite(String::new())));
                    continue;
                }
                None => {
                    m.actions.push(format!(
                        "disable {} (every job in it is Bit's): rename it to {}.disabled",
                        f.rel, f.rel
                    ));
                    m.edits.push((f.rel.clone(), Edit::Disable));
                    continue;
                }
            },
            p => settle(&o, p, lines.iter().map(|&l| unit_of(&o, p, l)).collect()),
        };
        for u in &units {
            m.actions.push(format!(
                "comment out {} in {} (lines {}-{})",
                describe(&o, *u),
                f.rel,
                u.line + 1,
                o.end(*u)
            ));
        }
        m.edits
            .push((f.rel.clone(), Edit::Rewrite(comment_out(&o, &units))));
    }
    Ok(m)
}

/// A GitHub workflow's Bit jobs; None when every job is (or a Bit step is outside `jobs:`). An error when a job left
/// running `needs:` one of them.
fn github_jobs(o: &Outline, lines: &[usize], rel: &str) -> Result<Option<Vec<Node>>> {
    let Some(jobs) = o.child(None, "jobs") else {
        return Ok(None);
    };
    let all = o.children(Some(jobs));
    let mut bit = Vec::new();
    for &l in lines {
        let Some(job) = all.iter().find(|j| j.line <= l && l < o.end(**j)) else {
            return Ok(None);
        };
        if !bit.contains(job) {
            bit.push(*job);
        }
    }
    if bit.len() == all.len() {
        return Ok(None);
    }
    let names: BTreeSet<String> = bit.iter().filter_map(|j| o.key(*j)).collect();
    for job in all.iter().filter(|j| !bit.contains(j)) {
        let Some(needs) = o.child(Some(*job), "needs") else {
            continue;
        };
        let mut needed = flow_scalars(&o.inline_value(needs));
        needed.extend(
            o.children(Some(needs))
                .into_iter()
                .filter(|i| o.is_item(*i))
                .map(|i| o.item_scalar(i)),
        );
        if let Some(n) = needed.iter().find(|n| names.contains(*n)) {
            bail!("{rel}: job `{}` needs `{n}`, a Bit job --migrate would disable: migrate this workflow by hand", o.key(*job).unwrap_or_default());
        }
    }
    bit.sort_by_key(|j| j.line);
    Ok(Some(bit))
}

/// GitLab's top-level keys that aren't jobs: a Bit line in one disables its list item, not the key.
const GITLAB_KEYWORDS: [&str; 11] = [
    "default",
    "include",
    "stages",
    "variables",
    "workflow",
    "image",
    "services",
    "cache",
    "before_script",
    "after_script",
    "spec",
];

/// The node holding a Bit line that migrating comments out (an item, not the key beside its dash).
fn unit_of(o: &Outline, provider: Provider, line: usize) -> Node {
    let path = o.path_to(line);
    let Some(top) = path.first().copied() else {
        return Node {
            line,
            col: o.indent(line),
        };
    };
    let items: Vec<(usize, Node)> = path
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, n)| o.is_item(*n))
        .collect();
    let innermost = items.last().map(|(_, n)| *n);
    let unit = match provider {
        Provider::GitLab if GITLAB_KEYWORDS.contains(&o.key(top).unwrap_or_default().as_str()) => {
            innermost.unwrap_or(top)
        }
        Provider::GitLab | Provider::GitHub => top,
        Provider::Azure => items
            .iter()
            .rev()
            .find(|(i, _)| *i > 0 && o.key(path[i - 1]).as_deref() == Some("steps"))
            .map(|(_, n)| *n)
            .or(innermost)
            .unwrap_or(top),
        Provider::Bitbucket => items
            .iter()
            .rev()
            .find(|(_, n)| {
                o.children(Some(*n))
                    .first()
                    .and_then(|k| o.key(*k))
                    .as_deref()
                    == Some("step")
            })
            .map(|(_, n)| *n)
            .or(innermost)
            .unwrap_or(top),
    };
    item_of(o, unit)
}

/// An item's inline key → the item (commenting from the key would leave its dash).
fn item_of(o: &Outline, n: Node) -> Node {
    let ind = o.indent(n.line);
    if n.col > ind
        && o.is_item(Node {
            line: n.line,
            col: ind,
        })
    {
        Node {
            line: n.line,
            col: ind,
        }
    } else {
        n
    }
}

fn contains(o: &Outline, u: Node, n: Node) -> bool {
    u.line <= n.line && n.line < o.end(u).max(u.line + 1) && (n.line > u.line || n.col >= u.col)
}

/// The keys a parent can't do without: commenting one out comments out its parent.
fn essential(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Azure => &["steps", "jobs", "stages"],
        Provider::GitLab => &["script"],
        Provider::Bitbucket => &["script", "step"],
        Provider::GitHub => &["steps"],
    }
}

/// The units grown until the file stays whole: a parent left empty or without an essential key goes too, and what
/// uses a unit by anchor (`*name`) or GitLab name (`extends: .name`). Nested units folded into their outermost.
fn settle(o: &Outline, provider: Provider, mut units: Vec<Node>) -> Vec<Node> {
    loop {
        let mut grown = Vec::new();
        let covered = |units: &[Node], n: Node| units.iter().any(|u| contains(o, *u, n));
        for u in &units {
            let anc = o.ancestors(*u);
            let Some(parent) = anc.len().checked_sub(2).map(|i| anc[i]) else {
                continue;
            };
            let parent = item_of(o, parent);
            let lone = o.children(Some(parent)).iter().all(|c| covered(&units, *c));
            let needed = o
                .key(*u)
                .is_some_and(|k| essential(provider).contains(&k.as_str()));
            if (lone || needed) && !covered(&units, parent) {
                grown.push(parent);
            }
        }
        let names = used_names(o, provider, &units);
        for i in (0..o.len()).filter(|&i| o.structural(i)) {
            let n = Node {
                line: i,
                col: o.indent(i),
            };
            if !covered(&units, n) && references(o.text(i), &names) {
                let u = unit_of(o, provider, i);
                if !covered(&units, u) {
                    grown.push(u);
                }
            }
        }
        if grown.is_empty() {
            break;
        }
        units.extend(grown);
    }
    let mut out: Vec<Node> = units
        .iter()
        .copied()
        .filter(|u| !units.iter().any(|v| v != u && contains(o, *v, *u)))
        .collect();
    out.sort_by_key(|u| (u.line, u.col));
    out.dedup();
    out
}

/// The names other entries use the units by: their anchors (`&name`), GitLab's hidden jobs (`.name`).
fn used_names(o: &Outline, provider: Provider, units: &[Node]) -> Vec<String> {
    let mut names = Vec::new();
    for u in units {
        if provider == Provider::GitLab && u.col == 0 {
            names.extend(o.key(*u).filter(|k| k.starts_with('.')));
        }
        for i in u.line..o.end(*u) {
            let t = o.text(i);
            for (at, _) in t.match_indices('&') {
                if at == 0
                    || !(t[..at].ends_with(": ")
                        || t[..at].ends_with("- ")
                        || t[..at].trim().is_empty())
                {
                    continue;
                }
                let name: String = t[at + 1..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                    .collect();
                if !name.is_empty() {
                    names.push(format!("*{name}"));
                }
            }
        }
    }
    names
}

/// Whether a line uses one of the names: an alias as a value, a GitLab name as a word.
fn references(line: &str, names: &[String]) -> bool {
    names.iter().any(|n| {
        line.match_indices(n.as_str()).any(|(at, _)| {
            let before = line[..at].chars().last();
            let after = line[at + n.len()..].chars().next();
            let word = |c: Option<char>| {
                c.is_none_or(|c| !(c.is_ascii_alphanumeric() || "_-.".contains(c)))
            };
            word(after)
                && if n.starts_with('*') {
                    before.is_none_or(|c| c == ' ' || c == '[' || c == ',')
                } else {
                    word(before)
                }
        })
    })
}

/// A unit's name for the summary.
fn describe(o: &Outline, u: Node) -> String {
    match o.key(u) {
        Some(k) => format!("`{k}`"),
        None => format!("`{}`", o.text(u.line).trim().trim_start_matches("- ")),
    }
}

/// The text with each unit's lines commented out at its column, under a line saying why.
fn comment_out(o: &Outline, units: &[Node]) -> String {
    let nl = managed::newline(&o.raw.concat());
    let mut out = String::new();
    let mut i = 0;
    while i < o.len() {
        let Some(u) = units.iter().find(|u| u.line == i) else {
            out.push_str(o.raw[i]);
            i += 1;
            continue;
        };
        let pad = " ".repeat(u.col);
        out.push_str(&format!(
            "{pad}# bitx ci init --migrate: replaced by bitx's managed `bitx ci run` block{nl}"
        ));
        let end = o.end(*u);
        for j in i..end {
            if o.blank(j) {
                out.push_str(o.raw[j]);
                continue;
            }
            let t = o.text(j);
            let c = u.col.min(o.indent(j));
            out.push_str(&format!("{}# {}{nl}", &t[..c], &t[c..]));
        }
        i = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_lines() {
        for l in [
            "uses: bit-tasks/init@v2",
            "run: bit ci pr --message x",
            "- npx @teambit/bvm install",
            "bitx ci run --wait",
            "uses: teambit/bit-git-sync@v1",
        ] {
            assert!(is_bit_line(l), "{l}");
        }
        for l in ["run: orbit ci thing", "run: make ci", "name: bit"] {
            assert!(!is_bit_line(l), "{l}");
        }
    }

    fn yaml_ok(text: &str) {
        yaml_rust2::YamlLoader::load_from_str(text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    }

    #[test]
    fn azure_steps_escalate_to_their_job() {
        let text = "\
jobs:
- job: build
  steps:
  - script: make
- job: bit
  steps:
  - script: npx @teambit/bvm install
  - script: bit ci pr
";
        let files = [CiFile {
            rel: "azure-pipelines.yml".into(),
            provider: Provider::Azure,
            text: text.into(),
        }];
        let f = findings(&files, "azure-pipelines.yml").unwrap();
        assert_eq!(f.iter().map(|x| x.line).collect::<Vec<_>>(), [7, 8]);
        let m = migrate(&files, &f, "azure-pipelines.yml").unwrap();
        let Edit::Rewrite(out) = &m.edits[0].1 else {
            panic!()
        };
        assert!(
            out.starts_with(
                "jobs:\n- job: build\n  steps:\n  - script: make\n# bitx ci init --migrate"
            ),
            "{out}"
        );
        assert!(out.contains("# - job: bit\n#   steps:\n#   - script: npx @teambit/bvm install\n#   - script: bit ci pr\n"), "{out}");
        yaml_ok(out);
        assert!(findings(
            &[CiFile {
                rel: "a".into(),
                provider: Provider::Azure,
                text: out.clone()
            }],
            "a"
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn bitbucket_anchors_and_gitlab_extends_go_with_their_definition() {
        let bb = "\
definitions:
  steps:
    - step: &legacy
        script:
          - bit ci merge
pipelines:
  branches:
    main:
      - step: *legacy
      - step:
          script: [make]
";
        let files = [CiFile {
            rel: "bitbucket-pipelines.yml".into(),
            provider: Provider::Bitbucket,
            text: bb.into(),
        }];
        let m = migrate(&files, &findings(&files, "x").unwrap(), "x").unwrap();
        let Edit::Rewrite(out) = &m.edits[0].1 else {
            panic!()
        };
        // the definition left `definitions:` empty: it goes too; the pipeline's alias of it goes with it
        assert!(
            out.contains("\n# definitions:\n#   steps:\n")
                && out.contains("      # - step: *legacy\n      - step:\n"),
            "{out}"
        );
        yaml_ok(out);
        let gl = ".bit:\n  before_script: [npx @teambit/bvm install]\nexport:\n  extends: .bit\n  script: [bit ci merge]\ntest:\n  script: [make]\n";
        let files = [CiFile {
            rel: ".gitlab-ci.yml".into(),
            provider: Provider::GitLab,
            text: gl.into(),
        }];
        let m = migrate(&files, &findings(&files, "x").unwrap(), "x").unwrap();
        let Edit::Rewrite(out) = &m.edits[0].1 else {
            panic!()
        };
        assert!(
            out.contains("# .bit:\n")
                && out.contains("# export:\n")
                && out.ends_with("test:\n  script: [make]\n"),
            "{out}"
        );
        yaml_ok(out);
    }

    #[test]
    fn github_disables_an_all_bit_workflow_and_comments_out_bit_jobs() {
        let all = "on: push\njobs:\n  pr:\n    steps:\n      - uses: bit-tasks/init@v2\n";
        let mixed = "on: push\njobs:\n  lint:\n    runs-on: x\n    steps: [{run: make}]\n  bit:\n    steps:\n      - uses: bit-tasks/init@v2\n";
        let files = [
            CiFile {
                rel: ".github/workflows/a.yml".into(),
                provider: Provider::GitHub,
                text: all.into(),
            },
            CiFile {
                rel: ".github/workflows/b.yml".into(),
                provider: Provider::GitHub,
                text: mixed.into(),
            },
        ];
        let target = ".github/workflows/bit.yml";
        let m = migrate(&files, &findings(&files, target).unwrap(), target).unwrap();
        assert_eq!(
            m.edits[0],
            (".github/workflows/a.yml".into(), Edit::Disable)
        );
        let Edit::Rewrite(out) = &m.edits[1].1 else {
            panic!()
        };
        assert!(
            out.contains("    steps: [{run: make}]\n  # bitx ci init --migrate")
                && out.ends_with("  # bit:\n  #   steps:\n  #     - uses: bit-tasks/init@v2\n"),
            "{out}"
        );
        yaml_ok(out);
        let needs = mixed.replace("runs-on: x", "needs: [bit]");
        let files = [CiFile {
            rel: "w.yml".into(),
            provider: Provider::GitHub,
            text: needs,
        }];
        assert!(migrate(&files, &findings(&files, target).unwrap(), target)
            .unwrap_err()
            .to_string()
            .contains("needs `bit`"));
    }
}
