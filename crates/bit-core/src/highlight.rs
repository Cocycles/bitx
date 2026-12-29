//! A small syntax highlighter for the code blocks of a language component's README (its overview page, rendered at
//! build time: no script runs it in the browser). One scanner, configured per language family: comments, strings,
//! numbers, keywords, literals, function calls, types, decorators / attributes / macros, and the keys of config
//! files. Its output is HTML-escaped text with `<span class="tok-*">` around the tokens; a language it doesn't know is
//! plain escaped text.

/// What a language's code looks like to the scanner.
struct Syntax {
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
    /// `"""` / `'''` strings (Python), and strings that span lines (backticks in JS, a shell's quotes)
    triple: bool,
    multiline_quotes: &'static [char],
    keywords: &'static [&'static str],
    literals: &'static [&'static str],
    /// a capitalized identifier is a type
    types_cap: bool,
    /// `@name` decorators / annotations
    at_meta: bool,
    /// Rust: raw strings, `'a` lifetimes vs `'c'` chars, `#[attr]`, `name!` macros
    rust: bool,
    /// `$VAR` / `${VAR}`
    shell_vars: bool,
    /// a config file: `[section]` headers and `key =` (TOML) / `key:` (YAML) at a line's start, `"key":` (JSON)
    config: Option<Config>,
}

#[derive(Clone, Copy, PartialEq)]
enum Config {
    Toml,
    Yaml,
    Json,
}

const PYTHON_KW: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "case", "class", "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "match", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];
const RUST_KW: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "static", "struct", "super", "trait", "type", "unsafe", "use", "where", "while",
];
const JAVA_KW: &[&str] = &[
    "abstract", "assert", "boolean", "break", "byte", "case", "catch", "char", "class", "const", "continue", "default", "do", "double", "else", "enum", "extends", "final", "finally", "float", "for", "if", "implements", "import", "instanceof", "int", "interface", "long", "native", "new", "package", "permits", "private", "protected", "public", "record", "return", "sealed", "short", "static", "strictfp", "super", "switch", "synchronized", "this", "throw", "throws", "transient", "try", "var", "void", "volatile", "while", "yield",
];
const KOTLIN_KW: &[&str] = &[
    "abstract", "annotation", "as", "break", "by", "catch", "class", "companion", "const", "constructor", "continue", "data", "do", "else", "enum", "finally", "for", "fun", "if", "import", "in", "init", "inner", "interface", "internal", "is", "lateinit", "object", "open", "operator", "out", "override", "package", "private", "protected", "public", "return", "sealed", "super", "suspend", "this", "throw", "try", "typealias", "val", "var", "vararg", "when", "where", "while",
];
const JS_KW: &[&str] = &[
    "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger", "default", "delete", "do", "else", "enum", "export", "extends", "finally", "for", "from", "function", "if", "implements", "import", "in", "instanceof", "interface", "let", "new", "of", "private", "protected", "public", "readonly", "return", "static", "super", "switch", "this", "throw", "try", "type", "typeof", "var", "void", "while", "with", "yield",
];
const SHELL_KW: &[&str] = &["case", "do", "done", "elif", "else", "esac", "exit", "export", "fi", "for", "function", "if", "in", "local", "readonly", "return", "select", "then", "unset", "until", "while"];

