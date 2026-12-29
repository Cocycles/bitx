//! A Java module's public API, read from its sources (`src/main/java`): its public types - classes, interfaces,
//! enums, records, annotation types, and their public or protected nested types - with their public and protected
//! constructors, methods and fields. Method bodies and initializers are skipped, not parsed. Signatures are rendered
//! in the form bitx compares (`name(p: T, ...rest: T): R`); overloads are told apart by their parameter types
//! (`fmt~int,String`), so a parameter type changed is the old overload removed - breaking, as it is for Java's
//! callers. An interface is implemented by consumers: its abstract methods are required, its default and static
//! ones optional (`name?(…)`).

use std::path::Path;

use crate::api::{ApiItem, ApiMember, ApiParam, ApiReference};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    Ident(String),
    Sym(char),
    /// `...`
    Ellipsis,
    /// a literal (string, char, number): skipped content
    Lit,
    /// a line break (Kotlin only: its statements end there)
    Newline,
}

/// `newlines`: line breaks as tokens (Kotlin's statements end at them)
pub(crate) fn tokenize_with(src: &str, newlines: bool) -> Vec<Tok> {
    lex(src, newlines).0
}

/// What the API reference reads beside the tokens: each token's line, and the Javadoc before a token (by its index).
#[derive(Default)]
struct Meta {
    lines: Vec<u32>,
    docs: std::collections::HashMap<usize, String>,
}

impl Meta {
    fn line(&self, tok: usize) -> Option<u32> {
        self.lines.get(tok).copied()
    }
    fn doc(&self, tok: usize) -> Option<String> {
        self.docs.get(&tok).cloned()
    }
}

/// A Javadoc's text: the `/**`, `*/` and each line's leading `*` dropped.
fn javadoc_text(body: &str) -> Option<String> {
    let lines: Vec<&str> = body.lines().map(|l| l.trim()).map(|l| l.strip_prefix('*').map(|x| x.strip_prefix(' ').unwrap_or(x)).unwrap_or(l)).collect();
    let text = lines.join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn lex(src: &str, newlines: bool) -> (Vec<Tok>, Meta) {
    let b: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut meta = Meta::default();
    let mut line: u32 = 1;
    let mut counted = 0;
    let mut pending: Option<String> = None;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let (at, had) = (i, out.len());
        // a Javadoc (`/** … */`, not `/**/`): the next token's
        if c == '/' && b.get(i + 1) == Some(&'*') && b.get(i + 2) == Some(&'*') && b.get(i + 3) != Some(&'/') {
            let mut j = i + 3;
            while j + 1 < b.len() && !(b[j] == '*' && b[j + 1] == '/') {
                j += 1;
            }
            pending = javadoc_text(&b[i + 3..j.min(b.len())].iter().collect::<String>());
        }
        if c == '\n' && newlines {
            if out.last() != Some(&Tok::Newline) {
                out.push(Tok::Newline);
            }
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if c == '"' && b.get(i + 1) == Some(&'"') && b.get(i + 2) == Some(&'"') {
            // a text block
            i += 3;
            while i + 2 < b.len() && !(b[i] == '"' && b[i + 1] == '"' && b[i + 2] == '"' && b[i - 1] != '\\') {
                i += 1;
            }
            i += 3;
            out.push(Tok::Lit);
        } else if c == '"' || c == '\'' {
            i += 1;
            while i < b.len() && b[i] != c {
                if b[i] == '\\' {
                    i += 1;
                }
                i += 1;
            }
            i += 1;
            out.push(Tok::Lit);
        } else if c.is_alphabetic() || c == '_' || c == '$' {
            let s = i;
            while i < b.len() && (b[i].is_alphanumeric() || b[i] == '_' || b[i] == '$') {
                i += 1;
            }
            out.push(Tok::Ident(b[s..i].iter().collect()));
        } else if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_alphanumeric() || b[i] == '.' || b[i] == '_') {
                i += 1;
            }
            out.push(Tok::Lit);
        } else if c == '.' && b.get(i + 1) == Some(&'.') && b.get(i + 2) == Some(&'.') {
            out.push(Tok::Ellipsis);
            i += 3;
        } else {
            out.push(Tok::Sym(c));
            i += 1;
        }
        if out.len() > had {
            line += b[counted..at].iter().filter(|c| **c == '\n').count() as u32;
            counted = at;
            meta.lines.push(line);
            if let Some(d) = pending.take() {
                meta.docs.insert(out.len() - 1, d);
            }
        }
    }
    (out, meta)
}

