//! JSON with comments and trailing commas (what `comment-json` accepts for .bitmap / workspace.jsonc).

use anyhow::{Context, Result};
use serde_json::Value;

pub fn parse(src: &str) -> Result<Value> {
    serde_json::from_str(&strip(src)).context("parsing jsonc")
}

/// Removes `//` and `/* */` comments and trailing commas, leaving strings intact.
pub fn strip(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i = (i + 1).min(b.len());
                out.extend_from_slice(&b[start..i]);
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b',' => {
                // drop a comma followed only by whitespace/comments and a closing bracket
                let mut j = i + 1;
                loop {
                    while j < b.len() && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if b.get(j) == Some(&b'/') && b.get(j + 1) == Some(&b'/') {
                        while j < b.len() && b[j] != b'\n' {
                            j += 1;
                        }
                    } else if b.get(j) == Some(&b'/') && b.get(j + 1) == Some(&b'*') {
                        j += 2;
                        while j + 1 < b.len() && !(b[j] == b'*' && b[j + 1] == b'/') {
                            j += 1;
                        }
                        j += 2;
                    } else {
                        break;
                    }
                }
                if !matches!(b.get(j), Some(b'}') | Some(b']')) {
                    out.push(b',');
                }
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// `src` laid out as Prettier and oxfmt lay out a `.jsonc` file with their default options, comments and line
/// breaks kept: a trailing comma after the last member of a multi-line object or array, `, ` and `: ` between inline
/// values, a space between a block comment and what follows it on its line, and a block comment's `*` lines aligned
/// under its opening `/*`. For the workspace.jsonc init writes into an existing repository, whose own format check
/// (`prettier --check .`, `oxfmt --check .`, often in its test script) would otherwise fail on it.
pub fn formatter_style(src: &str) -> String {
    #[derive(PartialEq)]
    enum Last {
        Open,
        Value,
        Comma,
        Comment,
    }
    let b = src.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len() + 64);
    let mut last = Last::Open;
    // where in `out` the last value ended (a trailing comma goes there)
    let mut value_end = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i = (i + 1).min(b.len());
                out.extend_from_slice(&b[start..i]);
                last = Last::Value;
                value_end = out.len();
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                let start = i;
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                out.extend_from_slice(&b[start..i]);
                last = Last::Comment;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let start = i;
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(b.len());
                // its `*` lines one column right of the `/` that opens it
                let column = out.iter().rev().take_while(|&&c| c != b'\n').count();
                let text = String::from_utf8_lossy(&b[start..i]);
                let mut lines = text.split('\n');
                let first = lines.next().unwrap_or_default().to_string();
                let rest: Vec<&str> = lines.collect();
                let aligned = if rest.iter().all(|l| l.trim_start().starts_with('*')) {
                    rest.iter().map(|l| format!("{}{}", " ".repeat(column + 1), l.trim_start())).collect::<Vec<_>>()
                } else {
                    rest.iter().map(|l| l.to_string()).collect()
                };
                out.extend_from_slice(first.as_bytes());
                for l in aligned {
                    out.push(b'\n');
                    out.extend_from_slice(l.as_bytes());
                }
                if b.get(i).is_some_and(|c| !c.is_ascii_whitespace()) {
                    out.push(b' ');
                }
                last = Last::Comment;
            }
            c @ (b'}' | b']') => {
                // a closer on its own line: a comma after the last value before it
                let own_line = out.iter().rev().take_while(|&&c| c != b'\n').all(|c| c.is_ascii_whitespace())
                    && out.iter().any(|&c| c == b'\n');
                if own_line && last == Last::Value {
                    out.insert(value_end, b',');
                }
                out.push(c);
                i += 1;
                last = Last::Value;
                value_end = out.len();
            }
            c @ (b'{' | b'[') => {
                out.push(c);
                i += 1;
                last = Last::Open;
            }
            c @ (b',' | b':') => {
                out.push(c);
                i += 1;
                if b.get(i).is_some_and(|n| !n.is_ascii_whitespace()) {
                    out.push(b' ');
                }
                if c == b',' {
                    last = Last::Comma;
                }
            }
            c => {
                out.push(c);
                i += 1;
                // the end of a number, true, false or null
                if !c.is_ascii_whitespace() {
                    last = Last::Value;
                    value_end = out.len();
                }
            }
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// `src` with the string at `path` set to `value`: an existing value replaced, a missing key (and the objects
/// leading to it) added after the object's last member. Everything else - comments, order, formatting -
/// stays as written.
pub fn set_string(src: &str, path: &[&str], value: &str) -> Result<String> {
    set_value(src, path, &Value::String(value.to_string()))
}

/// `set_string` for any JSON value (written compact)
pub fn set_value(src: &str, path: &[&str], value: &Value) -> Result<String> {
    // a UTF-8 byte order mark before the object (a file some editors save so; Node reads it): kept as it is
    if let Some(rest) = src.strip_prefix('\u{feff}') {
        return Ok(format!("\u{feff}{}", set_value(rest, path, value)?));
    }
    let b = src.as_bytes();
    let mut obj = skip_trivia(b, 0);
    anyhow::ensure!(b.get(obj) == Some(&b'{'), "not a JSON object");
    for (depth, key) in path.iter().enumerate() {
        let last = depth == path.len() - 1;
        // `#<n>`: an array's existing element n
        if let Some(n) = key.strip_prefix('#').and_then(|n| n.parse::<usize>().ok()) {
            anyhow::ensure!(b.get(obj) == Some(&b'['), "{} isn't an array", path[..depth].join("."));
            let (s, e) = *array_elements(b, obj)?.get(n).ok_or_else(|| anyhow::anyhow!("{} has no element {n}", path[..depth].join(".")))?;
            if last {
                return Ok(format!("{}{}{}", &src[..s], serde_json::to_string(value)?, &src[e..]));
            }
            obj = s;
            continue;
        }
        anyhow::ensure!(b.get(obj) == Some(&b'{'), "{} isn't an object", path[..depth].join("."));
        let (members, close) = object_members(b, obj)?;
        match members.iter().find(|m| m.key == *key) {
            Some(m) if last => {
                return Ok(format!("{}{}{}", &src[..m.value.0], serde_json::to_string(value)?, &src[m.value.1..]));
            }
            Some(m) if b[m.value.0] == b'{' || (b[m.value.0] == b'[' && path[depth + 1].starts_with('#')) => obj = m.value.0,
            Some(_) => anyhow::bail!("{} isn't an object", path[..=depth].join(".")),
            None => {
                // indentation: an existing member's, else the object's own plus two spaces
                let indent = members.first().map(|m| line_indent(src, m.key_start)).unwrap_or_else(|| format!("{}  ", line_indent(src, obj)));
                let mut v = serde_json::to_string(value)?;
                for (i, k) in path[depth + 1..].iter().enumerate().rev() {
                    let inner = format!("{indent}{}", "  ".repeat(i + 1));
                    let outer = format!("{indent}{}", "  ".repeat(i));
                    v = format!("{{\n{inner}{}: {v}\n{outer}}}", serde_json::to_string(k)?);
                }
                let entry = format!("{}: {v}", serde_json::to_string(key)?);
                return Ok(match members.last() {
                    // on a new line after the last member, past its comma and a comment ending its line
                    Some(m) => {
                        let after = m.comma.map_or(m.value.1, |c| c + 1);
                        let line_end = src[after..].find('\n').map(|n| after + n).filter(|&e| {
                            let rest = src[after..e].trim();
                            rest.is_empty() || rest.starts_with("//")
                        });
                        let at = line_end.unwrap_or(after);
                        let (comma, trailing) = if m.comma.is_some() { ("", ",") } else { (",", "") };
                        format!("{}{comma}{}\n{indent}{entry}{trailing}{}", &src[..m.value.1], &src[m.value.1..at], &src[at..])
                    }
                    None => {
                        let close_indent = line_indent(src, obj);
                        format!("{}{{\n{indent}{entry}\n{close_indent}}}{}", &src[..obj], &src[close + 1..])
                    }
                });
            }
        }
    }
    anyhow::bail!("empty path")
}

/// `set_value` with the value written pretty, indented like the member it replaces (or the member's line).
pub fn set_value_pretty(src: &str, path: &[&str], value: &Value) -> Result<String> {
    // a UTF-8 byte order mark before the object (a file some editors save so; Node reads it): kept as it is
    if let Some(rest) = src.strip_prefix('\u{feff}') {
        return Ok(format!("\u{feff}{}", set_value_pretty(rest, path, value)?));
    }
    const MARK: &str = "\u{1}bitx-pretty\u{1}";
    let out = set_value(src, path, &Value::String(MARK.into()))?;
    let marked = serde_json::to_string(MARK)?;
    let at = out.find(&marked).ok_or_else(|| anyhow::anyhow!("placeholder lost"))?;
    let indent = line_indent(&out, at);
    let pretty = serde_json::to_string_pretty(value)?.replace('\n', &format!("\n{indent}"));
    Ok(format!("{}{pretty}{}", &out[..at], &out[at + marked.len()..]))
}

/// `src` without the member at `path` (and its comma; a last member takes the previous one's comma), the
/// rest as written; whether it was there.
pub fn remove_key(src: &str, path: &[&str]) -> Result<(String, bool)> {
    let b = src.as_bytes();
    let mut obj = skip_trivia(b, 0);
    anyhow::ensure!(b.get(obj) == Some(&b'{'), "not a JSON object");
    for (depth, key) in path.iter().enumerate() {
        let (members, _) = object_members(b, obj)?;
        let Some(idx) = members.iter().position(|m| m.key == *key) else { return Ok((src.to_string(), false)) };
        let m = &members[idx];
        if depth < path.len() - 1 {
            if b[m.value.0] != b'{' {
                return Ok((src.to_string(), false));
            }
            obj = m.value.0;
            continue;
        }
        // from the start of its line when the key opens it
        let line_start = src[..m.key_start].rfind('\n').map(|n| n + 1).unwrap_or(0);
        let start = if src[line_start..m.key_start].trim().is_empty() { line_start } else { m.key_start };
        let (start, end) = match m.comma {
            Some(c) => {
                let after = c + 1;
                let eol = src[after..].find('\n').map(|n| after + n + 1).unwrap_or(src.len());
                (start, if src[after..eol].trim().is_empty() { eol } else { after })
            }
            None => match idx.checked_sub(1).and_then(|p| members[p].comma) {
                Some(prev_comma) => (prev_comma, m.value.1),
                None => (start, m.value.1),
            },
        };
        let mut out = src.to_string();
        out.replace_range(start..end, "");
        return Ok((out, true));
    }
    anyhow::bail!("empty path")
}

/// `src` with the root object's keys `old` and `old@<version>` renamed to `new` (`new@<version>`),
/// everything else as written; whether anything was renamed.
pub fn rename_root_key(src: &str, old: &str, new: &str) -> Result<(String, bool)> {
    let b = src.as_bytes();
    let obj = skip_trivia(b, 0);
    anyhow::ensure!(b.get(obj) == Some(&b'{'), "not a JSON object");
    let (members, _) = object_members(b, obj)?;
    let mut out = src.to_string();
    let mut changed = false;
    // from the end, so earlier offsets stay valid
    for m in members.iter().rev() {
        let renamed = if m.key == old {
            Some(new.to_string())
        } else {
            m.key.strip_prefix(&format!("{old}@")).map(|v| format!("{new}@{v}"))
        };
        if let Some(k) = renamed {
            let end = value_end(b, m.key_start)?;
            out.replace_range(m.key_start..end, &serde_json::to_string(&k)?);
            changed = true;
        }
    }
    Ok((out, changed))
}

struct Member {
    key: String,
    key_start: usize,
    value: (usize, usize),
    comma: Option<usize>,
}

/// The members of the object starting at `open` (its `{`), and the index of its `}`.
fn object_members(b: &[u8], open: usize) -> Result<(Vec<Member>, usize)> {
    let mut out = Vec::new();
    let mut i = skip_trivia(b, open + 1);
    loop {
        match b.get(i) {
            Some(b'}') => return Ok((out, i)),
            Some(b'"') => {
                let key_start = i;
                let key_end = value_end(b, i)?;
                let key: String = serde_json::from_slice(&b[key_start..key_end])?;
                i = skip_trivia(b, key_end);
                anyhow::ensure!(b.get(i) == Some(&b':'), "expected ':' at byte {i}");
                let vs = skip_trivia(b, i + 1);
                let ve = value_end(b, vs)?;
                i = skip_trivia(b, ve);
                let comma = (b.get(i) == Some(&b',')).then_some(i);
                if comma.is_some() {
                    i = skip_trivia(b, i + 1);
                }
                out.push(Member { key, key_start, value: (vs, ve), comma });
            }
            _ => anyhow::bail!("unexpected input at byte {i}"),
        }
    }
}

/// The elements (start, end) of the array starting at `open` (its `[`).
fn array_elements(b: &[u8], open: usize) -> Result<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    let mut i = skip_trivia(b, open + 1);
    while b.get(i) != Some(&b']') {
        anyhow::ensure!(i < b.len(), "unterminated array");
        let e = value_end(b, i)?;
        out.push((i, e));
        i = skip_trivia(b, e);
        if b.get(i) == Some(&b',') {
            i = skip_trivia(b, i + 1);
        }
    }
    Ok(out)
}