fn syntax(lang: &str) -> Option<Syntax> {
    let base = Syntax { line_comments: &[], block_comment: None, quotes: &['"', '\''], triple: false, multiline_quotes: &[], keywords: &[], literals: &[], types_cap: false, at_meta: false, rust: false, shell_vars: false, config: None };
    let c_like = Syntax { line_comments: &["//"], block_comment: Some(("/*", "*/")), types_cap: true, ..base };
    Some(match lang.to_ascii_lowercase().as_str() {
        "python" | "py" | "py3" | "python3" | "pyi" | "pycon" => Syntax { line_comments: &["#"], triple: true, keywords: PYTHON_KW, literals: &["True", "False", "None", "self", "cls"], types_cap: true, at_meta: true, ..base },
        "rust" | "rs" => Syntax { quotes: &['"'], keywords: RUST_KW, literals: &["true", "false", "self", "Self", "None", "Some", "Ok", "Err"], rust: true, multiline_quotes: &['"'], ..c_like },
        "java" => Syntax { keywords: JAVA_KW, literals: &["true", "false", "null"], at_meta: true, ..c_like },
        "kotlin" | "kt" | "kts" => Syntax { keywords: KOTLIN_KW, literals: &["true", "false", "null"], at_meta: true, ..c_like },
        "javascript" | "js" | "jsx" | "mjs" | "cjs" | "typescript" | "ts" | "tsx" => Syntax { quotes: &['"', '\'', '`'], multiline_quotes: &['`'], keywords: JS_KW, literals: &["true", "false", "null", "undefined"], at_meta: true, ..c_like },
        "sh" | "bash" | "shell" | "zsh" | "console" | "shell-session" | "shellsession" => Syntax { line_comments: &["#"], multiline_quotes: &['"', '\''], keywords: SHELL_KW, literals: &["true", "false"], shell_vars: true, ..base },
        "toml" | "ini" | "cfg" => Syntax { line_comments: &["#", ";"], literals: &["true", "false"], config: Some(Config::Toml), ..base },
        "yaml" | "yml" => Syntax { line_comments: &["#"], literals: &["true", "false", "null", "yes", "no", "on", "off"], config: Some(Config::Yaml), ..base },
        "json" | "jsonc" | "json5" => Syntax { line_comments: &["//"], block_comment: Some(("/*", "*/")), quotes: &['"'], literals: &["true", "false", "null"], config: Some(Config::Json), ..base },
        _ => return None,
    })
}