const MODIFIERS: &[&str] = &["public", "protected", "private", "static", "final", "abstract", "native", "synchronized", "transient", "volatile", "strictfp", "default", "sealed", "non-sealed"];

struct Parser<'a> {
    t: &'a [Tok],
    i: usize,
    /// the annotations the last `modifiers` read, as written (`@Override`, `@Deprecated(since = "2")`)
    annots: Vec<String>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn at_sym(&self, c: char) -> bool {
        self.peek() == Some(&Tok::Sym(c))
    }
    fn ident(&self) -> Option<&str> {
        match self.peek() {
            Some(Tok::Ident(s)) => Some(s),
            _ => None,
        }
    }
    /// Past a balanced group opening at the current token (`(…)`, `{…}`, `[…]`, `<…>`).
    fn skip_group(&mut self) {
        let (open, close) = match self.peek() {
            Some(Tok::Sym('(')) => ('(', ')'),
            Some(Tok::Sym('{')) => ('{', '}'),
            Some(Tok::Sym('[')) => ('[', ']'),
            Some(Tok::Sym('<')) => ('<', '>'),
            _ => {
                self.i += 1;
                return;
            }
        };
        let mut depth = 0;
        while let Some(t) = self.peek() {
            if *t == Tok::Sym(open) {
                depth += 1;
            } else if *t == Tok::Sym(close) {
                depth -= 1;
                if depth == 0 {
                    self.i += 1;
                    return;
                }
            }
            self.i += 1;
        }
    }
    /// Annotations (`@X`, `@a.b.X(…)`) and modifiers: the modifiers seen.
    fn modifiers(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        self.annots.clear();
        loop {
            if self.at_sym('@') && self.t.get(self.i + 1) != Some(&Tok::Ident("interface".into())) {
                let at = self.i;
                self.i += 1;
                while self.ident().is_some() {
                    self.i += 1;
                    if self.at_sym('.') {
                        self.i += 1;
                    } else {
                        break;
                    }
                }
                if self.at_sym('(') {
                    self.skip_group();
                }
                self.annots.push(render(&self.t[at..self.i]));
            } else if let Some(m) = self.ident().filter(|m| MODIFIERS.contains(m)) {
                out.push(m.to_string());
                self.i += 1;
                // `non-sealed` is three tokens
            } else if self.ident() == Some("non") && self.t.get(self.i + 1) == Some(&Tok::Sym('-')) {
                self.i += 3;
                out.push("non-sealed".into());
            } else {
                return out;
            }
        }
    }
    /// Tokens up to (not including) one of `stops` at depth 0, as written.
    fn until(&mut self, stops: &[char]) -> Vec<Tok> {
        let mut out = Vec::new();
        let mut depth = 0i32;
        while let Some(t) = self.peek() {
            match t {
                Tok::Sym(c) if depth == 0 && stops.contains(c) => break,
                Tok::Sym('(' | '[' | '{' | '<') => depth += 1,
                Tok::Sym(')' | ']' | '}' | '>') => depth -= 1,
                _ => {}
            }
            out.push(t.clone());
            self.i += 1;
        }
        out
    }
}

/// Tokens as Java source, compact: `Map<String, List<X>>`, `int[]`, `a.b.C`.
pub(crate) fn render(toks: &[Tok]) -> String {
    let mut s = String::new();
    for t in toks {
        match t {
            Tok::Ident(x) => {
                if s.chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '>' || c == ']') {
                    s.push(' ');
                }
                s.push_str(x);
            }
            Tok::Sym(',') => s.push_str(", "),
            Tok::Sym('&') => s.push_str(" & "),
            Tok::Sym('?') => s.push('?'),
            Tok::Sym(c) => s.push(*c),
            Tok::Ellipsis => s.push_str("..."),
            Tok::Lit => s.push('…'),
            Tok::Newline => {}
        }
    }
    s.replace(" extends ", " extends ").trim().to_string()
}

