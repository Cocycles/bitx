//! A Kotlin module's public API, read from its sources: its top-level functions and properties, and its classes,
//! interfaces, objects, enums and data classes with their public and protected members (Kotlin's default visibility
//! is public; `private` and `internal` aren't API). Function bodies and initializers are skipped, not parsed.
//! Rendered in the form bitx compares (`name(p: T, q?: T, ...rest: T): R`): a parameter with a default value is
//! optional, so adding one is a feature, as it is for Kotlin's callers. Overloads are told apart by their parameter
//! types (`fmt~Int,String`). An interface is implemented by consumers: its abstract members are required, those with
//! a body optional (`name?(…)`). Shares the Java reader's tokenizer, keeping line breaks (statements end there).

use std::path::Path;

use crate::api::{ApiItem, ApiMember};
use crate::api_java::{render, simple_type, tokenize_with, Tok};

const MODIFIERS: &[&str] = &[
    "public",
    "protected",
    "private",
    "internal",
    "open",
    "final",
    "abstract",
    "sealed",
    "data",
    "inline",
    "value",
    "enum",
    "annotation",
    "suspend",
    "override",
    "operator",
    "infix",
    "tailrec",
    "external",
    "const",
    "lateinit",
    "expect",
    "actual",
    "inner",
    "noinline",
    "crossinline",
    "reified",
    "companion",
    "fun",
];

struct P<'a> {
    t: &'a [Tok],
    i: usize,
}

impl<'a> P<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn at(&self, c: char) -> bool {
        self.peek() == Some(&Tok::Sym(c))
    }
    fn ident(&self) -> Option<&str> {
        match self.peek() {
            Some(Tok::Ident(s)) => Some(s),
            _ => None,
        }
    }
    fn skip_newlines(&mut self) {
        while self.peek() == Some(&Tok::Newline) {
            self.i += 1;
        }
    }
    /// Past a balanced `(…)`, `{…}`, `[…]` or `<…>` at the current token.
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
    /// Tokens up to (not including) one of `stops` at depth 0, or a line break at depth 0 when `line`.
    fn until(&mut self, stops: &[char], line: bool) -> Vec<Tok> {
        let mut out = Vec::new();
        let mut depth = 0i32;
        while let Some(t) = self.peek() {
            match t {
                Tok::Sym(c) if depth == 0 && stops.contains(c) => break,
                Tok::Newline if depth == 0 && line => break,
                Tok::Sym('(' | '[' | '{') => depth += 1,
                Tok::Sym(')' | ']' | '}') => depth -= 1,
                _ => {}
            }
            if depth < 0 {
                break;
            }
            if *t != Tok::Newline {
                out.push(t.clone());
            }
            self.i += 1;
        }
        out
    }
    /// Annotations and modifiers (over line breaks): the modifiers seen. `fun` is left for the caller.
    fn modifiers(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            self.skip_newlines();
            if self.at('@') {
                self.i += 1;
                // `@file:JvmName(…)`, `@Suppress(…)`, `@a.b.C`
                while self.ident().is_some() || self.at('.') || self.at(':') {
                    self.i += 1;
                }
                if self.at('(') {
                    self.skip_group();
                }
            } else if let Some(m) = self
                .ident()
                .filter(|m| *m != "fun" && MODIFIERS.contains(m))
            {
                out.push(m.to_string());
                self.i += 1;
            } else {
                return out;
            }
        }
    }
}