/// Whether the highlighter knows `lang` (a fence's info string's first word).
pub fn knows(lang: &str) -> bool {
    syntax(lang).is_some()
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `code` as highlighted HTML (escaped; tokens in `<span class="tok-*">`), or just escaped for a language it doesn't know.
pub fn highlight(lang: &str, code: &str) -> String {
    let Some(sx) = syntax(lang) else { return escape(code) };
    let mut out = String::with_capacity(code.len() * 2);
    let s = code;
    let mut i = 0;
    let span = |out: &mut String, class: &str, text: &str| {
        out.push_str("<span class=\"tok-");
        out.push_str(class);
        out.push_str("\">");
        out.push_str(&escape(text));
        out.push_str("</span>");
    };
    // the start of a line, past its indentation (config keys, TOML sections)
    let line_start = |i: usize| s[..i].rsplit('\n').next().is_none_or(|l| l.trim().is_empty() || (sx.config == Some(Config::Yaml) && l.trim() == "-"));
    let prev_char = |i: usize| s[..i].chars().next_back();
    while i < s.len() {
        let rest = &s[i..];
        let c = rest.chars().next().unwrap();
        // comments
        if let Some(lc) = sx.line_comments.iter().find(|lc| rest.starts_with(**lc)) {
            // (a shell's `#` only starts a comment after a space or at a line's start: `a#b` isn't one)
            let starts = !(sx.shell_vars && *lc == "#") || prev_char(i).is_none_or(|p| p.is_whitespace());
            if starts {
                let end = rest.find('\n').unwrap_or(rest.len());
                span(&mut out, "c", &rest[..end]);
                i += end;
                continue;
            }
        }
        if let Some((open, close)) = sx.block_comment {
            if rest.starts_with(open) {
                let end = rest[open.len()..].find(close).map(|e| e + open.len() + close.len()).unwrap_or(rest.len());
                span(&mut out, "c", &rest[..end]);
                i += end;
                continue;
            }
        }
        // TOML / INI sections
        if sx.config == Some(Config::Toml) && c == '[' && line_start(i) {
            let end = rest.find('\n').unwrap_or(rest.len());
            let header = rest[..end].trim_end();
            span(&mut out, "k", header);
            i += header.len();
            continue;
        }
        // Python's triple-quoted strings
        if sx.triple && (rest.starts_with("\"\"\"") || rest.starts_with("'''")) {
            let q = &rest[..3];
            let end = rest[3..].find(q).map(|e| e + 6).unwrap_or(rest.len());
            span(&mut out, "s", &rest[..end]);
            i += end;
            continue;
        }
        // Rust: raw strings, byte strings, chars and lifetimes, attributes, macros
        if sx.rust {
            if let Some(len) = rust_raw_string(rest) {
                span(&mut out, "s", &rest[..len]);
                i += len;
                continue;
            }
            if c == '\'' {
                if let Some(len) = rust_char(rest) {
                    span(&mut out, "s", &rest[..len]);
                    i += len;
                    continue;
                }
                // a lifetime: `'a`
                let len = 1 + rest[1..].find(|ch: char| !is_ident(ch)).unwrap_or(rest.len() - 1);
                span(&mut out, "m", &rest[..len]);
                i += len;
                continue;
            }
            if rest.starts_with("#[") || rest.starts_with("#![") {
                let end = rest.find(']').map(|e| e + 1).filter(|e| !rest[..*e].contains('\n')).unwrap_or(1);
                span(&mut out, "m", &rest[..end]);
                i += end;
                continue;
            }
        }
        // strings
        if sx.quotes.contains(&c) && !(c == '\'' && sx.rust) {
            let multiline = sx.multiline_quotes.contains(&c);
            let len = string_len(rest, c, multiline, !(sx.shell_vars && c == '\''));
            let text = &rest[..len];
            // JSON: a string followed by `:` is a key
            let key = sx.config == Some(Config::Json) && rest[len..].trim_start().starts_with(':');
            span(&mut out, if key { "p" } else { "s" }, text);
            i += len;
            continue;
        }
        // shell variables
        if sx.shell_vars && c == '$' {
            let after = &rest[1..];
            let len = if after.starts_with('{') {
                after.find('}').map(|e| e + 2).unwrap_or(1)
            } else if after.starts_with(|ch: char| ch.is_ascii_digit() || "@#?$!*-".contains(ch)) {
                // `$1`, `$@`, `$?`
                2
            } else if after.starts_with(is_ident_start) {
                1 + after.find(|ch: char| !is_ident(ch)).unwrap_or(after.len())
            } else {
                1
            };
            if len > 1 {
                span(&mut out, "l", &rest[..len]);
                i += len;
                continue;
            }
        }
        // decorators / annotations
        if sx.at_meta && c == '@' && rest[1..].starts_with(is_ident_start) {
            let len = 1 + rest[1..].find(|ch: char| !(is_ident(ch) || ch == '.')).unwrap_or(rest.len() - 1);
            span(&mut out, "m", &rest[..len]);
            i += len;
            continue;
        }
        // numbers (not inside an identifier)
        if c.is_ascii_digit() && !prev_char(i).is_some_and(is_ident) {
            let len = rest.find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '.')).unwrap_or(rest.len());
            // (`1..2`: a range, not a number `1..2`)
            let len = rest[..len].find("..").unwrap_or(len);
            span(&mut out, "n", &rest[..len]);
            i += len;
            continue;
        }
        // identifiers
        if is_ident_start(c) && !prev_char(i).is_some_and(is_ident) {
            let len = rest.find(|ch: char| !is_ident(ch)).unwrap_or(rest.len());
            let word = &rest[..len];
            let after = &rest[len..];
            // config keys: `key =` (TOML), `key:` (YAML), at a line's start
            let key = match sx.config {
                Some(Config::Toml) => line_start(i) && config_key_end(rest, '=').is_some(),
                Some(Config::Yaml) => line_start(i) && config_key_end(rest, ':').is_some(),
                _ => false,
            };
            if key {
                let end = config_key_end(rest, if sx.config == Some(Config::Toml) { '=' } else { ':' }).unwrap();
                span(&mut out, "p", rest[..end].trim_end());
                i += rest[..end].trim_end().len();
                continue;
            }
            let class = if sx.keywords.contains(&word) {
                Some("k")
            } else if sx.literals.contains(&word) {
                Some("l")
            } else if sx.rust && after.starts_with('!') && !after.starts_with("!=") {
                // a macro: `println!`
                span(&mut out, "m", &rest[..len + 1]);
                i += len + 1;
                continue;
            } else if after.starts_with('(') && sx.config.is_none() && !sx.shell_vars {
                Some("f")
            } else if sx.types_cap && word.starts_with(|ch: char| ch.is_ascii_uppercase()) && word.chars().any(|ch| ch.is_ascii_lowercase()) {
                Some("t")
            } else {
                None
            };
            match class {
                Some(cl) => span(&mut out, cl, word),
                None => out.push_str(&escape(word)),
            }
            i += len;
            continue;
        }
        out.push_str(&escape(&rest[..c.len_utf8()]));
        i += c.len_utf8();
    }
    out
}

