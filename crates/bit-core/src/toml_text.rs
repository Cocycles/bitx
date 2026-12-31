//! Editing a TOML file as text, where bitx adds to a file its author wrote (today a workspace root's `members`, by
//! `import_native::register_members`): what's added goes in place, the rest of the file - its comments, order, layout
//! and line endings - stays as written. Strings (basic, literal, multi-line) and comments are read as TOML reads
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

/// The array body `src[from..to]` (between its brackets) as TOML reads it - strings of every kind, multi-line too, and
/// comments: (where its last item's code ends, the indentation of the last line an item starts on).
fn array_body(src: &str, from: usize, to: usize) -> (Option<usize>, Option<String>) {
    let b = src.as_bytes();
    let (mut i, mut depth, mut last, mut indent) = (from, 0usize, None, None);
    let mut line_start = from;
    // (an item on the opening bracket's line starts no line of items)
    let mut first_on_line = false;
    while i < to {
        match b[i] {
            b'\n' => {
                i += 1;
                line_start = i;
                first_on_line = true;
                continue;
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
                continue;
            }
            b'#' => {
                while i < to && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        if first_on_line && depth == 0 {
            indent = Some(src[line_start..i].to_string());
        }
        first_on_line = false;
        match b[i] {
            b'"' | b'\'' => {
                // (a multi-line string's lines are the string's: no item starts on them)
                i = string_end(b, i).min(to);
                last = Some(i);
                continue;
            }
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
        last = Some(i);
    }
    (last, indent)
}

/// `src` with `items` (TOML values, written as given) appended to the array at `open..=close` ([`array_span`]): on its
/// line when it's on one (`["a", "b"]`; `[ ]` becomes `["a"]`), or when its closing bracket follows its last item
/// (`  "a"]`); else each on its own line before the closing bracket's, indented as the items are, the last item given
/// its comma before any comment on its line, in that line's ending. None where there's no such place (a comment
/// between the last item and a closing bracket on its line).
pub fn append_to_array(src: &str, open: usize, close: usize, items: &[String]) -> Option<String> {
    let (last, indent) = array_body(src, open + 1, close);
    let joined = items.join(", ");
    let Some(last) = last else {
        // empty: one line - its brackets around the items; several - the items on lines of their own
        if !src[open + 1..close].contains('\n') {
            return Some(format!("{}{joined}{}", &src[..open + 1], &src[close..]));
        }
        let line_start = src[..close].rfind('\n').map(|i| i + 1)?;
        let nl = if src[..line_start].ends_with("\r\n") { "\r\n" } else { "\n" };
        let key_indent: String = src[src[..open].rfind('\n').map(|i| i + 1).unwrap_or(0)..].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let added: String = items.iter().map(|x| format!("{key_indent}    {x},{nl}")).collect();
        return Some(format!("{}{added}{}", &src[..line_start], &src[line_start..]));
    };
    let comma = src[..last].ends_with(',');
    let line_start = src[..close].rfind('\n').map(|i| i + 1).unwrap_or(0);
    // the closing bracket on the last item's line, or the array on one line: the items before it, after the last one
    if line_start <= last {
        if src[last..close].contains('#') {
            return None;
        }
        let sep = if comma { " " } else { ", " };
        return Some(format!("{}{sep}{joined}{}", &src[..last], &src[last..]));
    }
    if !src[line_start..close].trim().is_empty() {
        return None;
    }
    let nl = if src[..line_start].ends_with("\r\n") { "\r\n" } else { "\n" };
    let indent = indent.unwrap_or_else(|| {
        let key_indent: String = src[src[..open].rfind('\n').map(|i| i + 1).unwrap_or(0)..].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        format!("{key_indent}    ")
    });
    let added: String = items.iter().map(|x| format!("{indent}{x},{nl}")).collect();
    let head = if comma { src[..last].to_string() } else { format!("{},", &src[..last]) };
    Some(format!("{head}{}{added}{}", &src[last..line_start], &src[line_start..]))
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
        assert_eq!(add("m = [ ]\n", "m", &["\"a\""]).unwrap(), "m = [\"a\"]\n");
    }

    /// the closing bracket on the last item's line: the items go before it
    #[test]
    fn a_closing_bracket_on_the_last_items_line() {
        assert_eq!(add("m = [\n  \"a\"]\n", "m", &["\"b\""]).unwrap(), "m = [\n  \"a\", \"b\"]\n");
        assert_eq!(add("m = [\n  \"a\",]  # x\n", "m", &["\"b\""]).unwrap(), "m = [\n  \"a\", \"b\"]  # x\n");
    }

    /// added items are indented as the items are, the `[` on the key line with the first item, or none yet
    #[test]
    fn added_items_are_indented_as_the_items_are() {
        let src = "m = [\"a\",\n     \"b\",\n]\n";
        assert_eq!(add(src, "m", &["\"c\""]).unwrap(), "m = [\"a\",\n     \"b\",\n     \"c\",\n]\n");
        let src = "  m = [\n  ]\n";
        assert_eq!(add(src, "m", &["\"c\""]).unwrap(), "  m = [\n      \"c\",\n  ]\n");
    }

    /// a multi-line string among the items: its lines are the string's - no comment, item or indentation in them
    #[test]
    fn a_multi_line_string_is_one_item() {
        let src = "m = [\n    \"a\",\n    { x = \"\"\"\nfoo # bar\"\"\" }\n]\n";
        assert_eq!(add(src, "m", &["\"b\""]).unwrap(), "m = [\n    \"a\",\n    { x = \"\"\"\nfoo # bar\"\"\" },\n    \"b\",\n]\n");
        let src = "m = [\n  '''\nx'''\n]\n";
        assert_eq!(add(src, "m", &["\"b\""]).unwrap(), "m = [\n  '''\nx''',\n  \"b\",\n]\n");
    }

    /// a file of mixed line endings: added lines take the ending of the line they follow
    #[test]
    fn mixed_line_endings_follow_the_line_before() {
        let src = "a = 1\r\nm = [\n    \"x\",\n]\r\n";
        assert_eq!(add(src, "m", &["\"b\""]).unwrap(), "a = 1\r\nm = [\n    \"x\",\n    \"b\",\n]\r\n");
    }
}
