//! The API schema of a component a core env builds (a Python project, a Java module, a crate): the artifact legacy's
//! ExtractSchema task records (`artifacts/schema.json`, an `APISchema` of teambit.semantics/schema), which Bit Cloud's
//! API Reference tab renders. Built from the language's own API reader (`api::core_reader`, the one bitx's API diffs
//! use), each item mapped to the closest schema node: functions to `FunctionLikeSchema`, classes, structs and records
//! to `ClassSchema`, interfaces, Protocols and traits to `InterfaceSchema`, enums to `EnumSchema`, variables and
//! constants to `VariableLikeSchema`, type aliases to `TypeSchema`; doc comments are `DocSchema`s, types
//! `TypeRefSchema`s named as written (the schema's other type nodes are TypeScript's syntax).
//!
//! Signatures are the language's own (`def …`, `public static …`, `pub fn …`). A member's is the way tsserver's
//! quick info writes one, which the reference groups members by: `(method) Money.add(self, other) -> Money` - its
//! kind, its owner, its name and what follows the name in its declaration (the reference shows the part after the
//! name, under "methods"; without the prefix a member isn't listed at all).
//!
//! What the schema's nodes have no field for rides along where legacy's deserializer ignores it (it reads only the
//! fields it knows, so today's reference renders the standard nodes and drops these): `language` on the schema and
//! its module, and on each node a `native` object - the language, its own kind (`struct`, `record`, `protocol`,
//! `variant`, `impl`, `macro`), the declaration as written, decorators and annotations, a variant's fields, the
//! trait an `impl` implements, whether an implementer must write it (docs/api-reference-languages.md: what Bit
//! Cloud's reference would need to show them).
//!
//! Size: Bit Cloud's reference downloads the whole schema and deserializes it in the browser, so it's written
//! compact, the nodes inside a declaration (types, parameters, docs) carry an empty location rather than their
//! declaration's again, and past a size cap (`BITX_API_SCHEMA_MAX_MB`, default 16) members are left out, then
//! parameters and docs - said as the task's warning.

use serde_json::{json, Value};

use crate::api::{ApiItem, ApiMember, ApiParam, ApiReference};

/// The component's `APISchema` (legacy's `APISchema.toObject()`): `component` is its id (`{scope, name, version}`),
/// `main_file` its entry (the module's location), `language` its env's (`python`, `java`, `rust`), `items` its API
/// as its env's reader reads it (files relative to the component's directory, as the reference's "View Code" link
/// takes them).
pub fn api_schema(component: &Value, main_file: &str, language: &str, items: &[ApiItem]) -> Value {
    let root = location(main_file, Some(1));
    let exports: Vec<Value> = items.iter().filter(|i| i.release.as_deref() != Some("internal")).map(|i| item_node(i, language)).collect();
    json!({
        "__schema": "APISchema",
        "location": root,
        "module": { "__schema": "ModuleSchema", "location": root, "exports": exports, "internals": [], "language": language },
        "internals": [],
        "componentId": component,
        "taggedModuleExports": [],
        "language": language,
    })
}

/// bitx's API artifact (`artifacts/api.json`, task `ExtractApi` of teambit.semantics/schema): the API in bitx's own
/// model, as the workspace UI's API tab reads it (`start --next`'s `/api` - the same fields, so a scope UI can render
/// it with the workspace UI's components), with the component's `language` and each item's and member's
/// `reference` (its declaration as written, line, parameters, type, decorators) beside. Format `bitx-api/1`.
pub const API_ARTIFACT: (&str, &str, &str) = ("api", "ExtractApi", "artifacts/api.json");
/// ExtractApi's description in the pipeline report
pub const API_TASK_DESCRIPTION: &str = "extract bitx's api model for a set of components";

/// The `api.json` model (`API_ARTIFACT`): `language` is the component's (`python`, `java`, `rust`, `typescript`,
/// `javascript`).
pub fn api_model(language: &str, main_file: &str, items: &[ApiItem], problems: &[(String, String)]) -> Value {
    let reference = |r: &ApiReference| if r.is_empty() { Value::Null } else { serde_json::to_value(r).unwrap_or(Value::Null) };
    json!({
        "format": "bitx-api/1",
        "language": language,
        "mainFile": main_file,
        "items": items.iter().map(|i| {
            let mut v = json!({
                "name": i.name, "kind": i.kind, "signature": i.signature, "summary": i.summary, "file": i.file, "typeOnly": i.type_only,
                "doc": i.doc, "release": i.release,
                "members": i.members.iter().map(|m| {
                    let mut v = json!({ "name": m.name, "kind": m.kind, "signature": m.signature, "static": m.is_static, "internal": m.internal, "from": m.from, "release": m.release, "doc": m.doc });
                    if !m.reference.is_empty() {
                        v["reference"] = reference(&m.reference);
                    }
                    v
                }).collect::<Vec<_>>(),
            });
            if i.consumer_implemented {
                v["consumerImplemented"] = json!(true);
            }
            if !i.reference.is_empty() {
                v["reference"] = reference(&i.reference);
            }
            v
        }).collect::<Vec<_>>(),
        "problems": problems,
    })
}

/// The two artifacts' files, compact, each within the size cap, and what was left out to fit it.
pub struct Artifacts {
    pub schema: Vec<u8>,
    pub api: Vec<u8>,
    pub warnings: Vec<String>,
}

/// The size cap of each artifact: `BITX_API_SCHEMA_MAX_MB` megabytes (default 16).
fn mb(n: usize) -> String {
    format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
}

pub fn size_cap() -> usize {
    let mb: f64 = std::env::var("BITX_API_SCHEMA_MAX_MB").ok().and_then(|v| v.parse().ok()).filter(|v: &f64| *v > 0.0).unwrap_or(16.0);
    (mb * 1024.0 * 1024.0) as usize
}

/// `api_schema` and `api_model`, written compact; one larger than `cap` bytes is written again with less: its
/// classes', interfaces' and enums' members left out (top-level nodes and their signatures kept), then also
/// functions' parameters and doc comments - each step a warning.
pub fn artifacts(component: &Value, main_file: &str, language: &str, items: &[ApiItem], problems: &[(String, String)], cap: usize) -> Artifacts {
    let mut warnings = Vec::new();
    let mut schema = api_schema(component, main_file, language, items);
    let mut bytes = serde_json::to_vec(&schema).unwrap_or_default();
    for (level, what) in [(1, "members"), (2, "members, parameters and doc comments")] {
        if bytes.len() <= cap {
            break;
        }
        let was = bytes.len();
        for e in schema["module"]["exports"].as_array_mut().into_iter().flatten() {
            slim_node(e, level);
        }
        bytes = serde_json::to_vec(&schema).unwrap_or_default();
        warnings.push(format!("the API schema is {} (over the {} cap, BITX_API_SCHEMA_MAX_MB): written without {what}, {}", mb(was), mb(cap), mb(bytes.len())));
    }
    let (api, more) = model_artifact(language, main_file, items, problems, cap);
    warnings.extend(more);
    Artifacts { schema: bytes, api, warnings }
}

/// `api_model` alone (a component whose schema another extractor writes: JavaScript's), compact, within `cap`
/// bytes as [`artifacts`] fits it: its items' members left out, then their references and docs - each a warning.
pub fn model_artifact(language: &str, main_file: &str, items: &[ApiItem], problems: &[(String, String)], cap: usize) -> (Vec<u8>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut model = api_model(language, main_file, items, problems);
    let mut api = serde_json::to_vec(&model).unwrap_or_default();
    for (level, what) in [(1, "members"), (2, "members, references and doc comments")] {
        if api.len() <= cap {
            break;
        }
        let was = api.len();
        for i in model["items"].as_array_mut().into_iter().flatten() {
            i["members"] = json!([]);
            if level > 1 {
                if let Some(o) = i.as_object_mut() {
                    o.remove("reference");
                }
                i["doc"] = Value::Null;
            }
        }
        api = serde_json::to_vec(&model).unwrap_or_default();
        warnings.push(format!("the API model is {} (over the {} cap, BITX_API_SCHEMA_MAX_MB): written without {what}, {}", mb(was), mb(cap), mb(api.len())));
    }
    (api, warnings)
}