/// `(a: Int, b: String = "x", vararg rest: Int, val c: Long)` → [(name, type, optional, vararg, a val/var)]
fn params(toks: &[Tok]) -> Vec<(String, String, bool, bool, bool)> {
    let mut out = Vec::new();
    let mut parts: Vec<Vec<Tok>> = vec![Vec::new()];
    let mut depth = 0i32;
    for t in toks {
        match t {
            Tok::Sym(',') if depth == 0 => parts.push(Vec::new()),
            _ => {
                if matches!(t, Tok::Sym('<' | '(' | '[' | '{')) {
                    depth += 1;
                }
                if matches!(t, Tok::Sym('>' | ')' | ']' | '}')) {
                    depth -= 1;
                }
                parts.last_mut().unwrap().push(t.clone());
            }
        }
    }
    for part in parts.into_iter().filter(|p| !p.is_empty()) {
        let mut p = P { t: &part, i: 0 };
        let mods = p.modifiers();
        let vararg = mods.iter().any(|m| m == "vararg") || p.ident() == Some("vararg");
        if p.ident() == Some("vararg") {
            p.i += 1;
        }
        let property = matches!(p.ident(), Some("val" | "var"));
        if property {
            p.i += 1;
        }
        let Some(name) = p.ident().map(String::from) else {
            continue;
        };
        p.i += 1;
        let ty = if p.at(':') {
            p.i += 1;
            render(&p.until(&['='], false))
        } else {
            String::new()
        };
        let optional = p.at('=');
        out.push((name, ty, optional, vararg, property));
    }
    out
}

struct Member {
    name: String,
    kind: &'static str,
    params: Option<Vec<(String, String, bool, bool, bool)>>,
    ty: String,
    is_static: bool,
    optional: bool,
}

struct Decl {
    name: String,
    kind: &'static str,
    header: String,
    members: Vec<Member>,
}

#[derive(Default)]
struct Out {
    decls: Vec<Decl>,
    /// top-level functions and properties
    top: Vec<Member>,
}

fn visible(mods: &[String], in_class: bool) -> bool {
    !mods
        .iter()
        .any(|m| m == "private" || m == "internal" || (!in_class && m == "protected"))
}

/// `fun [<T>] [Receiver.]name(params)[: R] [= expr | {body}]` at `fun`: the member (None: not API).
fn function(p: &mut P, mods: &[String], interface: bool) -> Option<Member> {
    p.i += 1;
    if p.at('<') {
        p.skip_group();
    }
    let head = p.until(&['('], true);
    let name = head.iter().rev().find_map(|t| {
        if let Tok::Ident(s) = t {
            Some(s.clone())
        } else {
            None
        }
    })?;
    // an extension function: its receiver is part of its name in the API (`String.slug`)
    let receiver = head
        .iter()
        .rposition(|t| *t == Tok::Sym('.'))
        .map(|i| render(&head[..i]));
    if !p.at('(') {
        return None;
    }
    p.i += 1;
    let ps = params(&p.until(&[')'], false));
    p.i += 1;
    let ret = if p.at(':') {
        p.i += 1;
        render(&p.until(&['{', '=', '}'], true))
    } else {
        String::new()
    };
    let has_body = match p.peek() {
        Some(Tok::Sym('{')) => {
            p.skip_group();
            true
        }
        Some(Tok::Sym('=')) => {
            p.i += 1;
            p.until(&['}'], true);
            true
        }
        _ => false,
    };
    let name = match receiver {
        Some(r) if !r.is_empty() => format!("{r}.{name}"),
        _ => name,
    };
    Some(Member {
        name,
        kind: "method",
        params: Some(ps),
        ty: if ret == "Unit" { String::new() } else { ret },
        is_static: false,
        optional: interface
            && (has_body || mods.iter().any(|m| m == "open"))
            && !mods.iter().any(|m| m == "abstract"),
    })
}

/// `val|var [Receiver.]name[: T] [= expr | by …]` (and its accessors) at `val`/`var`.
fn property(p: &mut P) -> Option<Member> {
    p.i += 1;
    if p.at('<') {
        p.skip_group();
    }
    let head = p.until(&[':', '='], true);
    let name = head.iter().rev().find_map(|t| {
        if let Tok::Ident(s) = t {
            Some(s.clone())
        } else {
            None
        }
    })?;
    let ty = if p.at(':') {
        p.i += 1;
        render(&p.until(&['='], true))
    } else {
        String::new()
    };
    // the initializer, a delegate (`by lazy { … }`), and accessor lines (`get() = …`, `private set`)
    p.until(&['}'], true);
    loop {
        let save = p.i;
        p.skip_newlines();
        let mods = p.modifiers();
        if matches!(p.ident(), Some("get" | "set")) && !mods.iter().any(|m| m == "fun") {
            p.until(&['}'], true);
            continue;
        }
        p.i = save;
        break;
    }
    Some(Member {
        name,
        kind: "property",
        params: None,
        ty,
        is_static: false,
        optional: false,
    })
}

