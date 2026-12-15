//! Where each API change is in the component's source: the line declaring the export (or a class's or interface's
//! member) as it is now, for an IDE to mark. A removed export has no declaration left: it's placed on the entry file's
//! first line, where its export was.

use std::path::Path;

use serde::Serialize;

use crate::api::{ApiChange, ApiItem, PackageApi};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ApiLocation {
    /// relative to the component's directory, `/` separators
    pub file: String,
    /// 1-based
    pub line: usize,
    /// 1-based, the name's first character
    pub column: usize,
}

/// The location of each of `changes` (in their order) in `now`, the API read from the component's directory `dir`.
pub fn locate(dir: &Path, now: &PackageApi, changes: &[ApiChange]) -> Vec<Option<ApiLocation>> {
    changes.iter().map(|c| locate_one(dir, now, c)).collect()
}

fn locate_one(dir: &Path, now: &PackageApi, change: &ApiChange) -> Option<ApiLocation> {
    // `./sub:Name`: an entry point's export
    let (items, entry_file, name): (&[ApiItem], &str, &str) = match change
        .name
        .split_once(':')
        .filter(|(s, _)| s.starts_with("./"))
    {
        Some((sub, n)) => {
            let e = now.entries.iter().find(|e| e.subpath == sub)?;
            (&e.items, &e.main_file, n)
        }
        None => (&now.items, &now.main_file, &change.name),
    };
    let (owner, member) = match name.split_once('.') {
        Some((o, m)) => (o, Some(m)),
        None => (name, None),
    };
    let entry = || at_start(dir, entry_file);
    let Some(item) = items.iter().find(|i| i.name == owner) else {
        // removed: its declaration is gone
        return entry();
    };
    // the declaring file (an item re-exported from another package names that package's file: not here)
    let file = item.file.trim_start_matches("./");
    let text = match std::fs::read_to_string(dir.join(file)) {
        Ok(t) => t,
        Err(_) => return entry(),
    };
    let lines: Vec<&str> = text.lines().collect();
    let local = local_name(&lines, owner);
    let decl = declaration(&lines, &local, 0).or_else(|| word_line(&lines, owner, 0));
    let Some((line, column)) = decl else {
        return entry();
    };
    let (line, column) = match member {
        // a member removed from the owner: the owner's declaration
        Some(m) if change.change != "removed" => {
            member_line(&lines, m, line).unwrap_or((line, column))
        }
        _ => (line, column),
    };
    Some(ApiLocation {
        file: file.replace('\\', "/"),
        line: line + 1,
        column: column + 1,
    })
}

fn at_start(dir: &Path, file: &str) -> Option<ApiLocation> {
    dir.join(file).is_file().then(|| ApiLocation {
        file: file.trim_start_matches("./").replace('\\', "/"),
        line: 1,
        column: 1,
    })
}

const MODIFIERS: &[&str] = &[
    "export",
    "default",
    "declare",
    "async",
    "abstract",
    "pub(crate)",
    "pub(super)",
    "pub",
    "unsafe",
    "extern",
];
const KEYWORDS: &[&str] = &[
    "function*",
    "function",
    "class",
    "interface",
    "type",
    "enum",
    "const",
    "let",
    "var",
    "namespace",
    "module",
    "fn",
    "struct",
    "trait",
    "mod",
    "static",
    "union",
    "macro_rules!",
];
const MEMBER_MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "static",
    "readonly",
    "async",
    "get",
    "set",
    "abstract",
    "override",
    "declare",
    "pub(crate)",
    "pub",
    "fn",
    "const",
];

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// `s` without the leading words in `words` (each followed by whitespace)
fn strip_words<'a>(mut s: &'a str, words: &[&str]) -> &'a str {
    loop {
        let before = s;
        for w in words {
            if let Some(rest) = s.strip_prefix(w) {
                if rest.starts_with(char::is_whitespace) {
                    s = rest.trim_start();
                }
            }
        }
        if s == before {
            return s;
        }
    }
}

/// The local name an export is declared under: `export { pay as retry }` declares `pay`.
fn local_name(lines: &[&str], exported: &str) -> String {
    for l in lines {
        let Some(i) = l.find("export") else { continue };
        let rest = &l[i..];
        if !rest.contains('{') {
            continue;
        }
        for spec in rest.split(['{', '}', ',']) {
            let words: Vec<&str> = spec.split_whitespace().collect();
            if let [local, "as", name] = words.as_slice() {
                if *name == exported {
                    return local.to_string();
                }
            }
        }
    }
    exported.to_string()
}

