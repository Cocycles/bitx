//! The API schema of a component a core env builds (a Python project, a Java module, a crate): the artifact legacy's
//! ExtractSchema task records (`artifacts/schema.json`, an `APISchema` of teambit.semantics/schema), which Bit Cloud's
//! API Reference tab renders. Built from the language's own API reader (`CoreEnv::api`, the one bitx's API diffs
//! use), each item mapped to the closest schema node: functions to `FunctionLikeSchema`, classes, structs and records
//! to `ClassSchema`, interfaces, Protocols and traits to `InterfaceSchema`, enums to `EnumSchema`, variables and
//! constants to `VariableLikeSchema`, type aliases to `TypeSchema`; doc comments are `DocSchema`s, types
//! `TypeRefSchema`s named as written (the schema's other type nodes are TypeScript's syntax).
//!
//! Signatures are the language's own (`def …`, `public static …`, `pub fn …`). A member's is prefixed the way the
//! reference groups members, tsserver's quick-info form (`(method) Money.def add(self, other) -> Money`): it shows
//! what follows the member's name (`(self, other) -> Money`) under "methods", and lists properties, getters and enum
//! members by their kind - without the prefix a member isn't listed at all.
//!
//! What the schema's nodes have no field for rides along where legacy's deserializer ignores it (it reads only the
//! fields it knows, so today's reference renders the standard nodes and drops these): `language` on the schema and
//! its module, and on each node a `native` object - the language, its own kind (`struct`, `record`, `protocol`,
//! `variant`, `impl`, `macro`), the declaration as written, decorators and annotations, a variant's fields, the
//! trait an `impl` implements, whether an implementer must write it (docs/api-reference-languages.md: what Bit
//! Cloud's reference would need to show them).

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

/// The schema text as legacy's task writes it: `JSON.stringify(schema, null, 2)`.
pub fn api_schema_text(component: &Value, main_file: &str, language: &str, items: &[ApiItem]) -> String {
    crate::json::stringify_indent(&api_schema(component, main_file, language, items), 2).unwrap_or_default()
}

fn location(file: &str, line: Option<u32>) -> Value {
    json!({ "filePath": file, "line": line.unwrap_or(1), "character": 1 })
}

/// A file's language where a module mixes them (a Java module's Kotlin files), else the component's.
fn language_of<'a>(file: &str, component: &'a str) -> &'a str {
    if file.ends_with(".kt") || file.ends_with(".kts") {
        "kotlin"
    } else {
        component
    }
}

fn with_doc(mut node: Value, text: Option<&str>, loc: &Value) -> Value {
    if let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) {
        node["doc"] = json!({ "__schema": "DocSchema", "location": loc, "raw": text, "comment": text, "tags": [] });
    }
    node
}

