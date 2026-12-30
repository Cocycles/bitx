//! Fast import extraction for JS/TS/JSX/TSX/MDX and CSS-family files.
//! Hand-written lexer: skips comments, strings, template literals and regex-ish contexts well enough
//! for module specifiers, which are always plain string literals.

/// Module specifiers referenced by a JS/TS source file, in order of appearance (deduplicated).
pub fn scan_js(src: &str) -> Vec<String> {
    let b = src.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let push = |s: String, out: &mut Vec<String>| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    let mut i = 0;
    // whether the previous significant token allows `import`/`require` to start an expression here
    let mut prev_is_dot = false;
    while i < b.len() {
        let c = b[i];
        match c {
            // line comments, including `/// <reference types="x" />`, which Bit doesn't count as a dependency
            b'/' if b.get(i + 1) == Some(&b'/') => {
                i = memchr(b'\n', &b[i..]).map(|p| i + p).unwrap_or(b.len());
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = find(b, i + 2, b"*/").map(|p| p + 2).unwrap_or(b.len());
            }
            b'\'' | b'"' => {
                i = skip_string(b, i);
                prev_is_dot = false;
            }
            b'`' => {
                // imports inside `${ ... }` expressions count too
                let end = skip_template(b, i);
                for expr in template_exprs(&b[i..end]) {
                    for s in scan_js(&String::from_utf8_lossy(expr)) {
                        push(s, &mut out);
                    }
                }
                i = end;
                prev_is_dot = false;
            }
            b'.' => {
                prev_is_dot = true;
                i += 1;
            }
            c if is_ident_start(c) => {
                let start = i;
                while i < b.len() && is_ident_char(b[i]) {
                    i += 1;
                }
                // identifiers that are part of a longer word or member access don't count
                let word = &src[start..i];
                let standalone = !prev_is_dot && (start == 0 || !is_ident_char(b[start - 1]));
                prev_is_dot = false;
                if !standalone {
                    continue;
                }
                match word {
                    "import" => {
                        let j = skip_ws(b, i);
                        match b.get(j) {
                            // import('x')  /  import.meta
                            Some(b'(') => {
                                if let Some((s, _)) = string_at(b, skip_ws(b, j + 1)) {
                                    push(s, &mut out);
                                }
                            }
                            // import.meta.resolve('x')
                            Some(b'.') => {
                                let k = skip_ws(b, j + 1);
                                if src[k..].starts_with("meta") {
                                    let k = skip_ws(b, k + 4);
                                    if b.get(k) == Some(&b'.') {
                                        let k = skip_ws(b, k + 1);
                                        if src[k..].starts_with("resolve") {
                                            let k = skip_ws(b, k + 7);
                                            if b.get(k) == Some(&b'(') {
                                                if let Some((s, _)) = string_at(b, skip_ws(b, k + 1)) {
                                                    push(s, &mut out);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            // a word in JSX text (`<code>run bit import "<V k="id" />"</code>`), not a statement
                            _ if !starts_statement(src, start) => {}
                            // import 'x'
                            Some(b'\'') | Some(b'"') => {
                                if let Some((s, end)) = string_at(b, j) {
                                    push(s, &mut out);
                                    i = end;
                                }
                            }
                            // import x, {y} from 'x'  /  import type X from 'x'  /  import x = require('x')
                            _ => {
                                if let Some((s, end)) = from_clause(src, j) {
                                    push(s, &mut out);
                                    i = end;
                                }
                            }
                        }
                    }
                    "export" if starts_statement(src, start) => {
                        let j = skip_ws(b, i);
                        // export * from 'x' / export { a } from 'x' / export type { A } from 'x'
                        if matches!(b.get(j), Some(b'*') | Some(b'{')) || src[j..].starts_with("type ") {
                            if let Some((s, end)) = from_clause(src, j) {
                                push(s, &mut out);
                                i = end;
                            }
                        }
                    }
                    "require" => {
                        let mut j = skip_ws(b, i);
                        // require.resolve('x') references the module too
                        if src[j..].starts_with(".resolve") {
                            j = skip_ws(b, j + ".resolve".len());
                        }
                        if b.get(j) == Some(&b'(') {
                            if let Some((s, _)) = string_at(b, skip_ws(b, j + 1)) {
                                push(s, &mut out);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {
                if !c.is_ascii_whitespace() {
                    prev_is_dot = false;
                }
                i += 1;
            }
        }
    }
    out
}

/// The first merge conflict marker (`<<<<<<< ours`, `|||||||`, `=======`, `>>>>>>> theirs`, as git and `bit merge
/// --manual` write them: seven of the character at the start of a line, then a space or the line's end) in a JS/TS
/// source's code, as (1-based line, marker): legacy's parser fails on it (ParseErrors). Not one in a comment, a string
/// or a template literal (a test fixture holding a conflicted file). One pass over the lines first, so a file
/// without any (all but a conflicted one) isn't lexed.
pub fn conflict_marker(src: &str) -> Option<(usize, &'static str)> {
    fn marker(line: &[u8]) -> Option<&'static str> {
        let m = match line.first()? {
            b'<' => "<<<<<<<",
            b'|' => "|||||||",
            b'=' => "=======",
            b'>' => ">>>>>>>",
            _ => return None,
        };
        (line.starts_with(m.as_bytes()) && matches!(line.get(7), None | Some(b' ' | b'\t' | b'\r' | b'\n'))).then_some(m)
    }
    if !src.split('\n').any(|l| marker(l.as_bytes()).is_some()) {
        return None;
    }
    let b = src.as_bytes();
    let mut i = 0;
    let mut line = 1;
    // (the lexer jumps over comments, strings and templates: count the lines they hold)
    let mut counted = 0;
    while i < b.len() {
        line += b[counted..i].iter().filter(|c| **c == b'\n').count();
        counted = i;
        if i == 0 || b[i - 1] == b'\n' {
            if let Some(m) = marker(&b[i..]) {
                return Some((line, m));
            }
        }
        i = match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => memchr(b'\n', &b[i..]).map(|p| i + p).unwrap_or(b.len()),
            b'/' if b.get(i + 1) == Some(&b'*') => find(b, i + 2, b"*/").map(|p| p + 2).unwrap_or(b.len()),
            b'\'' | b'"' => skip_string(b, i),
            b'`' => skip_template(b, i),
            _ => i + 1,
        };
    }
    None
}

/// CSS / SCSS / Sass / Less: `@import 'x';`, `@use 'x'`, `@forward 'x'`.
pub fn scan_css(src: &str) -> Vec<String> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'*') => i = find(b, i + 2, b"*/").map(|p| p + 2).unwrap_or(b.len()),
            b'/' if b.get(i + 1) == Some(&b'/') => i = memchr(b'\n', &b[i..]).map(|p| i + p).unwrap_or(b.len()),
            b'\'' | b'"' => i = skip_string(b, i),
            b'@' => {
                let rest = &src[i + 1..];
                let kw = ["import", "use", "forward"].into_iter().find(|k| rest.starts_with(k));
                if let Some(k) = kw {
                    let mut j = skip_ws(b, i + 1 + k.len());
                    if src[j..].starts_with("url(") {
                        j = skip_ws(b, j + 4);
                    }
                    // comma-separated list: @import 'a', 'b';
                    loop {
                        let Some((s, end)) = string_at(b, j) else { break };
                        if !s.is_empty() && !out.contains(&s) {
                            out.push(s);
                        }
                        j = skip_ws(b, end);
                        if b.get(j) == Some(&b')') {
                            j = skip_ws(b, j + 1);
                        }
                        if b.get(j) == Some(&b',') {
                            j = skip_ws(b, j + 1);
                        } else {
                            break;
                        }
                    }
                    i = j;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// Whether a statement can start at `i`: first on its line, or after `;`, a brace or a comment. A static import or
/// export can't be anywhere else, so one that follows other words is text (the lexer doesn't track JSX).
fn starts_statement(src: &str, i: usize) -> bool {
    let line = src[..i].rfind(['\n', '\r']).map_or(0, |p| p + 1);
    let before = src[line..i].trim_start_matches('\u{feff}').trim();
    before.is_empty() || before.ends_with([';', '{', '}']) || before.ends_with("*/")
}

/// Scans forward from `j` to the `from '<spec>'` that ends an import/export clause.
/// Stops at `;` or a newline that can't continue the clause.
fn from_clause(src: &str, mut j: usize) -> Option<(String, usize)> {
    let b = src.as_bytes();
    let mut depth = 0i32;
    while j < b.len() {
        match b[j] {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            b';' if depth <= 0 => return None,
            b'\'' | b'"' => return None, // a string before `from` means this isn't a from-clause
            b'/' if b.get(j + 1) == Some(&b'/') => {
                j = memchr(b'\n', &b[j..]).map(|p| j + p).unwrap_or(b.len());
                continue;
            }
            b'/' if b.get(j + 1) == Some(&b'*') => {
                j = find(b, j + 2, b"*/").map(|p| p + 2).unwrap_or(b.len());
                continue;
            }
            b'=' if depth <= 0 => {
                // import x = require('y')
                let k = skip_ws(b, j + 1);
                if src[k..].starts_with("require") {
                    let k = skip_ws(b, k + 7);
                    if b.get(k) == Some(&b'(') {
                        return string_at(b, skip_ws(b, k + 1));
                    }
                }
                return None;
            }
            b'f' if depth <= 0 && src[j..].starts_with("from") && (j == 0 || !is_ident_char(b[j - 1])) => {
                let k = j + 4;
                if b.get(k).is_some_and(|c| is_ident_char(*c)) {
                    j += 1;
                    continue;
                }
                let k = skip_ws(b, k);
                return string_at(b, k);
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn string_at(b: &[u8], j: usize) -> Option<(String, usize)> {
    let q = *b.get(j)?;
    if q != b'\'' && q != b'"' {
        return None;
    }
    let end = skip_string(b, j);
    // an unclosed quote isn't a module specifier (an apostrophe in JSX text)
    if end < j + 2 || b.get(end - 1) != Some(&q) {
        return None;
    }
    let s = String::from_utf8_lossy(&b[j + 1..end.saturating_sub(1).max(j + 1)]).to_string();
    Some((s, end))
}

fn skip_string(b: &[u8], i: usize) -> usize {
    let q = b[i];
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            c if c == q => return j + 1,
            b'\n' => return j + 1, // unterminated; don't run away
            _ => j += 1,
        }
    }
    b.len()
}

fn skip_template(b: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'`' => return j + 1,
            b'$' if b.get(j + 1) == Some(&b'{') => {
                // skip a balanced `${ ... }`
                let mut depth = 1;
                j += 2;
                while j < b.len() && depth > 0 {
                    match b[j] {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        b'\'' | b'"' => {
                            j = skip_string(b, j);
                            continue;
                        }
                        b'`' => {
                            j = skip_template(b, j);
                            continue;
                        }
                        _ => {}
                    }
                    j += 1;
                }
            }
            _ => j += 1,
        }
    }
    b.len()
}

/// The `${ ... }` expression bodies of a template literal (given with its backticks).
fn template_exprs(t: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut j = 1;
    while j < t.len() {
        match t[j] {
            b'\\' => j += 2,
            b'$' if t.get(j + 1) == Some(&b'{') => {
                let start = j + 2;
                let mut depth = 1;
                let mut k = start;
                while k < t.len() && depth > 0 {
                    match t[k] {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        b'\'' | b'"' => {
                            k = skip_string(t, k);
                            continue;
                        }
                        b'`' => {
                            k = skip_template(t, k);
                            continue;
                        }
                        _ => {}
                    }
                    k += 1;
                }
                out.push(&t[start..k.saturating_sub(1).max(start)]);
                j = k;
            }
            _ => j += 1,
        }
    }
    out
}

fn skip_ws(b: &[u8], mut j: usize) -> usize {
    while j < b.len() && b[j].is_ascii_whitespace() {
        j += 1;
    }
    j
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c == b'$'
}
fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$'
}
fn memchr(c: u8, b: &[u8]) -> Option<usize> {
    b.iter().position(|x| *x == c)
}
fn find(b: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    if from >= b.len() {
        return None;
    }
    b[from..].windows(pat.len()).position(|w| w == pat).map(|p| p + from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_all_import_forms() {
        let src = r#"
import React from 'react';
import { a, b } from "./local";
import type { T } from '@acme/types';
import * as ns from '@acme/ns/sub/path';
import 'side-effect';
export { x } from './x';
export * from "./all";
export type { Y } from './y';
const lazy = () => import('./lazy');
const fs = require('fs');
const cfg = require.resolve('@babel/preset-env');
import x = require('legacy');
// import nope from 'commented';
/* require('also-commented') */
const s = "import fake from 'string'";
const t = `require('template') ${ require('in-template-expr') }`;
obj.require('member');
import.meta.url;
const app = import.meta.resolve('@acme/app');
/// <reference types="vite/client" />
"#;
        let got = scan_js(src);
        assert_eq!(
            got,
            vec![
                "react", "./local", "@acme/types", "@acme/ns/sub/path", "side-effect", "./x", "./all", "./y",
                "./lazy", "fs", "@babel/preset-env", "legacy", "in-template-expr", "@acme/app"
            ]
        );
    }

    #[test]
    fn multiline_imports() {
        let src = "import {\n  a,\n  b, // comment\n} from '@acme/ui';\nexport {\n c\n} from './c'";
        assert_eq!(scan_js(src), vec!["@acme/ui", "./c"]);
    }

    #[test]
    fn jsx_text_is_not_an_import() {
        let src = r#"import { V } from './parts';
const a = <code>bit import "<V k="scopeId" />{'/**"'}</code>;
const b = <p>then run acme import 'ui/button' or export * from 'nowhere'</p>;
const c = <p>
  import 'tis not closed
</p>;
"#;
        assert_eq!(scan_js(src), vec!["./parts"]);
    }

    #[test]
    fn imports_that_share_a_line() {
        let src = "\u{feff}import a from 'a';import 'b';/* c */ import c from 'c'\r\nif (x) {}export * from 'd'; declare module 'm' { import e from 'e' }";
        assert_eq!(scan_js(src), vec!["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn css_imports() {
        let src = "@import 'a.css';\n@use \"sass:math\";\n/* @import 'no'; */\n@import url('b.css'), 'c.css';";
        assert_eq!(scan_css(src), vec!["a.css", "sass:math", "b.css", "c.css"]);
    }
}