/// `(final @NonNull String name, int... rest)` → [(name, type, varargs)]
fn params(toks: &[Tok]) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur: Vec<Tok> = Vec::new();
    let mut flush = |cur: &mut Vec<Tok>| {
        let mut p = Parser { t: cur, i: 0, annots: Vec::new() };
        p.modifiers();
        let rest: Vec<Tok> = cur[p.i..].to_vec();
        cur.clear();
        let Some(pos) = rest.iter().rposition(|t| matches!(t, Tok::Ident(_))) else { return };
        let Tok::Ident(name) = &rest[pos] else { return };
        let mut ty: Vec<Tok> = rest[..pos].to_vec();
        let varargs = ty.last() == Some(&Tok::Ellipsis);
        if varargs {
            ty.pop();
        }
        // `int name[]`: the brackets are the type's
        let mut ty_s = render(&ty);
        ty_s.push_str(&render(&rest[pos + 1..]));
        out.push((name.clone(), ty_s, varargs));
    };
    for t in toks {
        match t {
            Tok::Sym(',') if depth == 0 => flush(&mut cur),
            _ => {
                if matches!(t, Tok::Sym('<' | '(' | '[')) {
                    depth += 1;
                }
                if matches!(t, Tok::Sym('>' | ')' | ']')) {
                    depth -= 1;
                }
                cur.push(t.clone());
            }
        }
    }
    if !cur.is_empty() {
        flush(&mut cur);
    }
    out
}

/// A type's erasure-like simple name for overload keys: `java.util.List<String>` → `List`, `int[]` → `int[]`.
pub(crate) fn simple_type(ty: &str) -> String {
    let base = ty.split('<').next().unwrap_or(ty);
    let arrays = ty.matches("[]").count();
    let leaf = base.trim_end_matches("[]").rsplit('.').next().unwrap_or(base).trim();
    format!("{leaf}{}", "[]".repeat(arrays))
}

struct Member {
    name: String,
    kind: &'static str,
    /// parameters (methods, constructors) and the return / field type
    params: Option<Vec<(String, String, bool)>>,
    ty: String,
    is_static: bool,
    optional: bool,
    /// the API reference's: its modifiers and annotations as written, its Javadoc, its line
    mods: Vec<String>,
    annots: Vec<String>,
    doc: Option<String>,
    line: Option<u32>,
}

struct TypeDecl {
    name: String,
    kind: &'static str,
    header: String,
    members: Vec<Member>,
    public: bool,
    mods: Vec<String>,
    annots: Vec<String>,
    doc: Option<String>,
    line: Option<u32>,
    /// a record's header with its components (`record Range(long from, long to)`): its declaration as written
    written: Option<String>,
}

/// `record Pair<A, B> implements X` with its components after the name and type parameters.
fn record_header(header: &str, name: &str, components: &[(String, String, bool)]) -> String {
    let rest = header.strip_prefix(&format!("record {name}")).unwrap_or("");
    let mut depth = 0;
    let mut cut = 0;
    if rest.starts_with('<') {
        for (i, c) in rest.char_indices() {
            match c {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                cut = i + 1;
                break;
            }
        }
    }
    let comps: Vec<String> = components.iter().map(|(n, ty, va)| format!("{ty}{} {n}", if *va { "..." } else { "" })).collect();
    format!("record {name}{}({}){}", &rest[..cut], comps.join(", "), &rest[cut..])
}