/// The end (exclusive) of the value starting at `i`.
fn value_end(b: &[u8], i: usize) -> Result<usize> {
    match b.get(i) {
        Some(b'"') => {
            let mut j = i + 1;
            while j < b.len() && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            anyhow::ensure!(j < b.len(), "unterminated string");
            Ok(j + 1)
        }
        Some(b'{') | Some(b'[') => {
            let mut depth = 0usize;
            let mut j = i;
            while j < b.len() {
                match b[j] {
                    b'"' => j = value_end(b, j)? - 1,
                    b'/' if matches!(b.get(j + 1), Some(b'/') | Some(b'*')) => j = skip_trivia(b, j) - 1,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(j + 1);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            anyhow::bail!("unterminated object")
        }
        Some(_) => Ok(i + b[i..].iter().position(|c| matches!(c, b',' | b'}' | b']') || c.is_ascii_whitespace() || *c == b'/').unwrap_or(b.len() - i)),
        None => anyhow::bail!("unexpected end"),
    }
}

/// Past whitespace and comments.
fn skip_trivia(b: &[u8], mut i: usize) -> usize {
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b.get(i) == Some(&b'/') && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b.get(i) == Some(&b'/') && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else {
            return i;
        }
    }
}

/// The whitespace a line starts with (the line holding byte `i`).
fn line_indent(src: &str, i: usize) -> String {
    let start = src[..i].rfind('\n').map_or(0, |n| n + 1);
    src[start..].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_byte_order_mark_is_kept() {
        let out = super::set_value("\u{feff}{\"name\": \"a\"}", &["version"], &serde_json::json!("1.0.1")).unwrap();
        assert!(out.starts_with('\u{feff}') && out.contains("\"version\""), "{out}");
    }


    #[test]
    fn set_value_pretty_indents() {
        let src = "{\n  \"a\": {\n    \"deps\": {}\n  }\n}\n";
        let v = serde_json::json!({ "x": "1", "y": "2" });
        let out = super::set_value_pretty(src, &["a", "deps"], &v).unwrap();
        assert_eq!(out, "{\n  \"a\": {\n    \"deps\": {\n      \"x\": \"1\",\n      \"y\": \"2\"\n    }\n  }\n}\n");
    }

    #[test]
    fn set_value_in_an_array_element() {
        let src = "{\n  \"policy\": {\n    // peers\n    \"peers\": [\n      { \"name\": \"a\", \"version\": \"1.0.0\" },\n      { \"name\": \"b\", \"version\": \"2.0.0\" }\n    ]\n  }\n}\n";
        let out = super::set_string(src, &["policy", "peers", "#1", "version"], "3.0.0").unwrap();
        assert_eq!(out, src.replace("\"2.0.0\"", "\"3.0.0\""));
        assert!(super::set_string(src, &["policy", "peers", "#2", "version"], "x").is_err());
    }

    #[test]
    fn remove_key_keeps_the_rest() {
        let src = "{\n  // c\n  \"a\": {\n    \"x\": \"1\",\n    \"y\": \"2\"\n  }\n}\n";
        let (out, removed) = super::remove_key(src, &["a", "x"]).unwrap();
        assert!(removed);
        assert_eq!(out, "{\n  // c\n  \"a\": {\n    \"y\": \"2\"\n  }\n}\n");
        let (out, _) = super::remove_key(src, &["a", "y"]).unwrap();
        assert_eq!(out, "{\n  // c\n  \"a\": {\n    \"x\": \"1\"\n  }\n}\n");
        assert!(!super::remove_key(src, &["a", "z"]).unwrap().1);
        super::parse(&out).unwrap();
    }
    #[test]
    fn rename_root_key_keeps_everything_else() {
        let src = "{\n  // envs\n  \"a.b/env@1.0.0\": {},\n  \"x\": 1\n}";
        let (out, changed) = super::rename_root_key(src, "a.b/env", "a.b/new-env").unwrap();
        assert!(changed);
        assert_eq!(out, "{\n  // envs\n  \"a.b/new-env@1.0.0\": {},\n  \"x\": 1\n}");
        assert!(!super::rename_root_key(src, "nope", "x").unwrap().1);
    }

    #[test]
    fn set_string_keeps_everything_else() {
        let src = "/* ws */\n{\n  // the resolver\n  \"a/b\": {\n    \"policy\": {\n      \"dependencies\": {\n        \"x\": \"^1.0.0\" // pinned\n      }\n    }\n  }\n}\n";
        // a new key after the last member, its comment kept
        let out = super::set_string(src, &["a/b", "policy", "dependencies", "y"], "^2.0.0").unwrap();
        assert_eq!(out, "/* ws */\n{\n  // the resolver\n  \"a/b\": {\n    \"policy\": {\n      \"dependencies\": {\n        \"x\": \"^1.0.0\", // pinned\n        \"y\": \"^2.0.0\"\n      }\n    }\n  }\n}\n");
        // an existing key replaced in place
        let out = super::set_string(src, &["a/b", "policy", "dependencies", "x"], "^1.2.0").unwrap();
        assert!(out.contains("\"x\": \"^1.2.0\" // pinned"));
        // missing objects created
        let out = super::set_string(src, &["a/b", "policy", "peerDependencies", "r"], "^19").unwrap();
        assert_eq!(super::parse(&out).unwrap()["a/b"]["policy"]["peerDependencies"]["r"], "^19");
        assert_eq!(super::parse(&out).unwrap()["a/b"]["policy"]["dependencies"]["x"], "^1.0.0");
        // trailing comma, empty object
        let out = super::set_string("{\"d\": {\"x\": \"1\",\n}}", &["d", "y"], "2").unwrap();
        assert_eq!(super::parse(&out).unwrap()["d"]["y"], "2");
        let out = super::set_string("{\n  \"d\": {}\n}", &["d", "y"], "2").unwrap();
        assert_eq!(out, "{\n  \"d\": {\n    \"y\": \"2\"\n  }\n}");
    }

    #[test]
    fn strips_comments_and_trailing_commas() {
        let v = super::parse("/* a */ {\n // b\n \"x\": \"// not a comment\", \"y\": [1,2,],\n}").unwrap();
        assert_eq!(v["x"], "// not a comment");
        assert_eq!(v["y"].as_array().unwrap().len(), 2);
    }

    /// Prettier's and oxfmt's default `.jsonc` layout (their output for this input, checked with prettier 3.10 and
    /// oxfmt 0.83): trailing commas on multi-line objects and arrays (not inline ones, not after a comment), `, `
    /// between inline values, a space after a block comment, its `*` lines aligned; strings and comments untouched.
    #[test]
    fn formatter_style_lays_out_as_prettier_and_oxfmt() {
        let src = "/**\n * top\n **/{\n  \"a\": {\n    \"x\": [\"p\",\"q\"],\n    \"s\": \"a,b:{c}]\",\n    \"n\": 1\n  },\n  /**\n  * misaligned\n  **/\n  \"envs\": [\n    // \"commented\",\n    // \"out\"\n  ],\n  \"e\": {},\n  \"t\": true\n}\n";
        let want = "/**\n * top\n **/ {\n  \"a\": {\n    \"x\": [\"p\", \"q\"],\n    \"s\": \"a,b:{c}]\",\n    \"n\": 1,\n  },\n  /**\n   * misaligned\n   **/\n  \"envs\": [\n    // \"commented\",\n    // \"out\"\n  ],\n  \"e\": {},\n  \"t\": true,\n}\n";
        let out = super::formatter_style(src);
        assert_eq!(out, want);
        // stable, and the same data
        assert_eq!(super::formatter_style(&out), out);
        assert_eq!(super::parse(&out).unwrap(), super::parse(src).unwrap());
    }
}