/// The length of a string starting at `rest` (its opening quote `q`): to its closing quote - past escaped ones when
/// `escapes` - or the line's end unless `multiline`, or the code's end.
fn string_len(rest: &str, q: char, multiline: bool, escapes: bool) -> usize {
    let mut chars = rest.char_indices().skip(1);
    while let Some((j, ch)) = chars.next() {
        if escapes && ch == '\\' {
            chars.next();
            continue;
        }
        if ch == q {
            return j + ch.len_utf8();
        }
        if ch == '\n' && !multiline {
            return j;
        }
    }
    rest.len()
}

/// A Rust raw or byte string at the start of `rest` (`r"…"`, `r#"…"#`, `b"…"`, `br"…"`): its length.
fn rust_raw_string(rest: &str) -> Option<usize> {
    let body = rest.strip_prefix("br").or_else(|| rest.strip_prefix('r')).map(|b| (b, true)).or_else(|| rest.strip_prefix('b').map(|b| (b, false)))?;
    let (b, raw) = body;
    let prefix = rest.len() - b.len();
    if !raw {
        return b.starts_with('"').then(|| prefix + string_len(b, '"', true, true));
    }
    let hashes = b.chars().take_while(|ch| *ch == '#').count();
    let after = &b[hashes..];
    if !after.starts_with('"') {
        return None;
    }
    let close = format!("\"{}", "#".repeat(hashes));
    let end = after[1..].find(&close).map(|e| e + 1 + close.len()).unwrap_or(after.len());
    Some(prefix + hashes + end)
}

/// A Rust char literal at the start of `rest` (`'c'`, `'\n'`, `'\u{1F600}'`): its length; None for a lifetime.
fn rust_char(rest: &str) -> Option<usize> {
    let mut it = rest.char_indices().skip(1);
    let (_, first) = it.next()?;
    if first == '\\' {
        let end = rest[2..].find('\'')?;
        return (!rest[..2 + end].contains('\n')).then_some(2 + end + 1);
    }
    let (j, second) = it.next()?;
    (second == '\'').then_some(j + 1)
}