/// One type declaration at the current token (its keyword next): itself and its nested types.
/// `meta`, `start`: the file's token lines and Javadocs, and the token the declaration starts at (its modifiers').
fn type_decl(p: &mut Parser, mods: &[String], prefix: &str, in_interface: bool, out: &mut Vec<TypeDecl>, meta: &Meta, start: usize) {
    // (read by the `modifiers` call just before)
    let annots = std::mem::take(&mut p.annots);
    let kw = match p.ident() {
        Some("class") => "class",
        Some("interface") => "interface",
        Some("enum") => "enum",
        Some("record") => "record",
        _ if p.at_sym('@') => {
            p.i += 1;
            "@interface"
        }
        _ => return,
    };
    p.i += 1;
    let Some(name) = p.ident().map(String::from) else { return };
    p.i += 1;
    let full = if prefix.is_empty() { name.clone() } else { format!("{prefix}.{name}") };
    // generics, record components, extends / implements / permits: the header as written
    let mut header_toks: Vec<Tok> = Vec::new();
    let mut components: Vec<(String, String, bool)> = Vec::new();
    while let Some(t) = p.peek() {
        if *t == Tok::Sym('{') {
            break;
        }
        if kw == "record" && *t == Tok::Sym('(') && components.is_empty() {
            p.i += 1;
            let inner = p.until(&[')']);
            p.i += 1;
            components = params(&inner);
            continue;
        }
        header_toks.push(t.clone());
        p.i += 1;
    }
    let public = mods.iter().any(|m| m == "public" || m == "protected") || in_interface;
    let mut decl = TypeDecl {
        name: full.clone(),
        kind: match kw {
            "interface" | "@interface" => "interface",
            "enum" => "enum",
            _ => "class",
        },
        header: format!("{} {name}{}{}", if kw == "@interface" { "@interface" } else { kw }, if header_toks.first().is_some_and(|t| *t == Tok::Sym('<')) { "" } else { " " }, render(&header_toks)).trim().to_string(),
        members: Vec::new(),
        public,
        mods: mods.to_vec(),
        annots,
        doc: meta.doc(start),
        line: meta.line(start),
        written: None,
    };
    if kw == "record" {
        decl.written = Some(record_header(&decl.header, &name, &components));
    }
    if kw == "record" {
        decl.members.push(Member { name: "constructor".into(), kind: "constructor", params: Some(components.clone()), ty: String::new(), is_static: false, optional: false, mods: vec!["public".into()], annots: Vec::new(), doc: None, line: decl.line });
        for (n, ty, _) in &components {
            decl.members.push(Member { name: n.clone(), kind: "method", params: Some(Vec::new()), ty: ty.clone(), is_static: false, optional: false, mods: vec!["public".into()], annots: Vec::new(), doc: None, line: decl.line });
        }
    }
    if !p.at_sym('{') {
        out.push(decl);
        return;
    }
    p.i += 1;
    let interface = decl.kind == "interface";
    // an enum's constants come first, up to `;` (or the body's end)
    if kw == "enum" {
        loop {
            let at = p.i;
            p.modifiers();
            match p.peek() {
                Some(Tok::Ident(c)) => {
                    let c = c.clone();
                    p.i += 1;
                    if p.at_sym('(') {
                        p.skip_group();
                    }
                    if p.at_sym('{') {
                        p.skip_group();
                    }
                    decl.members.push(Member { name: c, kind: "property", params: None, ty: String::new(), is_static: true, optional: false, mods: Vec::new(), annots: std::mem::take(&mut p.annots), doc: meta.doc(at), line: meta.line(at) });
                    if p.at_sym(',') {
                        p.i += 1;
                        continue;
                    }
                }
                _ => {}
            }
            if p.at_sym(';') {
                p.i += 1;
            }
            break;
        }
    }
    let mut nested: Vec<TypeDecl> = Vec::new();
    while let Some(t) = p.peek() {
        if *t == Tok::Sym('}') {
            p.i += 1;
            break;
        }
        if *t == Tok::Sym(';') {
            p.i += 1;
            continue;
        }
        // an initializer block
        if *t == Tok::Sym('{') {
            p.skip_group();
            continue;
        }
        if p.ident() == Some("static") && p.t.get(p.i + 1) == Some(&Tok::Sym('{')) {
            p.i += 1;
            p.skip_group();
            continue;
        }
        let start = p.i;
        let mods = p.modifiers();
        let annots = p.annots.clone();
        let visible = if interface { !mods.iter().any(|m| m == "private") } else { mods.iter().any(|m| m == "public" || m == "protected") };
        if matches!(p.ident(), Some("class" | "interface" | "enum" | "record")) || (p.at_sym('@') && p.t.get(p.i + 1) == Some(&Tok::Ident("interface".into()))) {
            let mut inner = Vec::new();
            type_decl(p, &mods, &full, interface, &mut inner, meta, start);
            nested.extend(inner.into_iter().map(|mut d| {
                d.public &= visible || interface;
                d
            }));
            continue;
        }
        // a generic method's type parameters
        if p.at_sym('<') {
            p.skip_group();
        }
        let head = p.until(&['(', '=', ';', '{', '}']);
        let Some(Tok::Ident(member)) = head.last().cloned() else {
            // (nothing this reads: past it)
            if p.i == start {
                p.i += 1;
            }
            if p.at_sym('{') {
                p.skip_group();
            }
            continue;
        };
        let ty = render(&head[..head.len() - 1]);
        let is_static = mods.iter().any(|m| m == "static");
        if p.at_sym('(') {
            p.i += 1;
            let ps = params(&p.until(&[')']));
            p.i += 1;
            // throws …, an annotation element's default …, then the body or `;`
            p.until(&['{', ';']);
            if p.at_sym('{') {
                p.skip_group();
            } else {
                p.i += 1;
            }
            let constructor = ty.is_empty() && member == name;
            // an interface's default and static methods, an annotation element with a default: implementers needn't
            // write them
            let has_body = p.t.get(p.i.saturating_sub(1)) == Some(&Tok::Sym('}'));
            let optional = interface && (mods.iter().any(|m| m == "default" || m == "static") || (kw == "@interface" && !has_body && head_has_default(p, start)));
            if visible {
                decl.members.push(Member { name: if constructor { "constructor".into() } else { member }, kind: if constructor { "constructor" } else { "method" }, params: Some(ps), ty, is_static, optional, mods: mods.clone(), annots: annots.clone(), doc: meta.doc(start), line: meta.line(start) });
            }
            continue;
        }
        // compact record constructor `Name {…}`
        if p.at_sym('{') {
            p.skip_group();
            continue;
        }
        // fields: `T a = …, b;`
        let mut names = vec![member];
        loop {
            p.until(&[',', ';']);
            if p.at_sym(',') {
                p.i += 1;
                if let Some(n) = p.ident().map(String::from) {
                    names.push(n);
                }
                continue;
            }
            p.i += 1;
            break;
        }
        if visible {
            for n in names {
                decl.members.push(Member { name: n, kind: "property", params: None, ty: ty.clone(), is_static: is_static || interface, optional: false, mods: mods.clone(), annots: annots.clone(), doc: meta.doc(start), line: meta.line(start) });
            }
        }
    }
    out.push(decl);
    out.extend(nested);
}