/// A class, interface, object or enum at its keyword; its nested declarations into `out`.
fn type_decl(p: &mut P, mods: &[String], prefix: &str, out: &mut Out) {
    let kw = p.ident().unwrap_or("").to_string();
    p.i += 1;
    // (a `companion object` without a name is `Companion`, as Kotlin names it)
    let name = match p.ident() {
        Some(n) => {
            let n = n.to_string();
            p.i += 1;
            n
        }
        None => "Companion".to_string(),
    };
    let full = if prefix.is_empty() {
        name.clone()
    } else {
        format!("{prefix}.{name}")
    };
    let enum_class = mods.iter().any(|m| m == "enum");
    let interface = kw == "interface";
    let mut decl = Decl {
        name: full.clone(),
        kind: if interface {
            "interface"
        } else if enum_class {
            "enum"
        } else {
            "class"
        },
        header: String::new(),
        members: Vec::new(),
    };
    // generics, the primary constructor, supertypes: the header as written
    let mut header: Vec<Tok> = Vec::new();
    if p.at('<') {
        let s = p.i;
        p.skip_group();
        header.extend(p.t[s..p.i].iter().cloned());
    }
    // `private constructor(…)`, `@Inject constructor(…)`, `(…)`
    let save = p.i;
    let ctor_mods = p.modifiers();
    if p.ident() == Some("constructor") {
        p.i += 1;
    }
    if p.at('(') {
        p.i += 1;
        let ps = params(&p.until(&[')'], false));
        p.i += 1;
        if visible(&ctor_mods, true) && kw == "class" {
            decl.members.push(Member {
                name: "constructor".into(),
                kind: "constructor",
                params: Some(ps.clone()),
                ty: String::new(),
                is_static: false,
                optional: false,
            });
        }
        // `val`/`var` constructor parameters are properties
        for (n, ty, _, _, prop) in ps {
            if prop {
                decl.members.push(Member {
                    name: n,
                    kind: "property",
                    params: None,
                    ty,
                    is_static: false,
                    optional: false,
                });
            }
        }
    } else {
        p.i = save;
    }
    if p.at(':') {
        p.i += 1;
        let supers = p.until(&['{', '}'], true);
        header.push(Tok::Sym(':'));
        header.extend(supers);
    }
    let kind_word = if enum_class {
        "enum class".to_string()
    } else if mods.iter().any(|m| m == "data") {
        "data class".to_string()
    } else {
        kw.clone()
    };
    decl.header = format!(
        "{kind_word} {name}{}",
        render(&header).replace(":", " : ").replace("  ", " ")
    )
    .trim()
    .to_string();
    if p.at('{') {
        p.i += 1;
        body(
            p,
            &mut decl,
            &full,
            interface,
            enum_class,
            mods.iter().any(|m| m == "companion"),
            out,
        );
    }
    out.decls.push(decl);
}

