//! Editing a TOML file as text, where bitx adds to a file its author wrote (a workspace root's `members`, a
//! `pyproject.toml`'s dependency groups): what's added goes in place, the rest of the file - its comments, order,
//! layout and line endings - stays as written. Strings (basic, literal, multi-line) and comments are read as TOML reads
//! them, so a `#` or a `]` inside a string, or a key's name inside another value, is never taken for syntax.

/// The file's line ending: `\r\n` when its lines end so, else `\n`.
pub fn line_ending(src: &str) -> &'static str {
    if src.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Where the string starting at `i` (its opening quote) ends: the byte after its closing quote(s). TOML's four kinds -
/// `"…"` with escapes, `'…'` literal, `"""…"""` and `'''…'''` multi-line.
fn string_end(b: &[u8], i: usize) -> usize {
    let q = b[i];
    if b.len() >= i + 3 && b[i + 1] == q && b[i + 2] == q {
        let mut j = i + 3;
        while j < b.len() {
            if q == b'"' && b[j] == b'\\' {
                j += 2;
                continue;
            }
            if b[j] == q && b.get(j + 1) == Some(&q) && b.get(j + 2) == Some(&q) {
                // (up to two more quotes belong to the string: `""""` ends with one in it)
                let mut k = j + 3;
                while k < b.len() && b[k] == q && k < j + 5 {
                    k += 1;
                }
                return k;
            }
            j += 1;
        }
        return b.len();
    }
    let mut j = i + 1;
    while j < b.len() && b[j] != q && b[j] != b'\n' {
        if q == b'"' && b[j] == b'\\' {
            j += 1;
        }
        j += 1;
    }
    (j + 1).min(b.len())
}

/// The span of `line` that is TOML, without its comment: where a `#` outside any string starts, else its end.
pub fn code_end(line: &str) -> usize {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => i = string_end(b, i),
            b'#' => return i,
            _ => i += 1,
        }
    }
    b.len()
}