/// An annotation element written with a `default` (`String value() default "";`)
fn head_has_default(p: &Parser, start: usize) -> bool {
    p.t[start..p.i].iter().any(|t| *t == Tok::Ident("default".into()))
}

/// The public types of one source file.
fn file_types(src: &str) -> Vec<TypeDecl> {
    let (toks, meta) = lex(src, false);
    let mut p = Parser { t: &toks, i: 0, annots: Vec::new() };
    let mut out = Vec::new();
    while p.peek().is_some() {
        if matches!(p.ident(), Some("package" | "import")) {
            p.until(&[';']);
            p.i += 1;
            continue;
        }
        if p.at_sym(';') {
            p.i += 1;
            continue;
        }
        let before = p.i;
        let mods = p.modifiers();
        if matches!(p.ident(), Some("class" | "interface" | "enum" | "record")) || p.at_sym('@') {
            type_decl(&mut p, &mods, "", false, &mut out, &meta, before);
        } else if p.i == before {
            p.i += 1;
        }
    }
    out
}

/// The module's API: every public type in its `src/main/java`.
pub fn module_api(dir: &Path, problems: &mut Vec<(String, String)>) -> Vec<ApiItem> {
    let src_dir = dir.join("src/main/java");
    let mut files: Vec<std::path::PathBuf> = ignore::WalkBuilder::new(&src_dir).build().flatten().map(|e| e.into_path()).filter(|p| p.extension().is_some_and(|x| x == "java")).collect();
    files.sort();
    let mut items: Vec<ApiItem> = Vec::new();
    for f in files {
        let rel = f.strip_prefix(dir).unwrap_or(&f).to_string_lossy().replace('\\', "/");
        if rel.ends_with("package-info.java") || rel.ends_with("module-info.java") {
            continue;
        }
        let src = match std::fs::read_to_string(&f) {
            Ok(s) => s,
            Err(e) => {
                problems.push((rel, e.to_string()));
                continue;
            }
        };
        for t in file_types(&src).into_iter().filter(|t| t.public) {
            items.push(item(t, &rel));
        }
    }
    distinct_names(&mut items);
    items
}