/// A class body (after `{`), up to its `}`.
fn body(
    p: &mut P,
    decl: &mut Decl,
    full: &str,
    interface: bool,
    enum_class: bool,
    companion: bool,
    out: &mut Out,
) {
    if enum_class {
        // the constants first, up to `;` (or the body's end)
        loop {
            p.skip_newlines();
            let _ = p.modifiers();
            match p.peek() {
                Some(Tok::Ident(c)) if !matches!(c.as_str(), "fun" | "val" | "var") => {
                    let c = c.clone();
                    p.i += 1;
                    if p.at('(') {
                        p.skip_group();
                    }
                    if p.at('{') {
                        p.skip_group();
                    }
                    decl.members.push(Member {
                        name: c,
                        kind: "property",
                        params: None,
                        ty: String::new(),
                        is_static: true,
                        optional: false,
                    });
                    p.skip_newlines();
                    if p.at(',') {
                        p.i += 1;
                        continue;
                    }
                }
                _ => {}
            }
            p.skip_newlines();
            if p.at(';') {
                p.i += 1;
            }
            break;
        }
    }
    loop {
        p.skip_newlines();
        match p.peek() {
            None => return,
            Some(Tok::Sym('}')) => {
                p.i += 1;
                return;
            }
            Some(Tok::Sym(';')) => {
                p.i += 1;
                continue;
            }
            _ => {}
        }
        let start = p.i;
        let mods = p.modifiers();
        let shown = visible(&mods, true);
        match p.ident() {
            Some("init") => {
                p.i += 1;
                p.skip_group();
            }
            Some("constructor") => {
                p.i += 1;
                let ps = if p.at('(') {
                    p.i += 1;
                    let ps = params(&p.until(&[')'], false));
                    p.i += 1;
                    ps
                } else {
                    Vec::new()
                };
                // `: this(…)`, the body
                p.until(&['{', '}'], true);
                if p.at('{') {
                    p.skip_group();
                }
                if shown {
                    decl.members.push(Member {
                        name: "constructor".into(),
                        kind: "constructor",
                        params: Some(ps),
                        ty: String::new(),
                        is_static: false,
                        optional: false,
                    });
                }
            }
            Some("fun") => {
                if let Some(mut m) = function(p, &mods, interface) {
                    m.is_static = companion;
                    if shown {
                        decl.members.push(m);
                    }
                }
            }
            Some("val" | "var") => {
                if let Some(mut m) = property(p) {
                    m.is_static = companion;
                    if shown {
                        decl.members.push(m);
                    }
                }
            }
            Some("class" | "interface" | "object") => {
                if shown {
                    type_decl(p, &mods, full, out);
                } else {
                    let mut hidden = Out::default();
                    type_decl(p, &mods, full, &mut hidden);
                }
            }
            Some("typealias") => {
                p.until(&['}'], true);
            }
            _ => {
                if p.i == start {
                    p.i += 1;
                }
                p.until(&['}'], true);
            }
        }
    }
}

/// The public declarations of one source file.
fn file(src: &str) -> Out {
    let toks = tokenize_with(src, true);
    let mut p = P { t: &toks, i: 0 };
    let mut out = Out::default();
    loop {
        p.skip_newlines();
        if p.peek().is_none() {
            break;
        }
        if matches!(p.ident(), Some("package" | "import")) {
            p.until(&[], true);
            continue;
        }
        let start = p.i;
        let mods = p.modifiers();
        let shown = visible(&mods, false);
        match p.ident() {
            Some("fun") => {
                if let Some(m) = function(&mut p, &mods, false) {
                    if shown {
                        out.top.push(m);
                    }
                }
            }
            Some("val" | "var") => {
                if let Some(m) = property(&mut p) {
                    if shown {
                        out.top.push(m);
                    }
                }
            }
            Some("class" | "interface" | "object") => {
                if shown {
                    type_decl(&mut p, &mods, "", &mut out);
                } else {
                    let mut hidden = Out::default();
                    type_decl(&mut p, &mods, "", &mut hidden);
                }
            }
            Some("typealias") => {
                p.i += 1;
                let rest = p.until(&[], true);
                if shown {
                    if let Some(Tok::Ident(n)) = rest.first() {
                        let target = rest
                            .iter()
                            .position(|t| *t == Tok::Sym('='))
                            .map(|i| render(&rest[i + 1..]))
                            .unwrap_or_default();
                        out.decls.push(Decl {
                            name: n.clone(),
                            kind: "type",
                            header: format!("typealias {n} = {target}"),
                            members: Vec::new(),
                        });
                    }
                }
            }
            _ => {
                if p.i == start {
                    p.i += 1;
                }
                p.until(&[], true);
            }
        }
    }
    out
}

fn signature(key: &str, m: &Member) -> String {
    match &m.params {
        Some(ps) => {
            let ps: Vec<String> = ps
                .iter()
                .map(|(n, ty, opt, va, _)| {
                    format!(
                        "{}{n}{}{}",
                        if *va { "..." } else { "" },
                        if *opt { "?" } else { "" },
                        if ty.is_empty() {
                            String::new()
                        } else {
                            format!(": {ty}")
                        }
                    )
                })
                .collect();
            let ret = if m.ty.is_empty() {
                String::new()
            } else {
                format!(": {}", m.ty)
            };
            format!(
                "{key}{}({}){ret}",
                if m.optional { "?" } else { "" },
                ps.join(", ")
            )
        }
        None if m.ty.is_empty() => key.to_string(),
        None => format!("{key}: {}", m.ty),
    }
}