/// A top-level node with less: its members gone (1), also its parameters, doc and `native` (2).
fn slim_node(node: &mut Value, level: u8) {
    if node["members"].is_array() {
        node["members"] = json!([]);
    }
    if level > 1 {
        if node["params"].is_array() {
            node["params"] = json!([]);
        }
        if let Some(o) = node.as_object_mut() {
            o.remove("doc");
            o.remove("native");
        }
    }
}

fn location(file: &str, line: Option<u32>) -> Value {
    json!({ "filePath": file, "line": line.unwrap_or(1), "character": 1 })
}

/// The location of a node inside a declaration (a type, a parameter, a doc comment): empty - the reference reads only
/// its `filePath` (a type's, to key a lookup that then finds nothing of the file), and its declaration has the real one.
fn inner_location() -> Value {
    json!({ "filePath": "", "line": 0, "character": 0 })
}

/// A declaration or value too long to show (a constant's whole literal): its first 200 characters, then `…`.
fn clip(s: &str) -> String {
    const MAX: usize = 200;
    if s.chars().count() <= MAX {
        return s.to_string();
    }
    format!("{}…", s.chars().take(MAX).collect::<String>())
}

/// A file's language where a module mixes them (a Java module's Kotlin files), else the component's.
fn language_of<'a>(file: &str, component: &'a str) -> &'a str {
    if file.ends_with(".kt") || file.ends_with(".kts") {
        "kotlin"
    } else {
        component
    }
}

fn with_doc(mut node: Value, text: Option<&str>) -> Value {
    if let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) {
        node["doc"] = json!({ "__schema": "DocSchema", "location": inner_location(), "raw": text, "comment": text, "tags": [] });
    }
    node
}

/// The node's `native` object: what the language says that the schema's node can't (`extra`: its kind's own fields);
/// its declaration only where it isn't the node's signature already.
fn with_native(mut node: Value, language: &str, kind: &str, r: &ApiReference, declaration: Option<&str>, extra: Value) -> Value {
    let mut native = json!({ "language": language, "kind": kind });
    if let Some(d) = declaration.map(clip) {
        // (not where the signature says it already: an item's own, a member's ending with it - `cents: int`)
        if !node["signature"].as_str().is_some_and(|s| s == d || s.ends_with(&format!(".{d}"))) {
            native["declaration"] = json!(d);
        }
    }
    if !r.decorators.is_empty() {
        native["decorators"] = json!(r.decorators);
    }
    if let (Some(o), Value::Object(x)) = (native.as_object_mut(), extra) {
        o.extend(x);
    }
    node["native"] = native;
    node
}

/// A type as written (a Python forward reference unquoted: `'Money'` is `Money`, which links to it), else `unknown`.
fn type_node(ty: Option<&str>) -> Value {
    let ty = ty.map(str::trim).map(|t| t.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')).or_else(|| t.strip_prefix('"').and_then(|x| x.strip_suffix('"'))).unwrap_or(t));
    match ty.filter(|t| !t.is_empty()) {
        Some(t) => json!({ "__schema": "TypeRefSchema", "location": inner_location(), "name": clip(t) }),
        None => json!({ "__schema": "KeywordTypeSchema", "location": inner_location(), "name": "unknown" }),
    }
}

fn params(ps: &[ApiParam]) -> Vec<Value> {
    ps.iter()
        .map(|p| {
            let mut v = json!({ "__schema": "ParameterSchema", "location": inner_location(), "name": p.name, "type": type_node(p.ty.as_deref()), "isOptional": p.optional, "isSpread": p.rest });
            if let Some(d) = &p.default {
                v["defaultValue"] = json!(clip(d));
            }
            v
        })
        .collect()
}

fn function(name: &str, signature: String, r: &ApiReference, doc: Option<&str>, file: &str, modifiers: &[&str]) -> Value {
    let node = json!({
        "__schema": "FunctionLikeSchema",
        "location": location(file, r.line),
        "signature": signature,
        "name": name,
        "params": params(&r.params),
        "returnType": type_node(r.ty.as_deref()),
        "modifiers": modifiers,
    });
    with_doc(node, doc)
}

/// The declaration as written, else bitx's comparison form (a Rust item's is already its own), clipped.
fn declaration(r: &ApiReference, signature: &str) -> String {
    clip(r.declaration.as_deref().unwrap_or(signature))
}

/// Whether `name` is at `i` of `s` as a whole word (not inside `static`, `self` or `public`).
fn word_at(s: &str, i: usize, name: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    !s[..i].chars().next_back().is_some_and(ident) && !s[i + name.len()..].chars().next().is_some_and(ident)
}

/// Which parameter of a member's declaration is its receiver, left out of its signature.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Receiver {
    /// none (Java, Kotlin: `fun register(cls: Class<*>)` keeps `cls`; a Python static method)
    None,
    /// Rust's `self` forms: `self`, `&self`, `&mut self`, `&'a self`, `mut self: Box<Self>`, `self: Pin<…>`
    Rust,
    /// a Python method's, class method's or property's first parameter (`self`, `cls`, whatever its name)
    PythonFirst,
}

impl Receiver {
    fn of(language: &str, is_static: bool) -> Receiver {
        match language {
            "rust" => Receiver::Rust,
            "python" if !is_static => Receiver::PythonFirst,
            _ => Receiver::None,
        }
    }
}

/// A member's signature as tsserver's quick info writes one, which the reference groups members by:
/// `(kind) Owner.name<what follows the name in its declaration>` - `(method) Money.add(other: &Money) -> Money`,
/// `(property) Money.cents: i64`. The owner by its own name (the reference drops what's before the first dot), the
/// declaration on one line ([`one_line`]) without its receiver ([`split_receiver`]: the reference shows what follows
/// the name's first occurrence, and `f(&self)` would show as `(&sel`); `ty` follows a name its declaration ends with
/// (Java's `public long cents` is `(property) Money.cents: long`).
fn member_signature(kind: &str, owner: &str, name: &str, declaration: &str, ty: Option<&str>, receiver: Receiver) -> String {
    let owner = owner.rsplit("::").next().unwrap_or(owner);
    let owner = owner.rsplit('.').next().unwrap_or(owner);
    match member_rest(name, declaration, receiver) {
        Some((r, _)) if r.is_empty() => format!("({kind}) {owner}.{name}{}", ty.filter(|t| !t.is_empty()).map(|t| format!(": {t}")).unwrap_or_default()),
        Some((r, _)) => format!("({kind}) {owner}.{name}{r}"),
        // (a declaration that doesn't name it - an `impl` - as it is)
        None => format!("({kind}) {owner}.{}", one_line(declaration)),
    }
}

/// What follows `name` in its declaration, on one line, without its receiver - and whether it had one.
fn member_rest(name: &str, declaration: &str, receiver: Receiver) -> Option<(String, bool)> {
    let body = one_line(declaration);
    let i = body.match_indices(name).map(|(i, _)| i).find(|i| word_at(&body, *i, name))?;
    Some(split_receiver(body[i + name.len()..].trim_end(), receiver))
}