/// Types two packages of a module both have (Maven's `plugin.Mojo` interface and `plugin.annotations.Mojo`
/// annotation) keyed apart: each takes the shortest end of its package that tells them apart (`plugin.Mojo`,
/// `annotations.Mojo`), so one's members are never compared with the other's. A name only one type has stays as is.
pub(crate) fn distinct_names(items: &mut [ApiItem]) {
    let mut count: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for i in items.iter() {
        *count.entry(i.name.clone()).or_default() += 1;
    }
    // its package, from its file's path under the source root (`org/apache/maven/api/plugin`)
    let package = |file: &str| -> Vec<String> { crate::java::source_package_dir(file).split('/').filter(|s| !s.is_empty()).map(String::from).collect() };
    let dups: Vec<String> = count.into_iter().filter(|(_, n)| *n > 1).map(|(k, _)| k).collect();
    for name in dups {
        let idx: Vec<usize> = items.iter().enumerate().filter(|(_, i)| i.name == name).map(|(n, _)| n).collect();
        let pkgs: Vec<Vec<String>> = idx.iter().map(|&n| package(&items[n].file)).collect();
        let deepest = pkgs.iter().map(Vec::len).max().unwrap_or(0);
        // the fewest trailing package segments that make every one distinct
        let take = (1..=deepest).find(|k| {
            let ends: std::collections::HashSet<Vec<&String>> = pkgs.iter().map(|p| p.iter().rev().take(*k).collect()).collect();
            ends.len() == pkgs.len()
        });
        let Some(k) = take else { continue };
        for (&n, p) in idx.iter().zip(&pkgs) {
            let end: Vec<&str> = p.iter().rev().take(k).rev().map(String::as_str).collect();
            if !end.is_empty() {
                items[n].name = format!("{}.{name}", end.join("."));
            }
        }
    }
}

fn item(t: TypeDecl, file: &str) -> ApiItem {
    // overloads: told apart by their parameter types
    let count = |n: &str| t.members.iter().filter(|m| m.name == n && m.params.is_some()).count();
    let members: Vec<ApiMember> = t
        .members
        .iter()
        .map(|m| {
            let key = match &m.params {
                Some(ps) if count(&m.name) > 1 => format!("{}~{}", m.name, ps.iter().map(|(_, ty, va)| format!("{}{}", simple_type(ty), if *va { "..." } else { "" })).collect::<Vec<_>>().join(",")),
                _ => m.name.clone(),
            };
            let signature = match &m.params {
                Some(ps) => {
                    let ps: Vec<String> = ps.iter().map(|(n, ty, va)| format!("{}{n}: {ty}", if *va { "..." } else { "" })).collect();
                    let ret = if m.kind == "constructor" || m.ty == "void" || m.ty.is_empty() { String::new() } else { format!(": {}", m.ty) };
                    format!("{key}{}({}){ret}", if m.optional { "?" } else { "" }, ps.join(", "))
                }
                None if m.ty.is_empty() => key.clone(),
                None => format!("{key}: {}", m.ty),
            };
            ApiMember { name: key, kind: m.kind.to_string(), signature, is_static: m.is_static, internal: false, protected: false, from: None, release: None, doc: m.doc.clone(), value: None, reference: member_reference(m, &t.name) }
        })
        .collect();
    let doc = t.doc.clone();
    let reference = ApiReference { declaration: Some(with_mods(&t.mods, t.written.as_deref().unwrap_or(&t.header))), line: t.line, decorators: t.annots.clone(), ..Default::default() };
    ApiItem {
        name: t.name,
        kind: t.kind.to_string(),
        signature: t.header.clone(),
        file: file.to_string(),
        summary: t.header,
        consumer_implemented: t.kind == "interface",
        members,
        doc,
        reference,
        ..Default::default()
    }
}