/// The line in `src[from..to]` that assigns `key` at the top level of its table (not a line inside an array or a
/// multi-line string, not a value that merely starts with the key's text): the byte offset of its start.
pub fn key_line(src: &str, from: usize, to: usize, key: &str) -> Option<usize> {
    let b = src.as_bytes();
    let (mut i, mut depth, mut line_start) = (from, 0usize, true);
    while i < to {
        if line_start && depth == 0 {
            let rest = &src[i..to];
            let trimmed = rest.trim_start_matches([' ', '\t']);
            let lead = rest.len() - trimmed.len();
            let name_len = if let Some(r) = trimmed.strip_prefix('"') {
                r.find('"').filter(|&e| &r[..e] == key).map(|e| e + 2)
            } else if let Some(r) = trimmed.strip_prefix('\'') {
                r.find('\'').filter(|&e| &r[..e] == key).map(|e| e + 2)
            } else {
                trimmed.strip_prefix(key).filter(|r| !r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')).map(|_| key.len())
            };
            if let Some(n) = name_len {
                if trimmed[n..].trim_start_matches([' ', '\t']).starts_with('=') {
                    return Some(i);
                }
            }
            i += lead;
            line_start = false;
            continue;
        }
        match b[i] {
            b'"' | b'\'' => {
                i = string_end(b, i);
                continue;
            }
            b'#' => {
                while i < to && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth = depth.saturating_sub(1),
            b'\n' => line_start = true,
            _ => {}
        }
        i += 1;
    }
    None
}

/// The array assigned on the key line at `line_at`: (its `[`, its matching `]`). None when the value isn't an array.
pub fn array_span(src: &str, line_at: usize) -> Option<(usize, usize)> {
    let b = src.as_bytes();
    let line_end = src[line_at..].find('\n').map(|e| line_at + e).unwrap_or(src.len());
    let line = &src[line_at..line_end];
    let eq = line_at + line[..code_end(line)].find('=')?;
    let open = eq + 1 + src[eq + 1..].find(|c: char| !c.is_whitespace())?;
    if b[open] != b'[' {
        return None;
    }
    let (mut i, mut depth) = (open, 0usize);
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                i = string_end(b, i);
                continue;
            }
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return (b[i] == b']').then_some((open, i));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// `src` with `items` (TOML values, written as given) appended to the array at `open..=close` ([`array_span`]): on its
/// line when it's on one (`["a", "b"]`), else each on its own line before the closing bracket's, indented as the
/// last item, the last item given its comma before any comment on its line, in the file's line ending. None when the
/// closing bracket shares its line with an item (`  "a"]`): no place to add lines as its author lays them out.
pub fn append_to_array(src: &str, open: usize, close: usize, items: &[String]) -> Option<String> {
    let nl = line_ending(src);
    let inner = &src[open + 1..close];
    let has_items = inner.lines().any(|l| !l[..code_end(l)].trim().is_empty());
    if !inner.contains('\n') {
        let code = inner.trim_end();
        let sep = if !has_items { "" } else if code.ends_with(',') { " " } else { ", " };
        let at = open + 1 + code.len();
        return Some(format!("{}{sep}{}{}", &src[..at], items.join(", "), &src[at..]));
    }
    let line_start = src[..close].rfind('\n').map(|i| i + 1).unwrap_or(close);
    if !src[line_start..close].trim().is_empty() {
        return None;
    }
    // the last line holding an item: its indentation, and its code given a trailing comma
    let body = &src[open + 1..line_start];
    let mut head = src[..open + 1].to_string();
    let mut indent = "    ".to_string();
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let last = lines.iter().rposition(|l| !l[..code_end(l)].trim().is_empty());
    for (n, l) in lines.iter().enumerate() {
        if Some(n) == last {
            indent = l.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            let c = code_end(l);
            let code = l[..c].trim_end_matches([' ', '\t', '\r', '\n']);
            if code.ends_with(',') || code.trim_start() == "[" {
                head.push_str(l);
            } else {
                head.push_str(code);
                head.push(',');
                head.push_str(&l[code.len()..]);
            }
        } else {
            head.push_str(l);
        }
    }
    let added: String = items.iter().map(|x| format!("{indent}{x},{nl}")).collect();
    Some(format!("{head}{added}{}", &src[line_start..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(src: &str, key: &str, items: &[&str]) -> Option<String> {
        let at = key_line(src, 0, src.len(), key)?;
        let (o, c) = array_span(src, at)?;
        append_to_array(src, o, c, &items.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    /// a multi-line array whose last item has a comment after it: the items go on their own lines, the comment stays
    #[test]
    fn a_trailing_comment_stays_on_its_item() {
        let src = "[tool.uv.workspace]\nmembers = [\n    \"x/*\",  # globbed\n]\n";
        assert_eq!(add(src, "members", &["\"a\""]).unwrap(), "[tool.uv.workspace]\nmembers = [\n    \"x/*\",  # globbed\n    \"a\",\n]\n");
        let src = "members = [\n  \"x/*\"  # globbed, no comma\n]\n";
        assert_eq!(add(src, "members", &["\"a\"", "\"b\""]).unwrap(), "members = [\n  \"x/*\",  # globbed, no comma\n  \"a\",\n  \"b\",\n]\n");
        // a comment on its own line, and a `]` in a comment
        let src = "members = [\n    \"x\",\n    # more below ]\n]\n";
        assert_eq!(add(src, "members", &["\"a\""]).unwrap(), "members = [\n    \"x\",\n    # more below ]\n    \"a\",\n]\n");
    }

    /// a `#` inside a string - a URL's fragment - is no comment: the comma goes after the string
    #[test]
    fn a_hash_inside_a_string_is_not_a_comment() {
        let src = "dev = [\n    \"foo @ https://h/x#egg=foo\"  # pinned\n]\n";
        assert_eq!(add(src, "dev", &["\"bar\""]).unwrap(), "dev = [\n    \"foo @ https://h/x#egg=foo\",  # pinned\n    \"bar\",\n]\n");
        let src = "dev = ['a#b']\n";
        assert_eq!(add(src, "dev", &["\"c\""]).unwrap(), "dev = ['a#b', \"c\"]\n");
    }

    /// a key is its line's, at its table's top level: not an item of another array that starts with its name
    #[test]
    fn a_key_is_never_an_item_starting_with_its_name() {
        let src = "[dependency-groups]\nlint = [\n    \"dev==1.0\",\n    dev = 1,\n]\ndev = [\"pytest\"]\n";
        let at = key_line(src, 0, src.len(), "dev").unwrap();
        assert!(src[at..].starts_with("dev = [\"pytest\"]"), "{}", &src[at..]);
        assert_eq!(key_line("devtools = 1\n\"dev\" = []\n", 0, 22, "dev"), Some(13));
        assert_eq!(key_line("x = \"\"\"\ndev = 1\n\"\"\"\n", 0, 19, "dev"), None);
    }

    /// a CRLF file's added lines end in CRLF too
    #[test]
    fn a_crlf_file_keeps_its_line_endings() {
        let src = "members = [\r\n    \"x/*\",  # globbed\r\n]\r\n";
        let out = add(src, "members", &["\"a\""]).unwrap();
        assert_eq!(out, "members = [\r\n    \"x/*\",  # globbed\r\n    \"a\",\r\n]\r\n");
        assert!(!out.replace("\r\n", "").contains('\n'));
    }

    /// one line, empty, a trailing comma, a value that isn't an array
    #[test]
    fn one_line_arrays() {
        assert_eq!(add("m = []\n", "m", &["\"a\""]).unwrap(), "m = [\"a\"]\n");
        assert_eq!(add("m = [\"a\",]  # x\n", "m", &["\"b\""]).unwrap(), "m = [\"a\", \"b\"]  # x\n");
        assert_eq!(add("m = [ \"a\" ]\n", "m", &["\"b\""]).unwrap(), "m = [ \"a\", \"b\" ]\n");
        assert!(add("m = \"a\"\n", "m", &["\"b\""]).is_none());
        assert!(add("m = [\n  \"a\"]\n", "m", &["\"b\""]).is_none());
    }
}