/// Overloads' keys: a name used once is itself, else with its parameter types (`fmt~Int,String`).
fn keys(members: &[Member]) -> Vec<String> {
    members
        .iter()
        .map(|m| match &m.params {
            Some(ps)
                if members
                    .iter()
                    .filter(|o| o.name == m.name && o.params.is_some())
                    .count()
                    > 1 =>
            {
                format!(
                    "{}~{}",
                    m.name,
                    ps.iter()
                        .map(|(_, ty, _, va, _)| format!(
                            "{}{}",
                            simple_type(ty.trim_end_matches('?')),
                            if *va { "..." } else { "" }
                        ))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            }
            _ => m.name.clone(),
        })
        .collect()
}

fn items_of(out: Out, file_rel: &str) -> Vec<ApiItem> {
    let mut items = Vec::new();
    let top_keys = keys(&out.top);
    for (m, key) in out.top.iter().zip(top_keys) {
        let sig = signature(&key, m);
        items.push(ApiItem {
            name: key,
            kind: if m.params.is_some() {
                "function"
            } else {
                "variable"
            }
            .into(),
            signature: sig.clone(),
            file: file_rel.into(),
            summary: sig,
            ..Default::default()
        });
    }
    for d in out.decls {
        let ks = keys(&d.members);
        let members = d
            .members
            .iter()
            .zip(ks)
            .map(|(m, key)| ApiMember {
                signature: signature(&key, m),
                name: key,
                kind: m.kind.into(),
                is_static: m.is_static,
                internal: false,
                from: None,
                release: None,
            })
            .collect();
        items.push(ApiItem {
            name: d.name,
            kind: d.kind.into(),
            signature: d.header.clone(),
            file: file_rel.into(),
            summary: d.header,
            members,
            consumer_implemented: d.kind == "interface",
            ..Default::default()
        });
    }
    items
}

/// The module's Kotlin API: every `.kt` file under its `src/main`.
pub fn module_api(dir: &Path, problems: &mut Vec<(String, String)>) -> Vec<ApiItem> {
    let mut files: Vec<std::path::PathBuf> = ignore::WalkBuilder::new(dir.join("src/main"))
        .build()
        .flatten()
        .map(|e| e.into_path())
        .filter(|p| p.extension().is_some_and(|x| x == "kt"))
        .collect();
    files.sort();
    let mut items = Vec::new();
    for f in files {
        let rel = f
            .strip_prefix(dir)
            .unwrap_or(&f)
            .to_string_lossy()
            .replace('\\', "/");
        match std::fs::read_to_string(&f) {
            Ok(src) => items.extend(items_of(file(&src), &rel)),
            Err(e) => problems.push((rel, e.to_string())),
        }
    }
    crate::api_java::distinct_names(&mut items);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(src: &str) -> Vec<ApiItem> {
        items_of(file(src), "X.kt")
    }

    fn member<'a>(items: &'a [ApiItem], ty: &str, name: &str) -> &'a ApiMember {
        let t = items.iter().find(|i| i.name == ty).unwrap_or_else(|| {
            panic!(
                "no {ty} in {:?}",
                items.iter().map(|i| &i.name).collect::<Vec<_>>()
            )
        });
        t.members
            .iter()
            .find(|m| m.name == name)
            .unwrap_or_else(|| panic!("no {ty}.{name} in {:?}", t.members))
    }

    #[test]
    fn top_level_and_classes() {
        let src = r#"
@file:JvmName("Money")
package com.acme.money

import kotlin.math.abs

/** formats */
fun fmt(amount: Int, sep: String = ".", vararg extra: Int): String = "$" + amount
internal fun hidden() = 1
private val secret = 1
val CURRENCY: String = "USD"
const val LIMIT = 10
fun String.slug(): String {
    return this.lowercase()
}

data class Money(val cents: Long, val currency: String = "USD") {
    fun plus(other: Money): Money = Money(cents + other.cents, currency)
    fun plus(other: Long): Money = Money(cents + other, currency)
    private fun raw() = cents
    val positive: Boolean
        get() = cents > 0
    companion object {
        fun zero(): Money = Money(0)
    }
}

internal class Hidden(val x: Int)
"#;
        let items = api(src);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "fmt",
                "CURRENCY",
                "LIMIT",
                "String.slug",
                "Money.Companion",
                "Money"
            ]
        );
        assert_eq!(
            items[0].signature,
            "fmt(amount: Int, sep?: String, ...extra: Int): String"
        );
        assert_eq!(items[1].signature, "CURRENCY: String");
        let money = items.iter().find(|i| i.name == "Money").unwrap();
        assert_eq!(money.signature, "data class Money");
        let ms: Vec<&str> = money.members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            ms,
            vec![
                "constructor",
                "cents",
                "currency",
                "plus~Money",
                "plus~Long",
                "positive"
            ]
        );
        assert_eq!(
            member(&items, "Money", "constructor").signature,
            "constructor(cents: Long, currency?: String)"
        );
        assert_eq!(
            member(&items, "Money.Companion", "zero").signature,
            "zero(): Money"
        );
    }

    #[test]
    fn interfaces_objects_enums() {
        let src = r#"
interface Pricing {
    fun price(sku: String): Long
    fun discounted(sku: String): Long = price(sku)
    val name: String
}

object Registry : Pricing {
    override fun price(sku: String): Long = 1
    override val name = "registry"
}

enum class Tier(val code: String) {
    FREE("f"),
    PRO("p") {
        override fun label() = "pro"
    };
    open fun label(): String = code
}

sealed class Result<out T> {
    data class Ok<T>(val value: T) : Result<T>()
    object Missing : Result<Nothing>()
}
"#;
        let items = api(src);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Pricing",
                "Registry",
                "Tier",
                "Result.Ok",
                "Result.Missing",
                "Result"
            ]
        );
        assert!(items[0].consumer_implemented);
        assert_eq!(
            member(&items, "Pricing", "price").signature,
            "price(sku: String): Long"
        );
        assert_eq!(
            member(&items, "Pricing", "discounted").signature,
            "discounted?(sku: String): Long"
        );
        assert_eq!(
            member(&items, "Registry", "price").signature,
            "price(sku: String): Long"
        );
        let tier: Vec<&str> = items[2].members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(tier, vec!["constructor", "code", "FREE", "PRO", "label"]);
    }

    #[test]
    fn changes_get_kotlin_verdicts() {
        use crate::api::{diff, BREAKING, FEATURE};
        let v = |old: &str, new: &str| {
            diff(&api(old), &api(new))
                .into_iter()
                .map(|c| (c.name, c.verdict))
                .collect::<Vec<_>>()
        };
        // a function removed: breaking; a parameter with a default added: a feature; without one: breaking
        assert_eq!(
            v("fun a() {}\nfun b() {}\n", "fun a() {}\n"),
            vec![("b".to_string(), BREAKING.to_string())]
        );
        assert_eq!(
            v("fun f(a: Int) {}\n", "fun f(a: Int, b: Int = 1) {}\n"),
            vec![("f".to_string(), FEATURE.to_string())]
        );
        assert_eq!(
            v("fun f(a: Int) {}\n", "fun f(a: Int, b: Int) {}\n"),
            vec![("f".to_string(), BREAKING.to_string())]
        );
        // internal and private aren't API
        assert!(v(
            "internal fun f(a: Int) {}\n",
            "internal fun f(a: Int, b: Int) {}\n"
        )
        .is_empty());
        // an interface: an abstract member added breaks implementers, one with a body doesn't
        assert_eq!(
            v(
                "interface I {\n    fun a()\n}\n",
                "interface I {\n    fun a()\n    fun b()\n}\n"
            ),
            vec![("I.b".to_string(), BREAKING.to_string())]
        );
        assert_eq!(
            v(
                "interface I {\n    fun a()\n}\n",
                "interface I {\n    fun a()\n    fun b() {}\n}\n"
            ),
            vec![("I.b".to_string(), FEATURE.to_string())]
        );
    }
}