/// `public static final` before `rest`, as written (annotations aren't kept).
fn with_mods(mods: &[String], rest: &str) -> String {
    if mods.is_empty() {
        rest.to_string()
    } else {
        format!("{} {rest}", mods.join(" "))
    }
}

/// A member's API reference: its declaration as Java writes it (`public static String fmt(int amount, String... rest)`),
/// its parameters, its type and line.
fn member_reference(m: &Member, type_name: &str) -> ApiReference {
    let simple = type_name.rsplit('.').next().unwrap_or(type_name);
    let (declaration, params) = match &m.params {
        Some(ps) => {
            let written: Vec<String> = ps.iter().map(|(n, ty, va)| format!("{ty}{} {n}", if *va { "..." } else { "" })).collect();
            let name = if m.kind == "constructor" { simple } else { m.name.as_str() };
            let head = if m.ty.is_empty() { name.to_string() } else { format!("{} {name}", m.ty) };
            let params = ps.iter().map(|(n, ty, va)| ApiParam { name: n.clone(), ty: Some(ty.clone()), rest: *va, ..Default::default() }).collect();
            (with_mods(&m.mods, &format!("{head}({})", written.join(", "))), params)
        }
        // an enum's constant: its name
        None if m.ty.is_empty() => (m.name.clone(), Vec::new()),
        None => (with_mods(&m.mods, &format!("{} {}", m.ty, m.name)), Vec::new()),
    };
    ApiReference { declaration: Some(declaration), line: m.line, params, ty: (!m.ty.is_empty()).then(|| m.ty.clone()), decorators: m.annots.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_two_packages_have_is_keyed_by_package() {
        let mut items = vec![
            ApiItem { name: "Mojo".into(), file: "src/main/java/org/apache/maven/api/plugin/Mojo.java".into(), ..Default::default() },
            ApiItem { name: "Mojo".into(), file: "src/main/java/org/apache/maven/api/plugin/annotations/Mojo.java".into(), ..Default::default() },
            ApiItem { name: "Session".into(), file: "src/main/java/org/apache/maven/api/Session.java".into(), ..Default::default() },
        ];
        distinct_names(&mut items);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["plugin.Mojo", "annotations.Mojo", "Session"]);
    }

    fn types(src: &str) -> Vec<ApiItem> {
        file_types(src).into_iter().filter(|t| t.public).map(|t| item(t, "X.java")).collect()
    }

    fn member<'a>(items: &'a [ApiItem], ty: &str, name: &str) -> &'a ApiMember {
        let t = items.iter().find(|i| i.name == ty).unwrap_or_else(|| panic!("no {ty}"));
        t.members.iter().find(|m| m.name == name).unwrap_or_else(|| panic!("no {ty}.{name} in {:?}", t.members))
    }

    #[test]
    fn public_types_and_members_only() {
        let src = r#"
package com.acme.money;

import java.util.*;

/** money */
@Deprecated
public final class Money<T extends Number> implements Comparable<Money<T>> {
    public static final String CURRENCY = "USD", OTHER = "EUR";
    private final long cents;
    protected int scale;
    static { System.out.println("init"); }

    public Money(long cents) { this.cents = cents; }
    Money() { this(0); }

    public static String fmt(int amount) { return "$" + amount; }
    public static String fmt(int amount, @Nonnull String sep) { if (amount > 0) { return "x"; } return sep; }
    public <R> List<R> map(java.util.function.Function<T, R> f, Object... rest) { return null; }
    private void hidden() {}
    void packagePrivate() {}

    public int compareTo(Money<T> o) { return 0; }

    public static class Builder {
        public Builder cents(long c) { return this; }
    }
    private static class Hidden { public void x() {} }
}

class NotPublic { public void y() {} }
"#;
        let items = types(src);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Money", "Money.Builder"]);
        let money = &items[0];
        assert_eq!(money.signature, "class Money<T extends Number> implements Comparable<Money<T>>");
        let ms: Vec<&str> = money.members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(ms, vec!["CURRENCY", "OTHER", "scale", "constructor", "fmt~int", "fmt~int,String", "map", "compareTo"]);
        assert_eq!(member(&items, "Money", "fmt~int,String").signature, "fmt~int,String(amount: int, sep: String): String");
        assert_eq!(member(&items, "Money", "map").signature, "map(f: java.util.function.Function<T, R>, ...rest: Object): List<R>");
        assert_eq!(member(&items, "Money", "CURRENCY").signature, "CURRENCY: String");
        assert!(member(&items, "Money", "CURRENCY").is_static);
        assert_eq!(member(&items, "Money", "constructor").signature, "constructor(cents: long)");
    }

    #[test]
    fn interfaces_enums_records_and_annotations() {
        let src = r#"
public interface Pricing {
    long price(String sku);
    default long discounted(String sku) { return price(sku); }
    static Pricing flat() { return s -> 1; }
    int LIMIT = 10;
    enum Tier { FREE, PRO("p") { }, ENTERPRISE; private final String c = ""; Tier() {} Tier(String c) {} public String code() { return c; } }
}
public record Point(int x, int y) {
    public Point { if (x < 0) throw new IllegalArgumentException(); }
    public double length() { return Math.sqrt(x * x + y * y); }
}
public @interface Audited {
    String value();
    int level() default 1;
}
"#;
        let items = types(src);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Pricing", "Pricing.Tier", "Point", "Audited"]);
        assert!(items[0].consumer_implemented);
        assert_eq!(member(&items, "Pricing", "price").signature, "price(sku: String): long");
        assert_eq!(member(&items, "Pricing", "discounted").signature, "discounted?(sku: String): long");
        assert_eq!(member(&items, "Pricing", "flat").signature, "flat?(): Pricing");
        let tier: Vec<&str> = items[1].members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(tier, vec!["FREE", "PRO", "ENTERPRISE", "code"]);
        assert_eq!(member(&items, "Point", "constructor").signature, "constructor(x: int, y: int)");
        assert_eq!(member(&items, "Point", "x").signature, "x(): int");
        assert_eq!(member(&items, "Point", "length").signature, "length(): double");
        assert_eq!(member(&items, "Audited", "value").signature, "value(): String");
        assert_eq!(member(&items, "Audited", "level").signature, "level?(): int");
    }

    #[test]
    fn changes_get_java_verdicts() {
        use crate::api::{diff, BREAKING, FEATURE};
        let v = |old: &str, new: &str| diff(&types(old), &types(new)).into_iter().map(|c| (c.name, c.verdict)).collect::<Vec<_>>();
        let class = |body: &str| format!("public class M {{ {body} }}");
        // a method removed, an overload's parameter type changed: breaking
        assert_eq!(v(&class("public void a() {} public void b() {}"), &class("public void a() {}")), vec![("M.b".to_string(), BREAKING.to_string())]);
        assert!(v(&class("public void f(int a) {} public void f(String s) {}"), &class("public void f(long a) {} public void f(String s) {}")).iter().any(|(_, v)| v == BREAKING));
        // a method added: a feature
        assert_eq!(v(&class("public void a() {}"), &class("public void a() {} public void b() {}")), vec![("M.b".to_string(), FEATURE.to_string())]);
        // a private one changed: nothing
        assert!(v(&class("private void a() {}"), &class("private void a(int x) {}")).is_empty());
        // an interface: a required method added breaks implementers, a default one doesn't
        let iface = |body: &str| format!("public interface I {{ {body} }}");
        assert_eq!(v(&iface("void a();"), &iface("void a(); void b();")), vec![("I.b".to_string(), BREAKING.to_string())]);
        assert_eq!(v(&iface("void a();"), &iface("void a(); default void b() {}")), vec![("I.b".to_string(), FEATURE.to_string())]);
    }
}