/// A declaration on one line: its decorator lines left out, whitespace runs one space, none inside brackets' edges
/// or before a comma, no trailing comma (`def f(\n    self,\n    a,\n)` is `def f(self, a)`).
fn one_line(declaration: &str) -> String {
    let lines: Vec<&str> = declaration.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let body = lines.iter().copied().skip_while(|l| l.starts_with('@') && lines.len() > 1).collect::<Vec<_>>().join(" ");
    let mut out = String::with_capacity(body.len());
    for c in body.chars() {
        let last = out.chars().next_back();
        match c {
            c if c.is_whitespace() => {
                if !matches!(last, None | Some(' ' | '(' | '[' | '<')) {
                    out.push(' ');
                }
            }
            ')' | ']' | ',' => {
                while out.ends_with(' ') {
                    out.pop();
                }
                // (a trailing comma: `a, )` is `a)`)
                if c != ',' && out.ends_with(',') {
                    out.pop();
                }
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

/// The byte index where `s`'s bracket depth comes back below zero, or where `stop` is met at depth 0 - the `>` of
/// `->` (a Rust closure bound's return: `F: Fn(u8) -> u8`) not a bracket.
fn depth_end(s: &str, stop: impl Fn(char) -> bool) -> Option<usize> {
    let mut depth = 0i32;
    let mut prev = '\0';
    for (i, c) in s.char_indices() {
        match c {
            '>' if prev == '-' => {}
            c if depth == 0 && stop(c) => return Some(i),
            '(' | '[' | '<' | '{' => depth += 1,
            ')' | ']' | '>' | '}' => depth -= 1,
            _ => {}
        }
        prev = c;
    }
    None
}

/// The byte index of the first `,` or `)` at depth 0 of `s` (after an opening parenthesis).
fn param_end(s: &str) -> Option<usize> {
    depth_end(s, |c| c == ',' || c == ')')
}

/// Whether a parameter is a Rust receiver: `self`, `&self`, `&mut self`, `&'a self`, `mut self: Box<Self>`,
/// `self: Pin<&mut Self>`, `self : T`.
fn is_rust_receiver(param: &str) -> bool {
    let p = param.trim().trim_start_matches('&').trim_start();
    let p = if p.starts_with('\'') { p.split_once(' ').map(|(_, b)| b).unwrap_or("") } else { p };
    let p = p.strip_prefix("mut ").unwrap_or(p).trim_start();
    p.strip_prefix("self").is_some_and(|r| r.trim().is_empty() || r.trim_start().starts_with(':'))
}

/// `<'a>(&'a self, a: u8) -> X` without its receiver - `<'a>(a: u8) -> X` - and whether it had one (Python's
/// `self, /` goes with it: a positional-only marker with nothing before it).
fn split_receiver(rest: &str, receiver: Receiver) -> (String, bool) {
    if receiver == Receiver::None {
        return (rest.to_string(), false);
    }
    // (generic parameters first: `fn g<'a>(&'a self)`, `fn map<F: Fn(u8) -> u8>(&self, f: F)`)
    let open = match rest.strip_prefix('<') {
        Some(g) => match depth_end(g, |c| c == '>') {
            Some(e) => e + 2,
            None => return (rest.to_string(), false),
        },
        None => 0,
    };
    let Some(inner) = rest[open..].strip_prefix('(') else { return (rest.to_string(), false) };
    let Some(end) = param_end(inner) else { return (rest.to_string(), false) };
    let first = inner[..end].trim();
    let is = match receiver {
        Receiver::Rust => is_rust_receiver(first),
        // (the first parameter, unless there's none or it's `*args`, `/`, `*`)
        _ => !first.is_empty() && !first.starts_with('*') && first != "/",
    };
    if !is {
        return (rest.to_string(), false);
    }
    let mut after = inner[end..].strip_prefix(',').map(str::trim_start).unwrap_or(&inner[end..]);
    if let Some(next) = param_end(after).filter(|e| after[..*e].trim() == "/") {
        after = after[next..].strip_prefix(',').map(str::trim_start).unwrap_or(&after[next..]);
    }
    (format!("{}({after}", &rest[..open]), true)
}

/// A callable member's own kind: `static method` (Java's `static`, Python's `@staticmethod`), `class method`
/// (`@classmethod`), `associated function` (a Rust function without a receiver), else `method`. Its signature's
/// kind stays `method`: the reference renders a member's parameters and return type only in its `methods` group
/// (any other kind is a group of variables: the name and a type); `modifiers` and `native.kind` say which.
fn callable_kind(m: &ApiMember, declaration: &str, language: &str) -> &'static str {
    let decorated = |d: &str| m.reference.decorators.iter().any(|x| x == d) || declaration.lines().any(|l| l.trim() == d);
    if decorated("@classmethod") {
        "class method"
    } else if decorated("@staticmethod") || (m.is_static && language != "rust") {
        "static method"
    } else if language == "rust" && !member_rest(&m.name, declaration, Receiver::Rust).is_some_and(|(_, receiver)| receiver) {
        "associated function"
    } else {
        "method"
    }
}

/// An item's own kind in its language: a Java type's keyword (`record`, `@interface`), a Python Protocol or ABC's
/// `protocol`, a Rust item's as read (`struct`, `trait`, `macro`).
fn native_kind(item: &ApiItem, language: &str) -> String {
    let decl = item.reference.declaration.as_deref().unwrap_or(&item.signature);
    match language {
        "java" | "kotlin" => decl.split_whitespace().find(|w| ["class", "interface", "enum", "record", "@interface", "object"].contains(w)).unwrap_or(&item.kind).to_string(),
        "python" if item.kind == "interface" => "protocol".into(),
        _ => item.kind.clone(),
    }
}

fn item_node(item: &ApiItem, component_language: &str) -> Value {
    let language = language_of(&item.file, component_language);
    let r = &item.reference;
    let loc = location(&item.file, r.line);
    let signature = declaration(r, &item.signature);
    let name = item.name.as_str();
    let visible = || item.members.iter().filter(|m| !m.internal && m.release.as_deref() != Some("internal"));
    let class_members = || -> Vec<Value> { visible().filter_map(|m| class_member(m, &item.file, name, language)).collect() };
    let mut extra = json!({});
    let node = match item.kind.as_str() {
        "function" => function(name, signature, r, None, &item.file, &[]),
        "class" | "struct" => json!({ "__schema": "ClassSchema", "location": loc, "signature": signature, "name": name, "members": class_members() }),
        "interface" | "trait" => json!({ "__schema": "InterfaceSchema", "location": loc, "signature": signature, "name": name, "members": class_members() }),
        // its constants as enum members, then its methods, fields and implemented traits as a class's (the reference
        // lists an enum's members by their signatures' kinds, as a class's)
        "enum" => {
            let mut members: Vec<Value> = visible().filter_map(|m| enum_member(m, &item.file, name, language)).collect();
            members.extend(visible().filter(|m| !is_constant(m)).filter_map(|m| class_member(m, &item.file, name, language)));
            json!({ "__schema": "EnumSchema", "location": loc, "signature": signature, "name": name, "members": members })
        }
        "variable" => json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": signature, "name": name, "type": type_node(r.ty.as_deref()), "isOptional": false }),
        "type" => json!({ "__schema": "TypeSchema", "location": loc, "signature": signature, "name": name, "type": type_node(r.ty.as_deref().or(Some(&item.signature))) }),
        // a macro, a re-export of another package's item, a submodule, a generated item: a variable by its
        // declaration, its kind its type (no schema node is closer; `native.kind` says which)
        _ => {
            if item.kind == "re-export" {
                extra = json!({ "target": item.signature.trim_start_matches("pub use ").trim_start_matches("from ") });
            }
            json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": signature, "name": name, "type": type_node(Some(&item.kind)), "isOptional": false })
        }
    };
    if item.consumer_implemented {
        extra["implementedByConsumers"] = json!(true);
    }
    let node = with_doc(node, item.doc.as_deref());
    with_native(node, language, &native_kind(item, language), r, r.declaration.as_deref(), extra)
}

/// A class's, struct's, interface's or trait's member: its constructor, methods (required or provided), getters,
/// properties and fields - and a Rust type's implemented traits.
fn class_member(m: &ApiMember, file: &str, owner: &str, language: &str) -> Option<Value> {
    let r = &m.reference;
    let loc = location(file, r.line);
    let decl = declaration(r, &m.signature);
    // (an interface's or trait's member implementers must write; a Protocol's or interface's optional one: `name?`)
    let required = m.kind == "required";
    let mut extra = json!({});
    // (a Python static method's first parameter is its own: not a receiver)
    let receiver = Receiver::of(language, m.kind.contains("method") && callable_kind(m, &decl, language) == "static method");
    let sig = |kind: &str| member_signature(kind, owner, &m.name, &decl, r.ty.as_deref(), receiver);
    let mut own_kind: &str = &m.kind;
    let node = match m.kind.as_str() {
        "constructor" => {
            // (`constructor(…)`: its summary shows what follows the word - the parameters as declared)
            let line = one_line(&decl);
            let ps = split_receiver(line.find('(').map(|i| &line[i..]).unwrap_or("()"), receiver).0;
            json!({
                "__schema": "ConstructorSchema",
                "location": loc,
                "signature": format!("constructor{ps}"),
                "name": "constructor",
                "params": params(&r.params),
                "returnType": { "__schema": "ThisTypeSchema", "location": inner_location(), "name": owner },
                "modifiers": [],
            })
        }
        "method" | "required" if m.signature.contains('(') => {
            let own = callable_kind(m, &decl, language);
            own_kind = own;
            function(&m.name, sig("method"), r, None, file, match own {
                "method" => &[],
                "class method" => &["static", "classmethod"],
                _ => &["static"],
            })
        }
        "getter" => json!({ "__schema": "GetAccessorSchema", "location": loc, "signature": sig("getter"), "name": m.name, "type": type_node(r.ty.as_deref()) }),
        // `impl Trait for Type`: the trait, as its type
        "impl" => {
            let tr = m.name.trim_start_matches("impl ");
            extra = json!({ "trait": tr });
            json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": format!("(impl) {}.{decl}", owner.rsplit("::").next().unwrap_or(owner)), "name": m.name, "type": type_node(Some(tr)), "isOptional": false })
        }
        // a Rust trait's associated type or const
        "type" | "const" | "required" => json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": sig(if decl.starts_with("type ") { "type" } else { "const" }), "name": m.name, "type": type_node(r.ty.as_deref()), "isOptional": !required }),
        _ => json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": sig("property"), "name": m.name, "type": type_node(r.ty.as_deref()), "isOptional": m.signature.split(':').next().is_some_and(|n| n.ends_with('?')) }),
    };
    if required {
        extra["required"] = json!(true);
    }
    if m.is_static {
        extra["static"] = json!(true);
    }
    let node = with_doc(node, m.doc.as_deref());
    Some(with_native(node, language, own_kind, r, Some(&decl), extra))
}

/// A Rust variant, a Java enum's constant or a Python enum's member (a property with no type of its own).
fn is_constant(m: &ApiMember) -> bool {
    matches!(m.kind.as_str(), "variant" | "member") || (m.kind == "property" && m.reference.ty.is_none())
}

/// An enum's constant (`is_constant`); anything else on it: none. A Rust variant's fields (`A(u8)`, `B { x: u32 }`)
/// are in its `native.fields`: an enum member has a value, not fields.
fn enum_member(m: &ApiMember, file: &str, owner: &str, language: &str) -> Option<Value> {
    if !is_constant(m) {
        return None;
    }
    let r = &m.reference;
    let loc = location(file, r.line);
    let mut node = json!({ "__schema": "EnumMemberSchema", "location": loc, "signature": member_signature("enum member", owner, &m.name, &clip(&m.signature), None, Receiver::None), "name": m.name });
    let mut extra = json!({});
    if let Some((_, value)) = m.signature.split_once(" = ") {
        node["value"] = json!(clip(value.trim()));
    } else if let Some(fields) = m.signature.strip_prefix(m.name.as_str()).map(str::trim).filter(|f| f.starts_with('(') || f.starts_with('{')) {
        extra = json!({ "fields": clip(fields) });
    }
    if m.kind == "variant" {
        // (a `#[non_exhaustive]` enum's variants are `member`s: matches elsewhere can't be exhaustive)
        extra["exhaustive"] = json!(true);
    }
    let node = with_doc(node, m.doc.as_deref());
    Some(with_native(node, language, if language == "rust" { "variant" } else { "constant" }, r, r.declaration.as_deref(), extra))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("bitx-api-schema-{}", uuid::Uuid::new_v4().simple()));
        for (f, src) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        }
        dir
    }

    fn id() -> Value {
        json!({ "scope": "org.scope", "name": "money", "version": "1.0.0" })
    }

    fn export<'a>(schema: &'a Value, name: &str) -> &'a Value {
        schema["module"]["exports"].as_array().unwrap().iter().find(|e| e["name"] == name).unwrap_or_else(|| panic!("no export {name}: {schema:#}"))
    }

    fn member<'a>(node: &'a Value, name: &str) -> &'a Value {
        node["members"].as_array().unwrap().iter().find(|e| e["name"] == name).unwrap_or_else(|| panic!("no member {name}: {node:#}"))
    }

    /// What every node needs to deserialize with legacy's `fromObject` (`SchemaRegistry`): its `__schema` and
    /// location, the lists and type nodes its class maps over.
    fn assert_well_formed(node: &Value) {
        let kind = node["__schema"].as_str().unwrap_or_else(|| panic!("no __schema: {node:#}"));
        assert!(node["location"]["filePath"].is_string() && node["location"]["line"].is_u64(), "{node:#}");
        match kind {
            "FunctionLikeSchema" | "ConstructorSchema" => {
                assert!(node["params"].is_array() && node["returnType"].is_object() && node["signature"].is_string(), "{node:#}");
                node["params"].as_array().unwrap().iter().for_each(assert_well_formed);
                assert_well_formed(&node["returnType"]);
            }
            "ParameterSchema" | "VariableLikeSchema" | "GetAccessorSchema" | "TypeSchema" => assert_well_formed(&node["type"]),
            "ClassSchema" | "InterfaceSchema" | "EnumSchema" => node["members"].as_array().unwrap_or_else(|| panic!("no members: {node:#}")).iter().for_each(assert_well_formed),
            "ModuleSchema" => node["exports"].as_array().unwrap().iter().chain(node["internals"].as_array().unwrap()).for_each(assert_well_formed),
            "TypeRefSchema" | "KeywordTypeSchema" | "ThisTypeSchema" | "EnumMemberSchema" => assert!(node["name"].is_string(), "{node:#}"),
            other => panic!("a node legacy's reference doesn't render: {other}"),
        }
        if !node["doc"].is_null() {
            assert_eq!(node["doc"]["__schema"], "DocSchema");
            assert!(node["doc"]["tags"].is_array());
        }
    }

    /// (`BITX_SCHEMA_DUMP=<dir>`: each case's schema written there, to check with legacy's deserializer)
    fn assert_schema(schema: &Value) {
        if let Ok(dir) = std::env::var("BITX_SCHEMA_DUMP") {
            let lang = schema["location"]["filePath"].as_str().unwrap().rsplit('.').next().unwrap().to_string();
            std::fs::write(std::path::Path::new(&dir).join(format!("{lang}.schema.json")), crate::json::stringify_indent(schema, 2).unwrap()).unwrap();
        }
        assert_eq!(schema["__schema"], "APISchema");
        assert_eq!(schema["componentId"], id());
        assert!(schema["internals"].is_array() && schema["taggedModuleExports"].is_array());
        assert_well_formed(&schema["module"]);
    }

    #[test]
    fn a_python_projects_schema() {
        let dir = project(&[(
            "src/money/__init__.py",
            "\"\"\"Money.\"\"\"\nfrom dataclasses import dataclass\nfrom enum import Enum\nfrom typing import Protocol\n\nCURRENCY: str = 'USD'\n\nclass Color(Enum):\n    RED = 1\n\n@dataclass\nclass Money:\n    \"\"\"An amount.\"\"\"\n    cents: int\n    currency: str = 'USD'\n\n    def add(self, other: 'Money') -> 'Money':\n        \"\"\"Adds.\"\"\"\n        return self\n\n    @property\n    def dollars(self) -> float:\n        return 0.0\n\n    def _raw(self):\n        return 1\n\nclass Pricing(Protocol):\n    def price(self, sku: str) -> int: ...\n\ndef fmt(amount: int, *args, sep: str = '.', **kw) -> str:\n    \"\"\"Formats an amount.\"\"\"\n    return ''\n",
        )]);
        let mut problems = Vec::new();
        let items = crate::api_python::project_api(&dir, "src/money/__init__.py", &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        if problems.iter().any(|(_, w)| w.contains("isn't installed")) {
            eprintln!("skipped: no Python on this machine");
            return;
        }
        let schema = api_schema(&id(), "src/money/__init__.py", "python", &items);
        assert_schema(&schema);
        let fmt = export(&schema, "fmt");
        assert_eq!(fmt["__schema"], "FunctionLikeSchema");
        assert_eq!(fmt["signature"], "def fmt(amount: int, *args, sep: str='.', **kw) -> str");
        assert_eq!(fmt["doc"]["comment"], "Formats an amount.");
        assert_eq!(fmt["returnType"]["name"], "str");
        let ps: Vec<(&str, bool, bool, Option<&str>)> = fmt["params"].as_array().unwrap().iter().map(|p| (p["name"].as_str().unwrap(), p["isOptional"].as_bool().unwrap(), p["isSpread"].as_bool().unwrap(), p["defaultValue"].as_str())).collect();
        assert_eq!(ps, vec![("amount", false, false, None), ("*args", false, true, None), ("sep", true, false, Some("'.'")), ("**kw", false, true, None)]);
        let money = export(&schema, "Money");
        assert_eq!((money["__schema"].as_str(), money["signature"].as_str(), money["doc"]["comment"].as_str()), (Some("ClassSchema"), Some("@dataclass\nclass Money"), Some("An amount.")));
        assert_eq!(member(money, "constructor")["__schema"], "ConstructorSchema");
        assert_eq!(member(money, "constructor")["params"][1]["defaultValue"], "'USD'");
        assert_eq!(member(money, "add")["signature"], "(method) Money.add(other: 'Money') -> 'Money'");
        // (the forward reference unquoted: it links to the class)
        assert_eq!(member(money, "add")["returnType"]["name"], "Money");
        assert_eq!(member(money, "constructor")["signature"], "constructor(cents: int, currency: str = 'USD')");
        assert_eq!(member(money, "dollars")["signature"], "(getter) Money.dollars() -> float");
        assert_eq!(member(money, "dollars")["__schema"], "GetAccessorSchema");
        assert_eq!(member(money, "cents")["__schema"], "VariableLikeSchema");
        // (`_raw`: internal, as in the API diffs)
        assert!(money["members"].as_array().unwrap().iter().all(|m| m["name"] != "_raw"));
        assert_eq!(export(&schema, "Pricing")["__schema"], "InterfaceSchema");
        assert_eq!(member(export(&schema, "Pricing"), "price")["__schema"], "FunctionLikeSchema");
        let color = export(&schema, "Color");
        assert_eq!((color["__schema"].as_str(), member(color, "RED")["__schema"].as_str(), member(color, "RED")["value"].as_str()), (Some("EnumSchema"), Some("EnumMemberSchema"), Some("1")));
        assert_eq!((export(&schema, "CURRENCY")["__schema"].as_str(), export(&schema, "CURRENCY")["type"]["name"].as_str()), (Some("VariableLikeSchema"), Some("str")));
        // what the nodes have no field for, where the deserializer ignores it
        assert_eq!((schema["language"].as_str(), schema["module"]["language"].as_str()), (Some("python"), Some("python")));
        assert_eq!(money["native"]["decorators"], json!(["@dataclass"]));
        assert_eq!(member(money, "dollars")["native"]["decorators"], json!(["@property"]));
        assert_eq!((export(&schema, "Pricing")["native"]["kind"].as_str(), export(&schema, "Pricing")["native"]["implementedByConsumers"].as_bool()), (Some("protocol"), Some(true)));
    }

    #[test]
    fn a_java_modules_schema() {
        let dir = project(&[
            (
                "src/main/java/org/acme/money/Money.java",
                "package org.acme.money;\n\n/**\n * An amount of money.\n */\npublic final class Money implements Comparable<Money> {\n    /** The cents. */\n    public final long cents;\n    private int hidden;\n\n    public Money(long cents) { this.cents = cents; }\n\n    /**\n     * Adds two amounts.\n     * @param other the other\n     */\n    public Money add(Money other) { return this; }\n\n    public static String fmt(long cents, String... parts) { return \"\"; }\n\n    @Override\n    public int compareTo(Money o) { return 0; }\n}\n",
            ),
            ("src/main/java/org/acme/money/Pricing.java", "package org.acme.money;\n\n/** Prices. */\npublic interface Pricing {\n    int price(String sku);\n    default int discount() { return 0; }\n}\n"),
            ("src/main/java/org/acme/money/Currency.java", "package org.acme.money;\n\npublic enum Currency {\n    /** Dollars. */\n    USD,\n    EUR;\n\n    public String code() { return name(); }\n}\n"),
            ("src/main/java/org/acme/money/Range.java", "package org.acme.money;\n\npublic record Range(long from, long to) {}\n"),
        ]);
        let mut problems = Vec::new();
        let items = crate::api_java::module_api(&dir, &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(problems.is_empty(), "{problems:?}");
        let schema = api_schema(&id(), "src/main/java/org/acme/money/Money.java", "java", &items);
        assert_schema(&schema);
        let money = export(&schema, "Money");
        assert_eq!(money["__schema"], "ClassSchema");
        assert_eq!(money["signature"], "public final class Money implements Comparable<Money>");
        assert_eq!(money["doc"]["comment"], "An amount of money.");
        assert_eq!(money["location"], json!({ "filePath": "src/main/java/org/acme/money/Money.java", "line": 6, "character": 1 }));
        let add = member(money, "add");
        assert_eq!((add["__schema"].as_str(), add["signature"].as_str()), (Some("FunctionLikeSchema"), Some("(method) Money.add(Money other)")));
        assert_eq!(add["doc"]["comment"], "Adds two amounts.\n@param other the other");
        assert_eq!(add["returnType"]["name"], "Money");
        let fmt = member(money, "fmt");
        assert_eq!(fmt["signature"], "(method) Money.fmt(long cents, String... parts)");
        assert_eq!(fmt["modifiers"], json!(["static"]));
        assert_eq!(fmt["params"][1]["isSpread"], true);
        assert_eq!((member(money, "constructor")["__schema"].as_str(), member(money, "constructor")["signature"].as_str()), (Some("ConstructorSchema"), Some("constructor(long cents)")));
        let cents = member(money, "cents");
        assert_eq!((cents["__schema"].as_str(), cents["signature"].as_str(), cents["doc"]["comment"].as_str()), (Some("VariableLikeSchema"), Some("(property) Money.cents: long"), Some("The cents.")));
        assert!(money["members"].as_array().unwrap().iter().all(|m| m["name"] != "hidden"));
        let pricing = export(&schema, "Pricing");
        assert_eq!((pricing["__schema"].as_str(), pricing["doc"]["comment"].as_str()), (Some("InterfaceSchema"), Some("Prices.")));
        assert_eq!(member(pricing, "price")["signature"], "(method) Pricing.price(String sku)");
        let currency = export(&schema, "Currency");
        assert_eq!(currency["__schema"], "EnumSchema");
        let consts: Vec<&str> = currency["members"].as_array().unwrap().iter().filter(|m| m["__schema"] == "EnumMemberSchema").map(|m| m["name"].as_str().unwrap()).collect();
        assert_eq!(consts, vec!["USD", "EUR"]);
        assert_eq!(member(currency, "USD")["doc"]["comment"], "Dollars.");
        let range = export(&schema, "Range");
        assert_eq!((range["__schema"].as_str(), range["signature"].as_str()), (Some("ClassSchema"), Some("public record Range(long from, long to)")));
        assert_eq!(range["native"]["kind"], "record");
        assert_eq!(member(money, "compareTo")["native"]["decorators"], json!(["@Override"]));
        // an enum's methods: listed after its constants
        assert_eq!(member(currency, "code")["__schema"], "FunctionLikeSchema");
    }

    #[test]
    fn a_crates_schema() {
        let dir = project(&[
            (
                "src/lib.rs",
                "//! Money.\n\n/// An amount of money.\n#[derive(Debug)]\npub struct Money {\n    /// The cents.\n    pub cents: i64,\n    secret: u8,\n}\n\nimpl Money {\n    /// Adds two amounts.\n    pub fn add(&self, other: &Money) -> Money { Money { cents: self.cents + other.cents, secret: 0 } }\n    fn private(&self) {}\n}\n\n/// Formats cents.\npub fn fmt(cents: i64, sep: char) -> String { String::new() }\n\n/// Currencies.\npub enum Currency {\n    /// Dollars.\n    Usd,\n    Eur = 5,\n}\n\n/// Prices.\npub trait Pricing {\n    /// The price.\n    fn price(&self, sku: &str) -> u64;\n    fn discount(&self) -> u64 { 0 }\n}\n\npub type Cents = i64;\npub const MAX: i64 = 10;\n\npub mod net {\n    /// Sends.\n    pub fn send() {}\n    pub enum Kind { A(u8), B { x: u32 } }\n    impl Kind { pub fn kind(&self) -> u8 { 0 } }\n}\n\n#[macro_export]\nmacro_rules! join { () => {}; }\n",
            ),
        ]);
        let mut problems = Vec::new();
        let items = crate::api_rust::crate_api(&dir, "src/lib.rs", &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(problems.is_empty(), "{problems:?}");
        let schema = api_schema(&id(), "src/lib.rs", "rust", &items);
        assert_schema(&schema);
        let money = export(&schema, "Money");
        assert_eq!((money["__schema"].as_str(), money["signature"].as_str(), money["doc"]["comment"].as_str()), (Some("ClassSchema"), Some("struct Money { .. }"), Some("An amount of money.")));
        let cents = member(money, "cents");
        assert_eq!((cents["__schema"].as_str(), cents["type"]["name"].as_str(), cents["doc"]["comment"].as_str()), (Some("VariableLikeSchema"), Some("i64"), Some("The cents.")));
        let add = member(money, "add");
        assert_eq!((add["__schema"].as_str(), add["signature"].as_str(), add["doc"]["comment"].as_str()), (Some("FunctionLikeSchema"), Some("(method) Money.add(other: &Money) -> Money"), Some("Adds two amounts.")));
        assert_eq!(add["params"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect::<Vec<_>>(), vec!["other"]);
        assert!(money["members"].as_array().unwrap().iter().all(|m| m["name"] != "private" && m["name"] != "secret"));
        let fmt = export(&schema, "fmt");
        assert_eq!((fmt["signature"].as_str(), fmt["returnType"]["name"].as_str(), fmt["doc"]["comment"].as_str()), (Some("fn fmt(cents: i64, sep: char) -> String"), Some("String"), Some("Formats cents.")));
        let currency = export(&schema, "Currency");
        assert_eq!(currency["__schema"], "EnumSchema");
        assert_eq!(member(currency, "Usd")["doc"]["comment"], "Dollars.");
        assert_eq!(member(currency, "Eur")["value"], "5");
        let pricing = export(&schema, "Pricing");
        assert_eq!((pricing["__schema"].as_str(), member(pricing, "price")["doc"]["comment"].as_str()), (Some("InterfaceSchema"), Some("The price.")));
        assert_eq!(member(pricing, "discount")["__schema"], "FunctionLikeSchema");
        assert_eq!((export(&schema, "Cents")["__schema"].as_str(), export(&schema, "Cents")["type"]["name"].as_str()), (Some("TypeSchema"), Some("i64")));
        assert_eq!(export(&schema, "MAX")["__schema"], "VariableLikeSchema");
        // (a module's item by its path: names stay distinct)
        let send = export(&schema, "net::send");
        assert_eq!((send["doc"]["comment"].as_str(), send["returnType"]["name"].as_str()), (Some("Sends."), Some("()")));
        assert_eq!(member(export(&schema, "Currency"), "Eur")["signature"], "(enum member) Currency.Eur = 5");
        // a data variant's fields, an implemented trait, a required trait method: in `native`
        let kind = export(&schema, "net::Kind");
        assert_eq!((member(kind, "A")["native"]["kind"].as_str(), member(kind, "A")["native"]["fields"].as_str()), (Some("variant"), Some("(u8)")));
        assert_eq!(member(kind, "kind")["__schema"], "FunctionLikeSchema");
        assert_eq!((member(money, "impl Debug")["native"]["kind"].as_str(), member(money, "impl Debug")["native"]["trait"].as_str()), (Some("impl"), Some("Debug")));
        assert_eq!(member(pricing, "price")["native"]["required"], true);
        assert!(member(pricing, "discount")["native"]["required"].is_null());
        assert_eq!(export(&schema, "join")["native"]["kind"], "macro");

        // bitx's own model (`api.json`): the workspace UI's API tab's fields, the reference beside
        let model = api_model("rust", "src/lib.rs", &items, &[]);
        assert_eq!((model["format"].as_str(), model["language"].as_str(), model["mainFile"].as_str()), (Some("bitx-api/1"), Some("rust"), Some("src/lib.rs")));
        let item = model["items"].as_array().unwrap().iter().find(|i| i["name"] == "Money").unwrap();
        assert_eq!((item["kind"].as_str(), item["doc"].as_str(), item["typeOnly"].as_bool()), (Some("struct"), Some("An amount of money."), Some(false)));
        let add = item["members"].as_array().unwrap().iter().find(|m| m["name"] == "add").unwrap();
        assert_eq!((add["signature"].as_str(), add["static"].as_bool(), add["doc"].as_str()), (Some("fn add(&self, other: &Money) -> Money"), Some(false), Some("Adds two amounts.")));
        assert_eq!(add["reference"]["params"][0]["name"], "other");
    }

    /// Members by short names: the reference's summary is the part of the signature after its name (`.split(name)[1]`),
    /// so a member's signature names it once, right after its owner - not inside `self`, `long` or `static`.
    #[test]
    fn short_member_names() {
        let dir = project(&[("src/lib.rs", "pub struct S;\nimpl S {\n    pub fn f(&self) {}\n    pub fn i(&self, s: &str) -> u8 { 0 }\n}\n")]);
        let mut problems = Vec::new();
        let items = crate::api_rust::crate_api(&dir, "src/lib.rs", &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        let schema = api_schema(&id(), "src/lib.rs", "rust", &items);
        assert_schema(&schema);
        let s = export(&schema, "S");
        // (`f(&self)` would show as `(&sel`: receivers are left out, the declaration keeps them)
        assert_eq!(member(s, "f")["signature"], "(method) S.f()");
        assert_eq!(member(s, "f")["native"]["declaration"], "fn f(&self)");
        assert_eq!(member(s, "i")["signature"], "(method) S.i(s: &str) -> u8");
        let summary = |sig: &str, name: &str| sig.split_once(") ").unwrap().1.split_once('.').unwrap().1.split(name).nth(1).unwrap().to_string();
        assert_eq!(summary(member(s, "f")["signature"].as_str().unwrap(), "f"), "()");
        assert_eq!(summary(member(s, "i")["signature"].as_str().unwrap(), "i"), "(s: &str) -> u8");

        let dir = project(&[("src/main/java/x/Foo.java", "package x;\n\npublic class Foo {\n    public static Foo at(int i) { return null; }\n    public long l() { return 0; }\n    public int at;\n}\n")]);
        let mut problems = Vec::new();
        let items = crate::api_java::module_api(&dir, &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        let schema = api_schema(&id(), "src/main/java/x/Foo.java", "java", &items);
        assert_schema(&schema);
        let foo = export(&schema, "Foo");
        let sigs: Vec<&str> = foo["members"].as_array().unwrap().iter().map(|m| m["signature"].as_str().unwrap()).collect();
        assert!(sigs.contains(&"(method) Foo.at(int i)"), "{sigs:?}");
        assert!(sigs.contains(&"(method) Foo.l()"), "{sigs:?}");
        assert!(sigs.contains(&"(property) Foo.at: int"), "{sigs:?}");
        assert_eq!(summary("(method) Foo.l()", "l"), "()");
        // (the declaration as written stays in `native`: the reference shows it once it reads it)
        let l = foo["members"].as_array().unwrap().iter().find(|m| m["name"] == "l").unwrap();
        assert_eq!(l["native"]["declaration"], "public long l()");
    }

    #[test]
    fn member_signatures() {
        assert_eq!(member_signature("method", "a::b::S", "new", "pub fn new() -> Self", None, Receiver::Rust), "(method) S.new() -> Self");
        assert_eq!(member_signature("getter", "Money", "dollars", "@property\ndef dollars(self) -> float", None, Receiver::PythonFirst), "(getter) Money.dollars() -> float");
        assert_eq!(member_signature("property", "Money", "cents", "public final long cents", Some("long"), Receiver::None), "(property) Money.cents: long");
        assert_eq!(member_signature("method", "X", "self_", "def self_(self)", None, Receiver::PythonFirst), "(method) X.self_()");
        assert_eq!(member_signature("method", "X", "e", "def e(self, n: int) -> int", None, Receiver::PythonFirst), "(method) X.e(n: int) -> int");
        assert_eq!(member_signature("method", "X", "l", "fn l(&'a mut self) -> u8", None, Receiver::Rust), "(method) X.l() -> u8");
        assert_eq!(member_signature("method", "X", "c", "def c(cls)", None, Receiver::PythonFirst), "(method) X.c()");
    }

    /// A long constant: its value clipped in its declaration, the declaration not repeated in `native`.
    #[test]
    fn long_values_are_clipped() {
        let long = format!("'{}'", "x".repeat(5000));
        let dir = project(&[("src/m/__init__.py", &format!("TABLE: str = {long}\n\ndef f(a: str = {long}) -> str:\n    return a\n"))]);
        let mut problems = Vec::new();
        let items = crate::api_python::project_api(&dir, "src/m/__init__.py", &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        if problems.iter().any(|(_, w)| w.contains("isn't installed")) {
            eprintln!("skipped: no Python on this machine");
            return;
        }
        let schema = api_schema(&id(), "src/m/__init__.py", "python", &items);
        assert_schema(&schema);
        let table = export(&schema, "TABLE");
        let sig = table["signature"].as_str().unwrap();
        assert!(sig.starts_with("TABLE: str = 'xxx") && sig.ends_with('…') && sig.chars().count() <= 201, "{sig}");
        assert!(table["native"]["declaration"].is_null(), "{table:#}");
        let f = export(&schema, "f");
        assert!(f["signature"].as_str().unwrap().chars().count() <= 201);
        assert!(f["params"][0]["defaultValue"].as_str().unwrap().ends_with('…'));
        assert!(serde_json::to_vec(&schema).unwrap().len() < 4000);
    }

    /// A large package (1500 classes of 60 members): its artifacts compact, then capped - members left out, then
    /// parameters and docs, each said.
    #[test]
    fn a_large_packages_artifacts() {
        let member = |c: usize, m: usize| ApiMember {
            name: format!("method{m}"),
            kind: "method".into(),
            signature: format!("public Result{c} method{m}(Request{c} request, int count)"),
            doc: Some(format!("Does thing {m} of class {c}, with a doc comment of a typical length.")),
            reference: ApiReference {
                declaration: Some(format!("public Result{c} method{m}(Request{c} request, int count)")),
                line: Some(m as u32 + 10),
                params: vec![ApiParam { name: "request".into(), ty: Some(format!("Request{c}")), ..Default::default() }, ApiParam { name: "count".into(), ty: Some("int".into()), ..Default::default() }],
                ty: Some(format!("Result{c}")),
                ..Default::default()
            },
            ..Default::default()
        };
        let items: Vec<ApiItem> = (0..1500)
            .map(|c| ApiItem {
                name: format!("Class{c}"),
                kind: "class".into(),
                signature: format!("public final class Class{c}"),
                file: format!("src/main/java/org/acme/big/Class{c}.java"),
                summary: format!("Class{c}"),
                doc: Some(format!("Class {c}.")),
                members: (0..60).map(|m| member(c, m)).collect(),
                reference: ApiReference { declaration: Some(format!("public final class Class{c}")), line: Some(3), ..Default::default() },
                ..Default::default()
            })
            .collect();
        let mb = |n: usize| n as f64 / 1024.0 / 1024.0;
        let full = artifacts(&id(), "src/main/java/org/acme/big/Class0.java", "java", &items, &[], usize::MAX);
        eprintln!("1500x60, compact: schema.json {:.1} MB, api.json {:.1} MB", mb(full.schema.len()), mb(full.api.len()));
        assert!(full.warnings.is_empty());
        assert!(!full.schema.starts_with(b"{\n"), "compact");
        // over the cap: members left out
        let capped = artifacts(&id(), "src/main/java/org/acme/big/Class0.java", "java", &items, &[], 16 * 1024 * 1024);
        eprintln!("capped at 16 MB: schema.json {:.2} MB, api.json {:.2} MB, {:?}", mb(capped.schema.len()), mb(capped.api.len()), capped.warnings);
        assert!(capped.schema.len() <= 16 * 1024 * 1024 && capped.api.len() <= 16 * 1024 * 1024);
        assert_eq!(capped.warnings.len(), 2, "{:?}", capped.warnings);
        assert!(capped.warnings[0].contains("written without members"), "{:?}", capped.warnings);
        let schema: Value = serde_json::from_slice(&capped.schema).unwrap();
        assert_schema(&schema);
        assert_eq!(schema["module"]["exports"].as_array().unwrap().len(), 1500);
        assert_eq!(export(&schema, "Class7")["signature"], "public final class Class7");
        assert!(export(&schema, "Class7")["members"].as_array().unwrap().is_empty());
        // a tiny cap: parameters and docs left out too
        let tiny = artifacts(&id(), "src/main/java/org/acme/big/Class0.java", "java", &items[..20], &[], 1024);
        assert!(tiny.warnings.iter().any(|w| w.contains("members, parameters and doc comments")), "{:?}", tiny.warnings);
        let schema: Value = serde_json::from_slice(&tiny.schema).unwrap();
        assert!(export(&schema, "Class7")["doc"].is_null() && export(&schema, "Class7")["native"].is_null());
        let model: Value = serde_json::from_slice(&tiny.api).unwrap();
        assert!(model["items"][0]["reference"].is_null() && model["items"][0]["doc"].is_null());
    }

    /// The JS path's model (`api.json` of a TypeScript component): the TS reader's API in the same format.
    #[test]
    fn a_typescript_components_model() {
        let dir = project(&[("index.ts", "/** Formats. */\nexport function fmt(cents: number, sep?: string): string { return ''; }\nexport class Money {\n  constructor(public cents: number) {}\n  add(other: Money): Money { return this; }\n}\n")]);
        let api = crate::api::package_api("org.scope/money", &dir, "index.ts");
        let _ = std::fs::remove_dir_all(&dir);
        let (bytes, warnings) = model_artifact("typescript", &api.main_file, &api.items, &api.problems, size_cap());
        assert!(warnings.is_empty(), "{warnings:?}");
        let model: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!((model["format"].as_str(), model["language"].as_str()), (Some("bitx-api/1"), Some("typescript")));
        let fmt = model["items"].as_array().unwrap().iter().find(|i| i["name"] == "fmt").unwrap_or_else(|| panic!("{model:#}"));
        assert_eq!((fmt["kind"].as_str(), fmt["signature"].as_str()), (Some("function"), Some("function fmt(cents: number, sep?: string): string")));
        let money = model["items"].as_array().unwrap().iter().find(|i| i["name"] == "Money").unwrap();
        assert!(money["members"].as_array().unwrap().iter().any(|m| m["name"] == "add"), "{money:#}");
    }

    /// A doc comment changed, nothing else: no API change in any language (docs and references ride along, the
    /// verdicts compare signatures).
    #[test]
    fn doc_only_changes_keep_verdicts() {
        let read = |lang: &str, src: &str| -> Option<Vec<ApiItem>> {
            let (file, main) = match lang {
                "ts" => ("index.ts", "index.ts"),
                "py" => ("src/m/__init__.py", "src/m/__init__.py"),
                _ => ("src/lib.rs", "src/lib.rs"),
            };
            let dir = project(&[(file, src)]);
            let mut problems = Vec::new();
            let items = match lang {
                "ts" => crate::api::package_api("x", &dir, main).items,
                "py" => crate::api_python::project_api(&dir, main, &mut problems),
                _ => crate::api_rust::crate_api(&dir, main, &mut problems),
            };
            let _ = std::fs::remove_dir_all(&dir);
            if problems.iter().any(|(_, w)| w.contains("isn't installed")) {
                return None;
            }
            assert!(!items.is_empty(), "{lang}: {problems:?}");
            Some(items)
        };
        let cases = [
            ("ts", "/** Old. */\nexport function f(a: number): string { return ''; }\nexport class C {\n  /** Old. */\n  m(): void {}\n}\n", "/** New, longer. */\nexport function f(a: number): string { return ''; }\nexport class C {\n  /** New. */\n  m(): void {}\n}\n"),
            ("py", "def f(a: int) -> str:\n    \"\"\"Old.\"\"\"\n    return ''\n\nclass C:\n    def m(self) -> None:\n        \"\"\"Old.\"\"\"\n", "def f(a: int) -> str:\n    \"\"\"New, longer.\"\"\"\n    return ''\n\nclass C:\n    def m(self) -> None:\n        \"\"\"New.\"\"\"\n"),
            ("rs", "/// Old.\npub fn f(a: i64) -> String { String::new() }\npub struct C;\nimpl C {\n    /// Old.\n    pub fn m(&self) {}\n}\n", "/// New, longer.\npub fn f(a: i64) -> String { String::new() }\npub struct C;\nimpl C {\n    /// New.\n    pub fn m(&self) {}\n}\n"),
        ];
        for (lang, old, new) in cases {
            let (Some(old), Some(new)) = (read(lang, old), read(lang, new)) else {
                eprintln!("{lang}: skipped, no interpreter");
                continue;
            };
            let changes = crate::api::diff(&old, &new);
            assert!(changes.is_empty(), "{lang}: {changes:?}");
        }
    }

    #[test]
    fn receivers_are_left_out() {
        use Receiver::{None as Keep, PythonFirst as Py, Rust};
        for (receiver, name, decl, want) in [
            (Rust, "a", "fn a(self)", "(method) X.a()"),
            (Rust, "a", "fn a(&mut self, n: u8)", "(method) X.a(n: u8)"),
            (Rust, "a", "fn a(&'a self) -> &'a str", "(method) X.a() -> &'a str"),
            (Rust, "a", "fn a(&'a mut self)", "(method) X.a()"),
            (Rust, "a", "fn a(mut self: Box<Self>, n: u8)", "(method) X.a(n: u8)"),
            (Rust, "a", "fn a(self: Pin<&mut Self>)", "(method) X.a()"),
            (Rust, "a", "fn a(self : Rc<Self>)", "(method) X.a()"),
            (Rust, "a", "fn a(n: u8) -> Self", "(method) X.a(n: u8) -> Self"),
            (Rust, "g", "fn g<'a>(&'a self, x: &'a str)", "(method) X.g<'a>(x: &'a str)"),
            (Rust, "s", "fn s<T: Into<String>>(&self, t: T)", "(method) X.s<T: Into<String>>(t: T)"),
            // (`->` in a bound: not a closing bracket)
            (Rust, "map", "pub fn map<F: Fn(u8) -> u8>(&self, f: F) -> u8", "(method) X.map<F: Fn(u8) -> u8>(f: F) -> u8"),
            (Rust, "f", "fn f<'a, T: Fn() -> u8>(&'a self)", "(method) X.f<'a, T: Fn() -> u8>()"),
            (Rust, "n", "fn n<F: Fn(Box<dyn Fn(u8) -> u8>) -> Vec<u8>>(&mut self, f: F) -> u8", "(method) X.n<F: Fn(Box<dyn Fn(u8) -> u8>) -> Vec<u8>>(f: F) -> u8"),
            (Rust, "w", "fn w(&self, f: impl Fn(&str) -> Result<u8, E>, g: u8)", "(method) X.w(f: impl Fn(&str) -> Result<u8, E>, g: u8)"),
            (Py, "m", "def m(cls, n: int) -> 'X'", "(method) X.m(n: int) -> 'X'"),
            (Py, "p", "def p(self, /, a, *, b=1)", "(method) X.p(a, *, b=1)"),
            (Py, "p", "def p(self, /)", "(method) X.p()"),
            (Py, "q", "def q(\n    self,\n    a: int,\n    b: str = 'x',\n) -> None", "(method) X.q(a: int, b: str = 'x') -> None"),
            (Py, "r", "def r(this, a)", "(method) X.r(a)"),
            (Py, "v", "def v(*args)", "(method) X.v(*args)"),
            // (a static method's first parameter, a Kotlin or Java one: their own)
            (Keep, "s", "@staticmethod\ndef s(cls, x)", "(method) X.s(cls, x)"),
            (Keep, "register", "fun register(cls: Class<*>, name: String)", "(method) X.register(cls: Class<*>, name: String)"),
            (Keep, "t", "public static Foo t(int i)", "(method) X.t(int i)"),
        ] {
            assert_eq!(member_signature("method", "X", name, decl, None, receiver), want, "{decl}");
        }
    }

    /// Static, class and associated functions: `(method)` (their parameters render only in the reference's methods
    /// group), told apart by `modifiers` and `native.kind` - an instance method never says static.
    #[test]
    fn callable_kinds() {
        let dir = project(&[("src/lib.rs", "pub struct S;\nimpl S {\n    pub fn new() -> S { S }\n    pub fn get(&self) -> u8 { 0 }\n    pub fn map<F: Fn(u8) -> u8>(&self, f: F) -> u8 { f(0) }\n}\n")]);
        let mut problems = Vec::new();
        let items = crate::api_rust::crate_api(&dir, "src/lib.rs", &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        let schema = api_schema(&id(), "src/lib.rs", "rust", &items);
        let s = export(&schema, "S");
        assert_eq!((member(s, "new")["signature"].as_str(), member(s, "new")["native"]["kind"].as_str(), member(s, "new")["modifiers"].clone()), (Some("(method) S.new() -> S"), Some("associated function"), json!(["static"])));
        assert_eq!((member(s, "get")["native"]["kind"].as_str(), member(s, "get")["modifiers"].clone()), (Some("method"), json!([])));
        let map = member(s, "map");
        assert_eq!((map["signature"].as_str(), map["native"]["kind"].as_str(), map["modifiers"].clone()), (Some("(method) S.map<F: Fn(u8) -> u8>(f: F) -> u8"), Some("method"), json!([])));

        let dir = project(&[("src/main/java/x/Foo.java", "package x;\n\npublic class Foo {\n    public static Foo of(int i) { return null; }\n    public int size() { return 0; }\n}\n")]);
        let mut problems = Vec::new();
        let items = crate::api_java::module_api(&dir, &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        let schema = api_schema(&id(), "src/main/java/x/Foo.java", "java", &items);
        let foo = export(&schema, "Foo");
        assert_eq!((member(foo, "of")["native"]["kind"].as_str(), member(foo, "of")["modifiers"].clone()), (Some("static method"), json!(["static"])));
        assert_eq!(member(foo, "size")["native"]["kind"], "method");

        let dir = project(&[("src/m/__init__.py", "class C:\n    @classmethod\n    def make(cls, n: int) -> 'C':\n        return cls()\n\n    @staticmethod\n    def check(n: int) -> bool:\n        return True\n\n    @staticmethod\n    def s(cls, x):\n        return x\n\n    def run(self) -> None:\n        pass\n")]);
        let mut problems = Vec::new();
        let items = crate::api_python::project_api(&dir, "src/m/__init__.py", &mut problems);
        let _ = std::fs::remove_dir_all(&dir);
        if problems.iter().any(|(_, w)| w.contains("isn't installed")) {
            return;
        }
        let schema = api_schema(&id(), "src/m/__init__.py", "python", &items);
        assert_schema(&schema);
        let c = export(&schema, "C");
        assert_eq!((member(c, "make")["signature"].as_str(), member(c, "make")["native"]["kind"].as_str()), (Some("(method) C.make(n: int) -> 'C'"), Some("class method")));
        assert_eq!((member(c, "check")["signature"].as_str(), member(c, "check")["native"]["kind"].as_str()), (Some("(method) C.check(n: int) -> bool"), Some("static method")));
        // (a static method's `cls` is a parameter: kept, as its params keep it)
        assert_eq!((member(c, "s")["signature"].as_str(), member(c, "s")["params"][0]["name"].as_str()), (Some("(method) C.s(cls, x)"), Some("cls")));
        assert_eq!((member(c, "run")["signature"].as_str(), member(c, "run")["native"]["kind"].as_str(), member(c, "run")["modifiers"].clone()), (Some("(method) C.run() -> None"), Some("method"), json!([])));
    }
}