/// The end of a config key at the start of `rest`: the position of `sep` when what's before it is a key
/// (identifier characters, `-`, `.`), on the same line.
fn config_key_end(rest: &str, sep: char) -> Option<usize> {
    let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
    let at = line.find(sep)?;
    let key = line[..at].trim_end();
    (!key.is_empty() && key.chars().all(|ch| is_ident(ch) || ch == '-' || ch == '.')).then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(lang: &str, code: &str) -> Vec<(String, String)> {
        let html = highlight(lang, code);
        let mut out = Vec::new();
        let mut rest = html.as_str();
        while let Some(at) = rest.find("<span class=\"tok-") {
            let after = &rest[at + 17..];
            let q = after.find('"').unwrap();
            let class = after[..q].to_string();
            let body = &after[q + 2..];
            let end = body.find("</span>").unwrap();
            out.push((class, body[..end].to_string()));
            rest = &body[end..];
        }
        out
    }

    fn has(t: &[(String, String)], class: &str, text: &str) -> bool {
        t.iter().any(|(c, x)| c == class && x == text)
    }

    #[test]
    fn python_keywords_strings_comments_numbers_decorators_and_calls() {
        let t = toks("python", "@dataclass\ndef greet(name: str = 'x') -> None:\n    # hi\n    return f\"Hello {name}\" * 2\n\"\"\"doc\nstring\"\"\"\n");
        assert!(has(&t, "m", "@dataclass"), "{t:?}");
        assert!(has(&t, "k", "def") && has(&t, "k", "return"), "{t:?}");
        assert!(has(&t, "f", "greet"), "{t:?}");
        assert!(has(&t, "s", "&#39;x&#39;") && has(&t, "s", "&quot;Hello {name}&quot;"), "{t:?}");
        assert!(has(&t, "c", "# hi") && has(&t, "n", "2") && has(&t, "l", "None"), "{t:?}");
        assert!(has(&t, "s", "&quot;&quot;&quot;doc\nstring&quot;&quot;&quot;"), "{t:?}");
    }

    #[test]
    fn rust_lifetimes_chars_raw_strings_attributes_and_macros() {
        let t = toks("rust", "#[derive(Debug)]\nfn f<'a>(s: &'a str) -> char { println!(\"{}\", r#\"raw \"q\"\"#); let c = '\\n'; 'x' }\n// done\n/* block */ 1..2");
        assert!(has(&t, "m", "#[derive(Debug)]") && has(&t, "m", "println!"), "{t:?}");
        assert!(has(&t, "m", "&#39;a") && has(&t, "s", "&#39;\\n&#39;") && has(&t, "s", "&#39;x&#39;"), "{t:?}");
        assert!(has(&t, "s", "r#&quot;raw &quot;q&quot;&quot;#"), "{t:?}");
        assert!(has(&t, "k", "fn") && has(&t, "k", "let") && has(&t, "c", "// done") && has(&t, "c", "/* block */"), "{t:?}");
        assert!(has(&t, "n", "1") && has(&t, "n", "2"), "{t:?}");
    }

    #[test]
    fn java_and_kotlin_annotations_types_and_keywords() {
        let t = toks("java", "@Override\npublic String name() { return \"a\"; } // c");
        assert!(has(&t, "m", "@Override") && has(&t, "k", "public") && has(&t, "t", "String") && has(&t, "f", "name") && has(&t, "c", "// c"), "{t:?}");
        let k = toks("kotlin", "fun main() { val x = null }");
        assert!(has(&k, "k", "fun") && has(&k, "k", "val") && has(&k, "l", "null"), "{k:?}");
    }

    #[test]
    fn shell_comments_only_after_space_and_variables() {
        let t = toks("sh", "pip install a#b # note\necho \"$HOME\" ${X} $1");
        assert!(has(&t, "c", "# note") && !t.iter().any(|(_, x)| x.contains("#b")), "{t:?}");
        assert!(has(&t, "l", "${X}") && has(&t, "l", "$1"), "{t:?}");
    }

    #[test]
    fn config_keys_sections_and_json_keys() {
        let t = toks("toml", "[project]\nname = \"x\"\nok = true # c");
        assert!(has(&t, "k", "[project]") && has(&t, "p", "name") && has(&t, "s", "&quot;x&quot;") && has(&t, "l", "true") && has(&t, "c", "# c"), "{t:?}");
        let y = toks("yaml", "on:\n  - name: build\n    run: x");
        assert!(has(&y, "p", "on") && has(&y, "p", "name") && has(&y, "p", "run"), "{y:?}");
        let j = toks("json", "{\"a\": \"b\", \"n\": 1}");
        assert!(has(&j, "p", "&quot;a&quot;") && has(&j, "s", "&quot;b&quot;") && has(&j, "n", "1"), "{j:?}");
    }

    #[test]
    fn unknown_languages_and_markup_are_escaped_text() {
        assert_eq!(highlight("brainfuck", "<b>&</b>"), "&lt;b&gt;&amp;&lt;/b&gt;");
        assert_eq!(highlight("", "x"), "x");
        // a highlighted language escapes inside its tokens too
        assert!(!highlight("python", "x = '<script>'").contains("<script>"));
        // unterminated constructs end at the code's end, never panic
        for code in ["'", "\"", "r#\"", "/*", "'\\", "$", "${", "#[", "@", "\"\"\"", "é'"] {
            for lang in ["python", "rust", "java", "sh", "toml", "yaml", "json", "ts"] {
                let _ = highlight(lang, code);
            }
        }
    }

    #[test]
    fn multibyte_text_survives() {
        let html = highlight("python", "s = 'héllo — ✓'  # ✓ done\nπ = 3.14");
        assert!(html.contains("héllo — ✓") && html.contains("# ✓ done") && html.contains("π"), "{html}");
    }
}