/// The node's `native` object: what the language says that the schema's node can't (`extra`: its kind's own fields).
fn with_native(mut node: Value, language: &str, kind: &str, r: &ApiReference, extra: Value) -> Value {
    let mut native = json!({ "language": language, "kind": kind });
    if let Some(d) = &r.declaration {
        native["declaration"] = json!(d);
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
fn type_node(ty: Option<&str>, loc: &Value) -> Value {
    let ty = ty.map(str::trim).map(|t| t.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')).or_else(|| t.strip_prefix('"').and_then(|x| x.strip_suffix('"'))).unwrap_or(t));
    match ty.filter(|t| !t.is_empty()) {
        Some(t) => json!({ "__schema": "TypeRefSchema", "location": loc, "name": t }),
        None => json!({ "__schema": "KeywordTypeSchema", "location": loc, "name": "unknown" }),
    }
}

fn params(ps: &[ApiParam], loc: &Value) -> Vec<Value> {
    ps.iter()
        .map(|p| {
            let mut v = json!({ "__schema": "ParameterSchema", "location": loc, "name": p.name, "type": type_node(p.ty.as_deref(), loc), "isOptional": p.optional, "isSpread": p.rest });
            if let Some(d) = &p.default {
                v["defaultValue"] = json!(d);
            }
            v
        })
        .collect()
}

fn function(name: &str, signature: String, r: &ApiReference, doc: Option<&str>, file: &str, modifiers: &[&str]) -> Value {
    let loc = location(file, r.line);
    let node = json!({
        "__schema": "FunctionLikeSchema",
        "location": loc,
        "signature": signature,
        "name": name,
        "params": params(&r.params, &loc),
        "returnType": type_node(r.ty.as_deref(), &loc),
        "modifiers": modifiers,
    });
    with_doc(node, doc, &loc)
}

/// The declaration as written, else bitx's comparison form (a Rust item's is already its own).
fn declaration(r: &ApiReference, signature: &str) -> String {
    r.declaration.clone().unwrap_or_else(|| signature.to_string())
}

/// A member's signature as the reference groups it: `(kind) Owner.declaration` - the owner by its own name (a nested
/// Java type's or a Rust module's path dropped: the reference splits at the first dot), the declaration on one line
/// and without its decorators (`@staticmethod`: a member's summary shows what follows its name).
fn member_signature(kind: &str, owner: &str, declaration: &str) -> String {
    let owner = owner.rsplit("::").next().unwrap_or(owner);
    let owner = owner.rsplit('.').next().unwrap_or(owner);
    let lines: Vec<&str> = declaration.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let body: Vec<&str> = lines.iter().copied().skip_while(|l| l.starts_with('@') && lines.len() > 1).collect();
    format!("({kind}) {owner}.{}", body.join(" "))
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
        "function" => function(name, signature, r, item.doc.as_deref(), &item.file, &[]),
        "class" | "struct" => json!({ "__schema": "ClassSchema", "location": loc, "signature": signature, "name": name, "members": class_members() }),
        "interface" | "trait" => json!({ "__schema": "InterfaceSchema", "location": loc, "signature": signature, "name": name, "members": class_members() }),
        // its constants as enum members, then its methods, fields and implemented traits as a class's (the reference
        // lists an enum's members by their signatures' kinds, as a class's)
        "enum" => {
            let mut members: Vec<Value> = visible().filter_map(|m| enum_member(m, &item.file, name, language)).collect();
            members.extend(visible().filter(|m| !is_constant(m)).filter_map(|m| class_member(m, &item.file, name, language)));
            json!({ "__schema": "EnumSchema", "location": loc, "signature": signature, "name": name, "members": members })
        }
        "variable" => json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": signature, "name": name, "type": type_node(r.ty.as_deref(), &loc), "isOptional": false }),
        "type" => json!({ "__schema": "TypeSchema", "location": loc, "signature": signature, "name": name, "type": type_node(r.ty.as_deref().or(Some(&item.signature)), &loc) }),
        // a macro, a re-export of another package's item, a submodule, a generated item: a variable by its
        // declaration, its kind its type (no schema node is closer; `native.kind` says which)
        _ => {
            if item.kind == "re-export" {
                extra = json!({ "target": item.signature.trim_start_matches("pub use ").trim_start_matches("from ") });
            }
            json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": signature, "name": name, "type": type_node(Some(&item.kind), &loc), "isOptional": false })
        }
    };
    if item.consumer_implemented {
        extra["implementedByConsumers"] = json!(true);
    }
    let node = with_doc(node, item.doc.as_deref(), &loc);
    with_native(node, language, &native_kind(item, language), r, extra)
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
    let node = match m.kind.as_str() {
        "constructor" => {
            // (`constructor(…)`: its summary shows what follows the word - the parameters as declared)
            let ps = decl.find('(').map(|i| &decl[i..]).unwrap_or("()");
            json!({
                "__schema": "ConstructorSchema",
                "location": loc,
                "signature": format!("constructor{ps}"),
                "name": "constructor",
                "params": params(&r.params, &loc),
                "returnType": { "__schema": "ThisTypeSchema", "location": loc, "name": owner },
                "modifiers": [],
            })
        }
        "method" | "required" if m.signature.contains('(') => function(&m.name, member_signature("method", owner, &decl), r, m.doc.as_deref(), file, if m.is_static { &["static"] } else { &[] }),
        "getter" => json!({ "__schema": "GetAccessorSchema", "location": loc, "signature": member_signature("getter", owner, &decl), "name": m.name, "type": type_node(r.ty.as_deref(), &loc) }),
        // `impl Trait for Type`: the trait, as its type
        "impl" => {
            let tr = m.name.trim_start_matches("impl ");
            extra = json!({ "trait": tr });
            json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": member_signature("impl", owner, &decl), "name": m.name, "type": type_node(Some(tr), &loc), "isOptional": false })
        }
        // a Rust trait's associated type or const
        "type" | "const" | "required" => json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": member_signature(if decl.starts_with("type ") { "type" } else { "const" }, owner, &decl), "name": m.name, "type": type_node(r.ty.as_deref(), &loc), "isOptional": !required }),
        _ => json!({ "__schema": "VariableLikeSchema", "location": loc, "signature": member_signature("property", owner, &decl), "name": m.name, "type": type_node(r.ty.as_deref(), &loc), "isOptional": m.signature.split(':').next().is_some_and(|n| n.ends_with('?')) }),
    };
    if required {
        extra["required"] = json!(true);
    }
    if m.is_static {
        extra["static"] = json!(true);
    }
    let node = with_doc(node, m.doc.as_deref(), &loc);
    Some(with_native(node, language, &m.kind, r, extra))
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
    let mut node = json!({ "__schema": "EnumMemberSchema", "location": loc, "signature": member_signature("enum member", owner, &m.signature), "name": m.name });
    let mut extra = json!({});
    if let Some((_, value)) = m.signature.split_once(" = ") {
        node["value"] = json!(value.trim());
    } else if let Some(fields) = m.signature.strip_prefix(m.name.as_str()).map(str::trim).filter(|f| f.starts_with('(') || f.starts_with('{')) {
        extra = json!({ "fields": fields });
    }
    if m.kind == "variant" {
        // (a `#[non_exhaustive]` enum's variants are `member`s: matches elsewhere can't be exhaustive)
        extra["exhaustive"] = json!(true);
    }
    let node = with_doc(node, m.doc.as_deref(), &loc);
    Some(with_native(node, language, if language == "rust" { "variant" } else { "constant" }, r, extra))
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
        assert_eq!(member(money, "add")["signature"], "(method) Money.def add(self, other: 'Money') -> 'Money'");
        // (the forward reference unquoted: it links to the class)
        assert_eq!(member(money, "add")["returnType"]["name"], "Money");
        assert_eq!(member(money, "constructor")["signature"], "constructor(self, cents: int, currency: str = 'USD')");
        assert_eq!(member(money, "dollars")["signature"], "(getter) Money.def dollars(self) -> float");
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
        assert_eq!((add["__schema"].as_str(), add["signature"].as_str()), (Some("FunctionLikeSchema"), Some("(method) Money.public Money add(Money other)")));
        assert_eq!(add["doc"]["comment"], "Adds two amounts.\n@param other the other");
        assert_eq!(add["returnType"]["name"], "Money");
        let fmt = member(money, "fmt");
        assert_eq!(fmt["signature"], "(method) Money.public static String fmt(long cents, String... parts)");
        assert_eq!(fmt["modifiers"], json!(["static"]));
        assert_eq!(fmt["params"][1]["isSpread"], true);
        assert_eq!((member(money, "constructor")["__schema"].as_str(), member(money, "constructor")["signature"].as_str()), (Some("ConstructorSchema"), Some("constructor(long cents)")));
        let cents = member(money, "cents");
        assert_eq!((cents["__schema"].as_str(), cents["signature"].as_str(), cents["doc"]["comment"].as_str()), (Some("VariableLikeSchema"), Some("(property) Money.public final long cents"), Some("The cents.")));
        assert!(money["members"].as_array().unwrap().iter().all(|m| m["name"] != "hidden"));
        let pricing = export(&schema, "Pricing");
        assert_eq!((pricing["__schema"].as_str(), pricing["doc"]["comment"].as_str()), (Some("InterfaceSchema"), Some("Prices.")));
        assert_eq!(member(pricing, "price")["signature"], "(method) Pricing.int price(String sku)");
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
        assert_eq!((add["__schema"].as_str(), add["signature"].as_str(), add["doc"]["comment"].as_str()), (Some("FunctionLikeSchema"), Some("(method) Money.fn add(&self, other: &Money) -> Money"), Some("Adds two amounts.")));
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
}