/// The line (0-based) and column declaring `name` at the top level: `export function name`, `class name`,
/// `export const name =`, `pub fn name`…, from line `from`.
fn declaration(lines: &[&str], name: &str, from: usize) -> Option<(usize, usize)> {
    for (i, l) in lines.iter().enumerate().skip(from) {
        let t = strip_words(l.trim_start(), MODIFIERS);
        for kw in KEYWORDS {
            let Some(rest) = t.strip_prefix(kw) else {
                continue;
            };
            if !rest.starts_with(char::is_whitespace) {
                continue;
            }
            let rest = strip_words(rest.trim_start(), &["enum", "mut"]);
            let ident: String = rest.chars().take_while(|c| is_ident(*c)).collect();
            if ident == name {
                return Some((i, column_of(l, name, l.len() - rest.len())));
            }
        }
    }
    None
}

/// The first line naming `name` as a whole word (a declaration the keywords don't cover: `module.exports.name =`)
fn word_line(lines: &[&str], name: &str, from: usize) -> Option<(usize, usize)> {
    lines
        .iter()
        .enumerate()
        .skip(from)
        .find_map(|(i, l)| word_at(l, name).map(|c| (i, l[..c].chars().count())))
}

/// The byte offset of `name` as a whole word in `l`
fn word_at(l: &str, name: &str) -> Option<usize> {
    l.match_indices(name).map(|(i, _)| i).find(|&i| {
        let before = l[..i].chars().next_back().is_none_or(|c| !is_ident(c));
        let after = l[i + name.len()..]
            .chars()
            .next()
            .is_none_or(|c| !is_ident(c));
        before && after
    })
}

/// The column (in characters) of `name` in `l`, searched from byte `from`
fn column_of(l: &str, name: &str, from: usize) -> usize {
    let at = l
        .get(from..)
        .and_then(|r| r.find(name))
        .map(|i| i + from)
        .unwrap_or(0);
    l[..at].chars().count()
}

/// A member's line after its owner's declaration (line `owner`): `retry(`, `size:`, `size?:`, `get size(`
fn member_line(lines: &[&str], member: &str, owner: usize) -> Option<(usize, usize)> {
    for (i, l) in lines.iter().enumerate().skip(owner + 1) {
        let t = strip_words(l.trim_start(), MEMBER_MODIFIERS);
        let Some(rest) = t.strip_prefix(member) else {
            continue;
        };
        if rest.starts_with(|c: char| {
            matches!(c, '(' | ':' | '?' | '<' | '=' | '!' | ';' | ',') || c.is_whitespace()
        }) || rest.is_empty()
        {
            return Some((i, column_of(l, member, l.len() - t.len())));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<&str> {
        s.lines().collect()
    }

    #[test]
    fn finds_top_level_declarations() {
        let src = "import x from 'y';\n\nexport async function retry(id: string) {}\nexport const total = 1;\nexport default class Box {}\npub fn parse(s: &str) {}\nexport const enum Mode { A }\n";
        let l = lines(src);
        assert_eq!(declaration(&l, "retry", 0), Some((2, 22)));
        assert_eq!(declaration(&l, "total", 0), Some((3, 13)));
        assert_eq!(declaration(&l, "Box", 0), Some((4, 21)));
        assert_eq!(declaration(&l, "parse", 0), Some((5, 7)));
        assert_eq!(declaration(&l, "Mode", 0), Some((6, 18)));
        assert_eq!(declaration(&l, "retr", 0), None);
    }

    #[test]
    fn follows_a_renamed_export_to_its_local_declaration() {
        let l = lines("function pay() {}\nexport { pay as retry, other };\n");
        assert_eq!(local_name(&l, "retry"), "pay");
        assert_eq!(local_name(&l, "other"), "other");
    }

    #[test]
    fn finds_members_after_their_owner() {
        let l = lines("export class Box {\n  private size: number;\n  static async open(): Promise<void> {}\n  get width() { return 1 }\n}\n");
        assert_eq!(member_line(&l, "size", 0), Some((1, 10)));
        assert_eq!(member_line(&l, "open", 0), Some((2, 15)));
        assert_eq!(member_line(&l, "width", 0), Some((3, 6)));
    }
}
