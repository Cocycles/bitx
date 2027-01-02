//! `bitx api` (alias `schema`): a package's public API, natively. The package's main file is parsed with
//! SWC and its exports followed (`export *`, `export { x } from`, local declarations and the imports
//! behind them) to every exported item: its name, kind and signature (the declaration without bodies,
//! initializers or private members, like a `.d.ts`). Syntax only: what's declared, not what TypeScript
//! would infer (legacy's schema extractor, run by bit.cloud's build, is the compiler-accurate one).

use std::collections::{HashMap, HashSet};
use crate::program::BIT;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use swc_common::{sync::Lrc, FileName, SourceMap};
use swc_ecma_ast::*;
use swc_ecma_parser::{EsSyntax, Parser, StringInput, Syntax, TsSyntax};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ApiItem {
    /// the exported name (`default` for the default export)
    pub name: String,
    /// function, class, variable, interface, type, enum, namespace, module (a namespace re-export)
    pub kind: String,
    pub signature: String,
    /// the file declaring it, relative to the package (or the package re-exported from)
    pub file: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub type_only: bool,
    /// one line: `name(params): Return` for functions, the field names for interfaces…
    pub summary: String,
    /// the declarations its parameters' default values name, untyped (`u = Unit.A`: `Unit`): their type is the
    /// parameter's, so a change to one reaches it - never compared, its signature reads `u?` either way
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    /// a class's or interface's members, one line each - a class's and an interface's inherited ones too (`from`
    /// names the base), so a member moved into a base it extends is still there
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<ApiMember>,
    /// the TSDoc release tag it's marked with: `internal` (not consumer API), `beta`, `alpha` or `experimental` (API
    /// whose changes are reported at review level, not breaking)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// a class's or interface's bases whose members couldn't be read (a mixin call, another package's class that
    /// isn't installed): a member "removed" may be inherited from one of them
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_bases: Vec<String>,
    /// a class or interface that extends the global `Error` (lib.d.ts), itself or through a base read here: `Error`
    /// bound nowhere in the file, its resolution not skipped for the budget or the nesting
    #[serde(default, skip_serializing_if = "std::ops::Not::not", rename = "extendsGlobalError")]
    pub extends_global_error: bool,
    /// an interface the package's own code implements (`class X implements I`): a required member added to it
    /// breaks implementers, not only code creating its values
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub implemented: bool,
    /// an interface (or object type) consumers implement and hand to the package - a plugin, a callback object, an
    /// adapter, an options object (`consumer_implemented`): what they must provide is their contract
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub consumer_implemented: bool,
    /// an interface's const of the same name (`const ZodString: core.$constructor<ZodString>`), as its own item: the
    /// value side of the name - what `new X(…)` and `X.member` go through - compared as an export of its own
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "mergedConst")]
    pub merged_const: Option<Box<ApiItem>>,
    /// its doc comment's text (`/** … */`, the leading `*`s gone, tags kept): what it's for, for whoever reads the
    /// API. Never compared - a reworded comment isn't an API change
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    /// an exported object literal's value at a glance, for reading (never compared)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// what the API reference shows beyond what's compared (its declaration as written, its parameters): the core
    /// envs' readers fill it in, never part of a verdict
    #[serde(default, skip_serializing_if = "ApiReference::is_empty")]
    pub reference: ApiReference,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ApiMember {
    pub name: String,
    /// constructor, method, getter, setter, property, index
    pub kind: String,
    pub signature: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_static: bool,
    /// `_name`: internal by convention (or marked `@internal`)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub internal: bool,
    /// a class's `protected` member: API to subclasses only
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
    /// the base class or interface it's inherited from (none: declared in the item's own body)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// `beta`, `alpha` or `experimental`: its TSDoc release tag
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// its doc comment's text, as an item's (never compared)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    /// an exported object literal's value at a glance (`{ name: 'x', fields: [6] }`), for reading (never compared)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// what the API reference shows beyond what's compared (`ApiItem::reference`)
    #[serde(default, skip_serializing_if = "ApiReference::is_empty")]
    pub reference: ApiReference,
}

/// An item's or member's API reference: what Bit Cloud's API tab shows (the schema artifact, `api_schema`), read
/// with the rest by the language's own reader - nothing here is compared or decides a verdict.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ApiReference {
    /// the declaration as the language writes it (`def fmt(amount: int, *, sep: str = '.') -> str`, `public static
    /// String fmt(int amount)`) where `signature` is bitx's comparison form; none: `signature` is already it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declaration: Option<String>,
    /// the line it's declared on in `file` (1-based)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// a function's, method's or constructor's parameters as declared
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<ApiParam>,
    /// a function's return type, a field's or variable's type, as written (none: not written)
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "type")]
    pub ty: Option<String>,
    /// its decorators or annotations as written (`@dataclass`, `@Override`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decorators: Vec<String>,
}

impl ApiReference {
    pub fn is_empty(&self) -> bool {
        *self == ApiReference::default()
    }
}

/// One declared parameter (`ApiReference::params`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ApiParam {
    pub name: String,
    /// its type as written (none: not written)
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "type")]
    pub ty: Option<String>,
    /// its default value as written
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// callers may leave it out (a default, a keyword-only one with a default)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// `*args`, `**kwargs`, `T... rest`
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rest: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PackageApi {
    pub id: String,
    pub main_file: String,
    pub items: Vec<ApiItem>,
    /// the package's other entry points (`exports` subpaths: `./v4`, `./addDays`), each with its own API; absent for
    /// a package with a single entry (`items` is always the main one's)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<EntryApi>,
    /// files that couldn't be parsed or resolved: (file or specifier, why)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<(String, String)>,
    /// a package its package.json marks `private`: never published, so no consumers outside the repository
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    /// the declarations its exports name that it doesn't export itself (`type Base = {…}` in `export type Props =
    /// Base & {…}`), through each other: a change in one is a change in the exports naming it (`local_changes`)
    #[serde(default, skip_serializing_if = "Vec::is_empty", rename = "localTypes")]
    pub locals: Vec<ApiItem>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct EntryApi {
    /// the `exports` subpath (`./v4`), how consumers import it (`<package>/v4`)
    pub subpath: String,
    pub main_file: String,
    pub items: Vec<ApiItem>,
    /// the other subpaths serving the same file through a wildcard pattern (`./server/index.js` for `./server`, from
    /// `"./*": "./dist/esm/*"`): the same entry point - still served while this one is
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

/// The workspace's packages, for following a re-export of one from another (`export * from '@tanstack/query-core'`
/// in react-query) from source, with nothing installed: each import specifier (`name`, `name/subpath`) → its source
/// file, and each package's directory (to name its files `name/<path>`).
#[derive(Debug, Default, Clone)]
pub struct WorkspacePackages {
    pub entries: HashMap<String, PathBuf>,
    pub dirs: Vec<(String, PathBuf)>,
}

/// The workspace components' packages (not the workspace-root component: it isn't one).
pub fn workspace_packages(ws: &crate::workspace::Workspace) -> Result<WorkspacePackages> {
    Ok(workspace_packages_at(&ws.root, &ws.bitmap()?.entries))
}

/// The packages of `entries` as they are under `root` - the workspace itself, or a copy of it at another revision
/// (a component's entry file re-resolved there when it isn't where the workspace has it now).
pub fn workspace_packages_at(root: &Path, entries: &[crate::workspace::BitMapEntry]) -> WorkspacePackages {
    let mut out = WorkspacePackages::default();
    for e in entries.iter().filter(|e| !e.is_workspace_root()) {
        let dir = root.join(e.root_dir());
        if !dir.is_dir() {
            continue;
        }
        let pj: Value = std::fs::read_to_string(dir.join("package.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        let name = pj["name"].as_str().map(String::from).unwrap_or_else(|| crate::deps::detect::component_package_name(&e.id()));
        let main = entry_file_at(&dir, e.main_file(), &pj);
        out.entries.insert(name.clone(), dir.join(main));
        for (sub, file) in crate::workspace::manifest::npm_subpath_entries(&dir, &pj) {
            out.entries.insert(format!("{name}/{}", sub.trim_start_matches("./")), dir.join(file));
        }
        // (what a wildcard subpath serves: `name/types.js`)
        for (sub, file) in crate::workspace::manifest::npm_wildcard_entries(&dir, &pj) {
            out.entries.entry(format!("{name}/{}", sub.trim_start_matches("./"))).or_insert_with(|| dir.join(file));
        }
        out.dirs.push((name, dir));
    }
    out
}

/// A component's entry file in `dir`: `main_file` when it's there, else what its package.json resolves to there
/// (another revision of the component may have its entry elsewhere).
pub fn entry_file_at(dir: &Path, main_file: &str, pj: &Value) -> String {
    if dir.join(main_file).is_file() {
        return main_file.to_string();
    }
    crate::workspace::manifest::npm_main_file(dir, pj, pj["name"].as_str()).unwrap_or_else(|| main_file.to_string())
}

/// The API of the package in `dir`, whose entry is `main_file` (relative to `dir`), and of its other entry points
/// (its package.json's `exports` subpaths). Re-exports of other packages stay as they're written.
pub fn package_api(id: &str, dir: &Path, main_file: &str) -> PackageApi {
    package_api_in(id, dir, main_file, &std::sync::Arc::new(WorkspacePackages::default()))
}

/// `package_api`, following re-exports of the workspace's other packages (`packages`) into their exports.
pub fn package_api_in(id: &str, dir: &Path, main_file: &str, packages: &std::sync::Arc<WorkspacePackages>) -> PackageApi {
    // a Java build's workspace-root component (its entry the root pom or the Gradle settings): no API of its own -
    // its modules have theirs (reading it would read every source under the repository)
    if matches!(main_file, "pom.xml" | "settings.gradle" | "settings.gradle.kts") && crate::java::is_aggregator_root(dir) {
        return PackageApi { id: id.to_string(), main_file: main_file.to_string(), items: Vec::new(), entries: Vec::new(), problems: Vec::new(), private: false, locals: Default::default() };
    }
    // a Python project: read by Python's own parser; a Java module: its public types (Kotlin's not read yet)
    // a crate, a Python project, a Java module: its core env's reader (by its entry file: a JavaScript package
    // with a Cargo.toml, napi-rs's, is read as JavaScript)
    if let Some(env) = crate::core_envs::all().into_iter().find(|e| e.reads_api_of(main_file)) {
        let mut problems = Vec::new();
        let mut items = env.api(dir, main_file, &mut problems);
        items.sort_by(|a, b| kind_rank(&a.kind).cmp(&kind_rank(&b.kind)).then(a.name.cmp(&b.name)));
        return PackageApi { id: id.to_string(), main_file: main_file.to_string(), items, entries: Vec::new(), problems, private: false, locals: Vec::new() };
    }
    // (on a stack of its own: reading follows the module graph recursively)
    let (id, dir, main_file, packages) = (id.to_string(), dir.to_path_buf(), main_file.to_string(), packages.clone());
    // (a caller catching its panics catches them on this stack too: `diag::caught`)
    let caught = crate::diag::in_caught();
    let read = move || {
        let _section = caught.then(crate::diag::Caught::enter);
        typescript_package_api(&id, &dir, &main_file, &packages)
    };
    match std::thread::Builder::new().name("api".into()).stack_size(EXTRACT_STACK).spawn(read.clone()) {
        Ok(t) => t.join().unwrap_or_else(|e| std::panic::resume_unwind(e)),
        Err(_) => read(),
    }
}

fn typescript_package_api(id: &str, dir: &Path, main_file: &str, packages: &std::sync::Arc<WorkspacePackages>) -> PackageApi {
    let mut x = Extractor::new(dir, packages);
    let pj: Value = std::fs::read_to_string(dir.join("package.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    // a JavaScript entry with type declarations (a CommonJS `module.exports` with a hand-written or generated
    // .d.ts): the declarations are its API - what TypeScript consumers compile against
    let main = typed_entry(dir, main_file, &pj);
    let mut items = x.sorted_exports(&dir.join(&main));
    let explicit = crate::workspace::manifest::npm_subpath_entries(dir, &pj);
    let mut entries: Vec<EntryApi> = explicit
        .iter()
        .map(|(subpath, file)| {
            let file = typed_entry(dir, file, &Value::Null);
            EntryApi { items: x.sorted_exports(&dir.join(&file)), subpath: subpath.clone(), main_file: file, ..Default::default() }
        })
        .collect();
    // what a wildcard subpath serves (`"./*": "./dist/esm/*"` → `./types.js`): an entry point of its own, unless it's a
    // file an entry above already is (`./server/index.js` for `./server`: an alias of it, not its changes twice)
    for (subpath, file) in crate::workspace::manifest::npm_wildcard_entries(dir, &pj) {
        if file == main_file || file == main {
            continue;
        }
        if let Some(at) = explicit.iter().position(|(_, f)| *f == file) {
            entries[at].aliases.push(subpath);
            continue;
        }
        let file = typed_entry(dir, &file, &Value::Null);
        entries.push(EntryApi { items: x.sorted_exports(&dir.join(&file)), subpath, main_file: file, ..Default::default() });
    }
    // the interfaces the package's own code implements: a required member added to one breaks implementers
    if items.iter().chain(entries.iter().flat_map(|e| e.items.iter())).any(|i| i.kind == "interface") {
        let mut implemented = implemented_names(dir);
        // an interface re-exported from another workspace package: implemented where it's declared, too
        let declared_in: HashSet<&PathBuf> = items
            .iter()
            .chain(entries.iter().flat_map(|e| e.items.iter()))
            .filter(|i| i.kind == "interface")
            .filter_map(|i| packages.dirs.iter().find(|(n, _)| i.file.starts_with(&format!("{n}/"))).map(|(_, d)| d))
            .collect();
        for d in declared_in {
            implemented.extend(implemented_names(d));
        }
        for i in items.iter_mut().chain(entries.iter_mut().flat_map(|e| e.items.iter_mut())).filter(|i| i.kind == "interface") {
            i.implemented = implemented.contains(&i.name) || implemented.contains(i.summary.split_whitespace().nth(1).unwrap_or_default().split('<').next().unwrap_or_default());
        }
    }
    mark_consumer_implemented(&mut items, &mut entries);
    let locals = x.reachable_locals(items.iter().chain(entries.iter().flat_map(|e| e.items.iter())));
    if let Some(why) = &x.exhausted {
        crate::progress::log(&format!("api: {id}: {NOT_FULLY_ANALYSED} - {why}"));
        x.problems.push((main.clone(), format!("{NOT_FULLY_ANALYSED}: {why}")));
    }
    PackageApi { id: id.to_string(), main_file: main, items, entries, problems: x.problems, private: !crate::workspace::manifest::publishes(&pj), locals }
}

/// The problem a package's API carries when reading it went over the extractor's budget: what it inherits from bases
/// left unread is reviewed (the syntax verdict), never followed without bound.
pub const NOT_FULLY_ANALYSED: &str = "not fully analysed";

/// Whether a package's API was read only in part (`NOT_FULLY_ANALYSED`), and why.
pub fn partial_reason(api: &PackageApi) -> Option<String> {
    api.problems.iter().find_map(|(_, p)| p.strip_prefix(NOT_FULLY_ANALYSED).map(|r| r.trim_start_matches(':').trim().to_string()))
}

/// Why a package's API wasn't read at all (its reader stopped: a Python project's past its time limit), when it
/// wasn't: nothing read isn't an API with nothing in it - compared, every export would read as removed.
pub fn unread_reason(api: &PackageApi) -> Option<String> {
    api.problems.iter().find(|(_, p)| p.starts_with(crate::api_python::NOT_READ)).map(|(_, p)| p.clone())
}

/// How a component in a pass's `partial` is said: "not compared" when its API wasn't read at all (`unread_reason`),
/// else `NOT_FULLY_ANALYSED`
pub fn partial_label(why: &str) -> &'static str {
    if why.starts_with(crate::api_python::NOT_READ) {
        "not compared"
    } else {
        NOT_FULLY_ANALYSED
    }
}

/// Marks the interfaces (and object types) consumers implement - `consumer_implemented` - from where the API takes
/// them in: a type is one when it's a parameter of an exported function, of a class's method or constructor, or of
/// a method of an interface consumers don't implement themselves (an API object they call), or a property of an
/// options type (one taken in that way, or named `…Options`/`…Config`/`…Configuration`/`…Settings`/`…Props`/
/// `…Params`/`…Init`) - and the package has no `implements` of it. What a callback in those positions receives
/// (`onInit?: (options: InitOptions) => void`) isn't taken in: consumers get it, they don't make it.
fn mark_consumer_implemented(items: &mut [ApiItem], entries: &mut [EntryApi]) {
    let all: Vec<&ApiItem> = items.iter().chain(entries.iter().flat_map(|e| e.items.iter())).collect();
    let shapes: std::collections::BTreeMap<&str, &ApiItem> = all.iter().filter(|i| i.kind == "interface" || (i.kind == "type" && !i.members.is_empty())).map(|i| (i.name.as_str(), *i)).collect();
    let mut taken: HashSet<String> = HashSet::new();
    let params_of = |sig: &str, out: &mut HashSet<String>| {
        if let Some((_, params, _)) = callable(sig) {
            for p in params {
                out.extend(taken_idents(&p.ty));
            }
        }
    };
    for i in &all {
        match i.kind.as_str() {
            "function" => {
                params_of(&i.summary, &mut taken);
                for m in i.members.iter().filter(|m| m.kind == "overload") {
                    params_of(&m.signature, &mut taken);
                }
            }
            "class" => {
                for m in i.members.iter().filter(|m| !m.internal && matches!(m.kind.as_str(), "method" | "constructor" | "setter")) {
                    params_of(&m.signature, &mut taken);
                }
            }
            "variable" if i.summary.contains("=>") => params_of(i.summary.split_once(':').map(|(_, t)| t).unwrap_or(&i.summary), &mut taken),
            _ => {}
        }
    }
    let options_name = |n: &str| ["Options", "Config", "Configuration", "Settings", "Props", "Params", "Init"].iter().any(|s| n.ends_with(s));
    // what's taken in, closed over options types' properties (monotone: a fixed point)
    let close = |mut taken: HashSet<String>| {
        loop {
            let before = taken.len();
            for (name, i) in &shapes {
                if !(options_name(name) || taken.contains(*name)) {
                    continue;
                }
                let add: Vec<String> = i.members.iter().filter(|m| !m.internal && m.kind == "property").flat_map(|m| taken_idents(m.signature.split_once(':').map(|(_, t)| t).unwrap_or(""))).filter(|n| n != name).collect();
                taken.extend(add);
            }
            if taken.len() == before {
                return taken;
            }
        }
    };
    let direct = close(taken);
    // an API object's methods (an interface consumers don't implement) take their parameters in; a consumer-made
    // interface's methods receive theirs - decided from the previous round's set, never from iteration order
    let mut taken = direct.clone();
    for _ in 0..4 {
        let consumer = |n: &str| taken.contains(n) && shapes.get(n).is_some_and(|i| !i.implemented);
        let mut next = direct.clone();
        for (name, i) in &shapes {
            if consumer(name) {
                continue;
            }
            let mut own = HashSet::new();
            for m in i.members.iter().filter(|m| !m.internal && m.kind == "method") {
                params_of(&m.signature, &mut own);
            }
            own.remove(*name);
            next.extend(own);
        }
        let next = close(next);
        if next == taken {
            break;
        }
        taken = next;
    }
    // what the package hands out (a function's, a class's or an API object's method's result: stripe's
    // `elements(): StripeElements`): consumers get it from the package, so it isn't theirs to implement, even when
    // they hand it back (`confirmPayment({ elements })`) - a member added is to review, not breaking
    let mut handed_out: HashSet<String> = HashSet::new();
    let returns_of = |sig: &str, out: &mut HashSet<String>| {
        if let Some((_, _, ret)) = callable(sig) {
            out.extend(taken_idents(&ret));
        }
    };
    for i in &all {
        match i.kind.as_str() {
            "function" => returns_of(&i.summary, &mut handed_out),
            "class" => i.members.iter().filter(|m| !m.internal && m.kind == "method").for_each(|m| returns_of(&m.signature, &mut handed_out)),
            "interface" if !taken.contains(&i.name) => i.members.iter().filter(|m| !m.internal && m.kind == "method").for_each(|m| returns_of(&m.signature, &mut handed_out)),
            _ => {}
        }
    }
    for i in items.iter_mut().chain(entries.iter_mut().flat_map(|e| e.items.iter_mut())) {
        if (i.kind == "interface" || (i.kind == "type" && !i.members.is_empty())) && !i.implemented && taken.contains(&i.name) && !handed_out.contains(&i.name) {
            i.consumer_implemented = true;
        }
    }
}

/// The type names a type written in an input position takes in: its identifiers, without what the parameters of a
/// function type in it receive (`(e: Event) => void` takes nothing in - a callback gets the `Event`).
fn taken_idents(ty: &str) -> Vec<String> {
    let mut s = String::new();
    let b = ty.as_bytes();
    let mut i = 0;
    while i < ty.len() {
        if b[i] == b'(' {
            if let Some(close) = closing(ty, i) {
                // an arrow function's parameter list: left out
                if ty[close + 1..].trim_start().starts_with("=>") {
                    i = close + 1;
                    continue;
                }
            }
        }
        let ch = ty[i..].chars().next().unwrap();
        s.push(ch);
        i += ch.len_utf8();
    }
    s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).filter(|t| t.chars().next().is_some_and(|c| c.is_ascii_uppercase())).map(String::from).collect()
}

/// The file whose exports are an entry's API: `main_file`, or - for a JavaScript one - its type declarations (the
/// package.json's `types`/`typings` for the main entry, else the `.d.ts` beside it), when they're there.
fn typed_entry(dir: &Path, main_file: &str, pj: &Value) -> String {
    let js = [".js", ".cjs", ".mjs", ".jsx"].iter().any(|e| main_file.ends_with(e));
    let declared = ["types", "typings"].iter().filter_map(|k| pj[*k].as_str()).map(|t| t.trim_start_matches("./").to_string());
    if !js {
        // a TypeScript source entry whose package ships hand-written declarations instead (`"types":
        // "types/index.d.ts"`, checked in, outside the build's output): those are what consumers compile against.
        // Not the build's own declarations (`"types": "distribution/index.d.ts"`, emitted from the source): a tree
        // without a build (a git revision, a version's files) reads the source, so this one must too - else the two
        // sides of a comparison are two kinds of entry, and every type they name is a different declaration
        const BUILD_DIRS: &[&str] = &["dist", "distribution", "lib", "build", "out", "es", "esm", "cjs", "umd", "dts", "typings-out"];
        let outputs = declaration_output_dirs(dir);
        let hand_written = declared
            .filter(|t| t.ends_with(".d.ts") && !BUILD_DIRS.contains(&t.split('/').next().unwrap_or_default()) && t.contains('/'))
            .filter(|t| !outputs.iter().any(|o| t.starts_with(&format!("{o}/"))))
            .find(|t| dir.join(t).is_file());
        return hand_written.unwrap_or_else(|| main_file.to_string());
    }
    declaration_beside(main_file).into_iter().chain(declared).find(|f| dir.join(f).is_file()).unwrap_or_else(|| main_file.to_string())
}

/// Where the package's own TypeScript builds write their declarations, relative to `dir`: the `declarationDir` and
/// `outDir` of its tsconfig.json and of its build configs beside it (`tsconfig.build.json`, `tsconfig.dist.json`…),
/// each with what it `extends` - a path in a config is relative to the config that sets it, `${configDir}` the
/// package's. Empty without one.
fn declaration_output_dirs(dir: &Path) -> Vec<String> {
    let mut configs: Vec<PathBuf> = ["tsconfig.json", "tsconfig.build.json", "tsconfig.dist.json", "tsconfig.lib.json", "tsconfig.esm.json", "tsconfig.cjs.json", "tsconfig.types.json"].iter().map(|f| dir.join(f)).filter(|p| p.is_file()).collect();
    configs.dedup();
    // (by the paths as written, not the disk's: an old version's output directory isn't there)
    let base = normalize_path(dir);
    let mut out = Vec::new();
    for config in configs {
        for key in ["declarationDir", "outDir"] {
            let Some(abs) = tsconfig_option_path(&config, dir, key, 0) else { continue };
            let Ok(rel) = abs.strip_prefix(&base) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if !rel.is_empty() && !out.contains(&rel) {
                out.push(rel);
            }
        }
    }
    out
}

/// A tsconfig's path option `key` (`outDir`), absolute: set by it, else by the config it `extends` (the first of a
/// list that sets it, as TypeScript reads them: the last one wins), relative to the config that sets it.
fn tsconfig_option_path(config: &Path, package_dir: &Path, key: &str, depth: usize) -> Option<PathBuf> {
    if depth > 8 {
        return None;
    }
    let v = crate::workspace::jsonc::parse(&std::fs::read_to_string(config).ok()?).ok()?;
    let here = config.parent()?;
    if let Some(p) = v["compilerOptions"][key].as_str() {
        let p = p.replace('\\', "/");
        let abs = match p.strip_prefix("${configDir}") {
            Some(rest) => package_dir.join(rest.trim_start_matches('/')),
            None => here.join(&p),
        };
        return Some(normalize_path(&abs));
    }
    let extends: Vec<String> = match &v["extends"] {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        _ => Vec::new(),
    };
    extends.iter().rev().filter_map(|e| extended_tsconfig(here, e)).find_map(|parent| tsconfig_option_path(&parent, package_dir, key, depth + 1))
}

/// The file a tsconfig's `extends` names, from the config's directory `here`: a path, or a package's config (its
/// `tsconfig.json`, or the file named) found in the node_modules above.
fn extended_tsconfig(here: &Path, name: &str) -> Option<PathBuf> {
    let with_json = |p: PathBuf| if p.is_file() { Some(p) } else { let j = PathBuf::from(format!("{}.json", p.display())); j.is_file().then_some(j) };
    if name.starts_with('.') || Path::new(name).is_absolute() {
        return with_json(here.join(name));
    }
    let mut at = Some(here);
    while let Some(d) = at {
        let p = d.join("node_modules").join(name);
        if p.is_dir() {
            if let Some(f) = with_json(p.join("tsconfig.json")) {
                return Some(f);
            }
        } else if let Some(f) = with_json(p) {
            return Some(f);
        }
        at = d.parent();
    }
    None
}

/// `p` with its `.` and `..` segments resolved, without touching the disk.
fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The names the package's own TypeScript implements (`class X implements A, ns.B<T>` → `A`, `B`), from its source
/// files (its tests and docs included: an interface they implement is one users implement too).
fn implemented_names(dir: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut stack = vec![dir.to_path_buf()];
    let mut files = 0;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let path = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                if !name.starts_with('.') && !matches!(name.as_str(), "node_modules" | "dist" | "build" | "coverage") {
                    stack.push(path);
                }
                continue;
            }
            if !matches!(path.extension().and_then(|x| x.to_str()), Some("ts" | "tsx" | "mts" | "cts" | "mdx")) || name.ends_with(".d.ts") {
                continue;
            }
            files += 1;
            if files > 5000 {
                return out;
            }
            let Ok(src) = std::fs::read_to_string(&path) else { continue };
            for (i, _) in src.match_indices("implements ") {
                let rest = &src[i + "implements ".len()..];
                let list = &rest[..rest.find('{').unwrap_or(rest.len()).min(300)];
                for t in split_top(list, ',') {
                    let t = t.split('<').next().unwrap_or_default().trim();
                    let t = t.rsplit('.').next().unwrap_or(t);
                    if !t.is_empty() && t.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
                        out.insert(t.to_string());
                    }
                }
            }
        }
    }
    out
}

/// The components `bitx api` reads: like check-types' (the pattern's, else new and modified, all with
/// `unmodified`) - and in manifest mode, the root package too: there, the root is a single-package repo's own
/// package, not a workspace-root component.
pub fn select(ws: &crate::workspace::Workspace, pattern: Option<&str>, unmodified: bool) -> Result<Vec<crate::models::ComponentId>> {
    let manifest_root = (!ws.root.join(crate::workspace::BITMAP).exists())
        .then(|| ws.bitmap().ok())
        .flatten()
        .and_then(|b| b.entries.iter().find(|e| e.root_dir() == crate::workspace::files::WORKSPACE_ROOT_DIR).map(|e| e.id()));
    let wants_root = |root: &crate::models::ComponentId| match pattern {
        Some(p) => crate::models::matches_pattern(root, p),
        None => unmodified,
    };
    let mut ids = match crate::check_types::select(ws, pattern, unmodified) {
        Ok(ids) => ids,
        // a pattern only the root package matches
        Err(_) if manifest_root.as_ref().is_some_and(|r| wants_root(r)) => Vec::new(),
        Err(e) => return Err(e),
    };
    if let Some(root) = manifest_root.filter(|r| wants_root(r) && !ids.contains(r)) {
        ids.push(root);
    }
    Ok(ids)
}

/// The API of each of the workspace components `ids`, in parallel.
pub fn workspace_api(ws: &crate::workspace::Workspace, ids: &[crate::models::ComponentId]) -> Result<Vec<PackageApi>> {
    use rayon::prelude::*;
    let bitmap = ws.bitmap()?;
    let entries: Vec<_> = bitmap.entries.iter().filter(|e| ids.contains(&e.id())).collect();
    let packages = std::sync::Arc::new(workspace_packages(ws)?);
    let mut out: Vec<PackageApi> = entries.par_iter().map(|e| package_api_in(&e.id().to_string(), &ws.root.join(e.root_dir()), e.main_file(), &packages)).collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "function" => 0,
        "class" => 1,
        "variable" => 2,
        "interface" => 3,
        "type" => 4,
        "enum" => 5,
        "namespace" => 6,
        _ => 7,
    }
}

/// How much reading one package's API may do: module reads (a module's exports, or one name looked up through a
/// module that's still being read) and bases resolved. Far above what a large generated SDK needs (thousands of
/// models, each read once); past it, bases are left unread - reviewed, never followed without bound.
const EXTRACT_STEPS: usize = 400_000;
/// ... and how long it may take, whatever the steps (a backstop: steps are what keeps verdicts deterministic).
const EXTRACT_SECS: u64 = 60;
/// How deep modules may nest while being read (a chain of bases each read through the namespace that re-exports it
/// nests a few modules per base): deeper, a base isn't followed - reviewed - rather than the stack overflowing.
const MAX_NESTING: usize = 600;
/// The stack reading a package's API runs on: its recursion follows the module graph.
const EXTRACT_STACK: usize = 256 << 20;

struct Extractor {
    dir: PathBuf,
    /// by path, normalized (`a/b/../c.ts` is `a/c.ts`): a module reached by two relative paths is read once, and a
    /// cycle through `../index` is seen as one
    modules: HashMap<PathBuf, Option<(Lrc<Module>, Lrc<Tags>)>>,
    exports: HashMap<PathBuf, Vec<ApiItem>>,
    visiting: HashSet<PathBuf>,
    /// names being looked up through a module that's still being read (`export_named`), against cycles
    seeking: HashSet<(PathBuf, String)>,
    /// each module's local bindings and function overloads, made once
    locals: HashMap<PathBuf, Lrc<Locals>>,
    /// the names each module exports, from its export statements alone (`export_names`)
    names: HashMap<PathBuf, Lrc<HashSet<String>>>,
    problems: Vec<(String, String)>,
    /// the workspace's packages a bare specifier may name (empty: re-exports of other packages stay as written)
    packages: std::sync::Arc<WorkspacePackages>,
    /// specifiers resolved, by (importing directory, specifier): a file's lookups are stat calls, made once
    resolved: std::cell::RefCell<HashMap<(PathBuf, String), Option<PathBuf>>>,
    /// installed packages' declaration entries, by (importing directory, specifier)
    installed: std::cell::RefCell<HashMap<(PathBuf, String), Option<PathBuf>>>,
    steps: usize,
    max_steps: usize,
    started: std::time::Instant,
    /// the budget is spent: no more bases are followed
    spent: bool,
    /// why reading left something unfollowed (the budget ran out, or modules nested too deep)
    exhausted: Option<String>,
}

/// A module's local bindings, and its functions' overloads.
type Locals = (HashMap<String, Binding>, HashMap<String, Vec<(String, String)>>);

/// What a local name in a module is bound to.
enum Binding {
    Item(ApiItem),
    /// `import { imported as local } from src` (`default` for a default import, `*` for a namespace one)
    Import { src: String, imported: String },
}

impl Extractor {
    fn new(dir: &Path, packages: &std::sync::Arc<WorkspacePackages>) -> Self {
        Extractor {
            dir: dir.to_path_buf(),
            modules: HashMap::new(),
            exports: HashMap::new(),
            visiting: HashSet::new(),
            seeking: HashSet::new(),
            locals: HashMap::new(),
            names: HashMap::new(),
            problems: Vec::new(),
            packages: packages.clone(),
            resolved: Default::default(),
            installed: Default::default(),
            steps: 0,
            max_steps: EXTRACT_STEPS,
            started: std::time::Instant::now(),
            spent: false,
            exhausted: None,
        }
    }

    /// A module's local bindings and overloads (`local_bindings`, `overloads_of`), once.
    fn locals(&mut self, path: &Path, module: &Module, file: &str, tags: &Tags) -> Lrc<Locals> {
        if let Some(l) = self.locals.get(path) {
            return l.clone();
        }
        let l = Lrc::new((local_bindings(module, file, tags), overloads_of(module)));
        self.locals.insert(path.to_path_buf(), l.clone());
        l
    }

    /// The names the module at `path` may export, from its export statements alone - what it declares, re-exports
    /// by name, and what the modules it re-exports `*` from may (none of it read further): so a name looked up
    /// through `export *` reads only the module that has it. Once per module; a module in a cycle of `export *`s
    /// adds nothing to itself.
    fn export_names(&mut self, path: &Path) -> Lrc<HashSet<String>> {
        if let Some(n) = self.names.get(path) {
            return n.clone();
        }
        // (while it's being listed: what it adds so far - nothing - for a cycle back to it)
        self.names.insert(path.to_path_buf(), Lrc::new(HashSet::new()));
        let mut out = HashSet::new();
        if let Some((module, tags)) = self.parse(path) {
            for item in &module.body {
                let ModuleItem::ModuleDecl(decl) = item else { continue };
                match decl {
                    ModuleDecl::ExportDecl(e) => match declared_names(&e.decl) {
                        Some(names) => out.extend(names),
                        None => out.extend(decl_items(&e.decl, "", &tags).into_iter().map(|i| i.name)),
                    },
                    ModuleDecl::ExportDefaultDecl(_) | ModuleDecl::ExportDefaultExpr(_) => {
                        out.insert("default".to_string());
                    }
                    ModuleDecl::ExportNamed(e) => {
                        for spec in &e.specifiers {
                            out.insert(match spec {
                                ExportSpecifier::Named(n) => n.exported.as_ref().map(export_name).unwrap_or_else(|| export_name(&n.orig)),
                                ExportSpecifier::Namespace(n) => export_name(&n.name),
                                ExportSpecifier::Default(d) => d.exported.sym.to_string(),
                            });
                        }
                    }
                    ModuleDecl::ExportAll(e) => {
                        let src = e.src.value.to_atom_lossy().to_string();
                        if let Some(target) = self.resolve(path, &src).filter(|t| is_code(t)) {
                            out.extend(self.export_names(&target).iter().filter(|n| *n != "default").cloned());
                        }
                    }
                    _ => {}
                }
            }
        }
        let out = Lrc::new(out);
        self.names.insert(path.to_path_buf(), out.clone());
        out
    }

    /// Whether modules being read nest too deep to read another inside them (`MAX_NESTING`); said once.
    fn too_deep(&mut self) -> bool {
        let deep = self.visiting.len() + self.seeking.len() >= MAX_NESTING;
        if deep && self.exhausted.is_none() {
            self.exhausted = Some(format!("modules nest more than {MAX_NESTING} deep, so bases past that are reviewed"));
        }
        deep
    }

    /// One more step of work; false once the budget is spent (and from then on).
    fn step(&mut self) -> bool {
        if self.spent {
            return false;
        }
        self.steps += 1;
        // (the clock read every so often: it's a backstop)
        let late = self.steps % 256 == 0 && self.started.elapsed().as_secs() >= EXTRACT_SECS;
        if self.steps > self.max_steps || late {
            self.spent = true;
            self.exhausted = Some(if late { format!("reading it took over {EXTRACT_SECS}s") } else { format!("reading it took over {} steps", self.max_steps) } + ", so bases left unread are reviewed");
            return false;
        }
        true
    }

    /// The declarations `items` name (in the files declaring them) that the package doesn't export, and those they name
    /// in turn:
    /// `type BaseProps = {…}` behind `export type Props = BaseProps & {…}`. Their members and text, compared like an
    /// export's, are changes to the exports naming them (`local_changes`).
    fn reachable_locals<'i>(&mut self, items: impl Iterator<Item = &'i ApiItem>) -> Vec<ApiItem> {
        let words = |i: &ApiItem| -> HashSet<String> {
            let mut t = i.signature.clone();
            for m in &i.members {
                t.push('\n');
                t.push_str(&m.signature);
            }
            for r in &i.refs {
                t.push('\n');
                t.push_str(r);
            }
            t.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).filter(|w| !w.is_empty()).map(String::from).collect()
        };
        let items: Vec<&ApiItem> = items.filter(|i| i.kind != "module" && i.kind != "namespace").collect();
        // (what the package exports is its API already: a declaration its own module exports but the package doesn't is
        // reached here)
        let api: HashSet<&str> = items.iter().map(|i| i.name.as_str()).collect();
        let mut queue: Vec<(String, HashSet<String>)> = items.iter().map(|i| (i.file.clone(), words(i))).collect();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut out: Vec<ApiItem> = Vec::new();
        while let Some((file, names)) = queue.pop() {
            // (a bound: a package of generated models names thousands)
            if out.len() >= 2000 {
                break;
            }
            let path = normalized(self.dir.join(&file));
            if !path.starts_with(&self.dir) || !path.is_file() || !is_code(&path) {
                continue;
            }
            let Some((module, tags)) = self.parse(&path) else { continue };
            let locals = self.locals(&path, &module, &file, &tags);
            let mut imported: Vec<(String, String, String)> = Vec::new();
            for (name, b) in locals.0.iter() {
                if !names.contains(name) || api.contains(name.as_str()) || !seen.insert((file.clone(), name.clone())) {
                    continue;
                }
                match b {
                    Binding::Item(item) => {
                        queue.push((file.clone(), words(item)));
                        out.push(item.clone());
                    }
                    // (one imported from another file of the package - `import { Ctx } from './ctx'` behind
                    // `make(): Ctx` - is a declaration the export names as much as one beside it: its class's
                    // methods, its enum's members changing change the export)
                    Binding::Import { src, imported: from } if from != "*" && src.starts_with('.') => imported.push((name.clone(), src.clone(), from.clone())),
                    Binding::Import { .. } => {}
                }
            }
            for (name, src, from) in imported {
                let Some(item) = self.import_item(&path, &src, &from, &name) else { continue };
                if matches!(item.kind.as_str(), "asset" | "re-export" | "module") || !normalized(self.dir.join(&item.file)).starts_with(&self.dir) {
                    continue;
                }
                queue.push((item.file.clone(), words(&item)));
                out.push(item);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.file.cmp(&b.file)));
        out.dedup_by(|a, b| a.name == b.name);
        out
    }

    /// A module's exports as `bitx api` lists them: summaries filled, sorted by kind then name.
    fn sorted_exports(&mut self, path: &Path) -> Vec<ApiItem> {
        let mut items = self.exports_of(&normalized(path.to_path_buf()));
        for i in &mut items {
            if i.summary.is_empty() {
                i.summary = one_line(&i.signature);
            }
        }
        items.sort_by(|a, b| kind_rank(&a.kind).cmp(&kind_rank(&b.kind)).then(a.name.cmp(&b.name)));
        items
    }

    fn rel(&self, p: &Path) -> String {
        if let Ok(r) = p.strip_prefix(&self.dir) {
            return r.to_string_lossy().replace('\\', "/");
        }
        // a file of another workspace package (a re-export followed into it): `<package>/<path>`
        if let Some((name, r)) = self.packages.dirs.iter().find_map(|(n, d)| p.strip_prefix(d).ok().map(|r| (n, r))) {
            return format!("{name}/{}", r.to_string_lossy().replace('\\', "/"));
        }
        p.to_string_lossy().replace('\\', "/")
    }

    fn parse(&mut self, path: &Path) -> Option<(Lrc<Module>, Lrc<Tags>)> {
        if let Some(m) = self.modules.get(path) {
            return m.clone();
        }
        let parsed = parse_module(path);
        let m = match parsed {
            Ok((m, tags)) => Some((Lrc::new(m), Lrc::new(tags))),
            Err(e) => {
                self.problems.push((self.rel(path), e.to_string()));
                None
            }
        };
        self.modules.insert(path.to_path_buf(), m.clone());
        m
    }

    /// A relative specifier from `from`, resolved to a file of the package (TypeScript's lookup order), its path
    /// normalized; once per importing directory and specifier.
    fn resolve(&self, from: &Path, spec: &str) -> Option<PathBuf> {
        let key = (from.parent().map(Path::to_path_buf).unwrap_or_default(), spec.to_string());
        if let Some(r) = self.resolved.borrow().get(&key) {
            return r.clone();
        }
        let r = self.resolve_uncached(from, spec).map(normalized);
        self.resolved.borrow_mut().insert(key, r.clone());
        r
    }

    fn resolve_uncached(&self, from: &Path, spec: &str) -> Option<PathBuf> {
        if !spec.starts_with('.') {
            // another workspace package (or one of its subpaths), read from its source; anything else is external -
            // but inside an installed package's types (a base class read there), its own imports are followed too
            let workspace = self.packages.entries.get(spec).filter(|f| f.is_file()).cloned();
            let installed = || self.in_installed_package(from).then(|| self.installed_types(from, spec)).flatten();
            return workspace.or_else(installed);
        }
        let base = from.parent()?.join(spec);
        let exts = ["ts", "tsx", "mts", "cts", "d.ts", "js", "jsx", "mjs", "cjs"];
        // `./x.js` written for ESM resolves to `./x.ts`
        let stem = base.to_string_lossy().trim_end_matches(".js").trim_end_matches(".jsx").to_string();
        // (`./x.js` beside `x.ts` or `x.d.ts`: the TypeScript one - a build in place, or CommonJS with declarations)
        let js = [".js", ".jsx", ".mjs", ".cjs"].iter().any(|e| spec.ends_with(e));
        let mut candidates = if js { Vec::new() } else { vec![base.clone()] };
        candidates.extend(exts.iter().map(|e| PathBuf::from(format!("{stem}.{e}"))));
        if js {
            let s = base.to_string_lossy();
            candidates.extend(declaration_beside(&s).into_iter().map(PathBuf::from));
            candidates.push(base.clone());
        }
        candidates.extend(exts.iter().map(|e| base.join(format!("index.{e}"))));
        candidates.into_iter().find(|c| c.is_file())
    }

    /// Whether `file` is an installed package's: under a `node_modules` of the package being read or of a workspace
    /// package. Where those packages are themselves doesn't count - `impact --base` reads the base from a copy of the
    /// repository under the workspace's `node_modules/.cache`.
    fn in_installed_package(&self, file: &Path) -> bool {
        let roots = std::iter::once(&self.dir).chain(self.packages.dirs.iter().map(|(_, d)| d));
        let inside = roots.filter_map(|d| file.strip_prefix(d).ok()).min_by_key(|r| r.components().count()).unwrap_or(file);
        inside.components().any(|c| c.as_os_str() == "node_modules")
    }

    /// `installed_types`, once per importing directory and specifier.
    fn installed_types(&self, from: &Path, spec: &str) -> Option<PathBuf> {
        let key = (from.parent().map(Path::to_path_buf).unwrap_or_default(), spec.to_string());
        if let Some(r) = self.installed.borrow().get(&key) {
            return r.clone();
        }
        let r = installed_types(from, spec).map(normalized);
        self.installed.borrow_mut().insert(key, r.clone());
        r
    }

    /// Every export of the module at `path`.
    fn exports_of(&mut self, path: &Path) -> Vec<ApiItem> {
        self.read_exports(path);
        self.exports.get(path).cloned().unwrap_or_default()
    }

    /// Reads the module at `path` into `exports` (once; not while it's being read - a cycle).
    fn read_exports(&mut self, path: &Path) {
        if self.exports.contains_key(path) || self.visiting.contains(path) || self.too_deep() {
            return;
        }
        self.visiting.insert(path.to_path_buf());
        self.step();
        if let Some(out) = self.collect(path, None) {
            self.exports.insert(path.to_path_buf(), out);
        }
        self.visiting.remove(path);
    }

    /// Export `name` of the module at `path`. A module that's still being read - a cycle: a model that extends
    /// `ns.Base` through the `../index` that re-exports it - has the name looked up through its declarations
    /// alone (`collect` for that one name), so the cycle is never entered again.
    fn export_named(&mut self, path: &Path, name: &str) -> Option<ApiItem> {
        if !self.visiting.contains(path) {
            self.read_exports(path);
            return self.exports.get(path)?.iter().find(|i| i.name == name).cloned();
        }
        let key = (path.to_path_buf(), name.to_string());
        if !self.step() || self.too_deep() || !self.seeking.insert(key.clone()) {
            return None;
        }
        let found = self.collect(path, Some(name)).and_then(|items| items.into_iter().find(|i| i.name == name));
        self.seeking.remove(&key);
        found
    }

    /// The exports of the module at `path` (None when it can't be parsed) - or, with `only`, those named `only`:
    /// re-exports followed only where they may export it.
    fn collect(&mut self, path: &Path, only: Option<&str>) -> Option<Vec<ApiItem>> {
        let (module, tags) = self.parse(path)?;
        let wanted = |name: &str| only.is_none_or(|o| o == name);
        let file = self.rel(path);
        let locals = self.locals(path, &module, &file, &tags);
        let (bindings, overloads) = (&locals.0, &locals.1);
        let mut out: Vec<ApiItem> = Vec::new();
        // (each name's place in `out`: an index module re-exports thousands)
        let mut at: HashMap<String, usize> = HashMap::new();
        // (a name declared again - a function's overloads - is its first item: `with_overloads` carries the rest)
        let mut push = |out: &mut Vec<ApiItem>, item: ApiItem| match at.get(&item.name) {
            None => {
                at.insert(item.name.clone(), out.len());
                out.push(item)
            }
            // a class (function, interface, enum) merged with a namespace of the same name (`class X {}` and
            // `namespace X {}`): the class is the API, whichever is declared first
            Some(&i) => merge_declaration(&mut out[i], item),
        };
        for item in &module.body {
            let ModuleItem::ModuleDecl(decl) = item else { continue };
            match decl {
                // (looking for one name: a declaration of others isn't read)
                ModuleDecl::ExportDecl(e) if only.is_some_and(|o| declared_names(&e.decl).is_some_and(|n| !n.iter().any(|n| n == o))) => {}
                ModuleDecl::ExportDecl(e) => {
                    for item in decl_items(&e.decl, &file, &tags).into_iter().filter(|i| wanted(&i.name)) {
                        let local = item.name.clone();
                        let mut item = with_overloads(item, overloads, &local);
                        item.release = item.release.or_else(|| tag_at(&tags, e.span.lo));
                        item.doc = item.doc.or_else(|| doc_at(&tags, e.span.lo));
                        push(&mut out, item);
                    }
                }
                ModuleDecl::ExportDefaultDecl(_) | ModuleDecl::ExportDefaultExpr(_) if !wanted("default") => {}
                ModuleDecl::ExportDefaultDecl(e) => {
                    let mut item = match &e.decl {
                        // a default class is a class: its members compared like a named one's
                        DefaultDecl::Class(c) => {
                            let decl = Decl::Class(ClassDecl { ident: c.ident.clone().unwrap_or_else(|| Ident::new_no_ctxt("default".into(), c.class.span)), declare: false, class: c.class.clone() });
                            let mut i = decl_items(&decl, &file, &tags).remove(0);
                            let (_, signature) = default_decl_signature(&e.decl);
                            i.name = "default".into();
                            i.signature = signature;
                            i
                        }
                        _ => {
                            let (kind, signature) = default_decl_signature(&e.decl);
                            ApiItem { name: "default".into(), kind, signature, file: file.clone(), ..Default::default() }
                        }
                    };
                    item.release = tag_at(&tags, e.span.lo);
                    item.doc = item.doc.or_else(|| doc_at(&tags, e.span.lo));
                    push(&mut out, with_overloads(item, &overloads, "default"));
                }
                ModuleDecl::ExportDefaultExpr(e) => {
                    let item = match &*e.expr {
                        Expr::Ident(i) => self.binding_item(path, &bindings, &i.sym, "default"),
                        expr => Some(ApiItem { name: "default".into(), kind: expr_kind(expr).into(), signature: format!("export default {}", expr_signature(expr)), file: file.clone(), type_only: false, summary: String::new(), members: Vec::new(), value: value_preview(expr), ..Default::default() }),
                    };
                    if let Some(item) = item {
                        push(&mut out, item);
                    }
                }
                ModuleDecl::ExportNamed(e) => {
                    for spec in &e.specifiers {
                        match spec {
                            ExportSpecifier::Named(n) => {
                                let orig = export_name(&n.orig);
                                let exported = n.exported.as_ref().map(export_name).unwrap_or_else(|| orig.clone());
                                if !wanted(&exported) {
                                    continue;
                                }
                                let item = match &e.src {
                                    Some(src) => self.import_item(path, &src.value.to_atom_lossy(), &orig, &exported),
                                    None => self.binding_item(path, &bindings, &orig, &exported),
                                };
                                if let Some(mut item) = item {
                                    item.type_only |= e.type_only || n.is_type_only;
                                    push(&mut out, item);
                                }
                            }
                            ExportSpecifier::Namespace(n) => {
                                let name = export_name(&n.name);
                                if !wanted(&name) {
                                    continue;
                                }
                                let src = e.src.as_ref().map(|s| s.value.to_atom_lossy().to_string()).unwrap_or_default();
                                // its exports are its members: one removed breaks `ns.x`
                                let members = self.resolve(path, &src).filter(|t| is_code(t)).map(|t| module_members(&self.exports_of(&t))).unwrap_or_default();
                                push(&mut out, ApiItem { name: name.clone(), kind: "module".into(), signature: format!("export * as {name} from '{src}'"), file: file.clone(), type_only: e.type_only, summary: String::new(), members, ..Default::default() });
                            }
                            ExportSpecifier::Default(d) if wanted(&d.exported.sym) => {
                                let src = e.src.as_ref().map(|s| s.value.to_atom_lossy().to_string()).unwrap_or_default();
                                if let Some(item) = self.import_item(path, &src, "default", &d.exported.sym) {
                                    push(&mut out, item);
                                }
                            }
                            ExportSpecifier::Default(_) => {}
                        }
                    }
                }
                ModuleDecl::ExportAll(e) => {
                    let src = e.src.value.to_atom_lossy().to_string();
                    match self.resolve(path, &src) {
                        Some(target) if !is_code(&target) => {}
                        Some(target) => match only {
                            None => {
                                for mut item in self.exports_of(&target) {
                                    if item.name != "default" {
                                        item.type_only |= e.type_only;
                                        push(&mut out, item);
                                    }
                                }
                            }
                            Some("default") => {}
                            // (a module that can't export it isn't read for it)
                            Some(name) if !self.export_names(&target).contains(name) => {}
                            Some(name) => {
                                if let Some(mut item) = self.export_named(&target, name) {
                                    item.type_only |= e.type_only;
                                    push(&mut out, item);
                                }
                            }
                        },
                        None if only.is_some() => {}
                        None => {
                            // another package's exports, re-exported: what its installed types export, when they're
                            // there (an export moved into a sibling package is still exported, through this)
                            let members = self.installed_exports(path, &src).map(|items| module_members(&items)).unwrap_or_default();
                            push(&mut out, ApiItem { name: format!("* from {src}"), kind: "module".into(), signature: format!("export * from '{src}'"), file: file.clone(), type_only: e.type_only, summary: String::new(), members, ..Default::default() })
                        }
                    }
                }
                _ => {}
            }
        }
        // a class or interface declared here: with what it inherits from the bases it extends
        for item in out.iter_mut().filter(|i| matches!(i.kind.as_str(), "class" | "interface") && i.file == file) {
            self.inherit(path, &bindings, item, 0);
        }
        // a const that aliases a function or a class's (static) method this package declares: its signature
        for item in out.iter_mut().filter(|i| i.kind == "variable" && i.file == file) {
            if let Some(resolved) = self.alias_signature(path, &bindings, item) {
                item.summary = one_line(resolved.lines().next().unwrap_or_default());
                item.signature = format!("{}\n{resolved}", item.signature);
            }
        }
        Some(out)
    }

    /// A class's or interface's members with those of the bases it extends: each base resolved where it's declared
    /// (this module, another file, a workspace package, or - for a class - an installed package's types), its
    /// members not declared here again added with `from` naming it (a constructor only when the class has none), and
    /// a base whose members can't be read (a mixin call, a global, a package that isn't installed) named in
    /// `unresolved_bases`. So a member moved into a base the class now extends is still the class's.
    fn inherit(&mut self, path: &Path, bindings: &HashMap<String, Binding>, item: &mut ApiItem, depth: usize) {
        if depth > 8 || item.members.iter().any(|m| m.from.is_some()) || !item.unresolved_bases.is_empty() {
            return;
        }
        let class = item.kind == "class";
        for base in extends_of(&item.summary) {
            let mut found = Vec::new();
            // (past the budget, a base isn't read: what it brings is reviewed)
            let read = self.step() && !self.too_deep();
            let resolved = read && self.resolve_base(path, bindings, &base, class, depth, &mut found);
            if !resolved {
                // (the global `Error`: read, and bound nowhere in the file - an `Error` imported or declared here is
                // another type)
                if read && base.trim() == "Error" && !bindings.contains_key("Error") {
                    item.extends_global_error = true;
                }
                item.unresolved_bases.push(base.clone());
            }
            for b in found {
                item.unresolved_bases.extend(b.unresolved_bases.iter().cloned());
                item.extends_global_error |= b.extends_global_error;
                let label = b.name.clone();
                let has_constructor = item.members.iter().any(|m| m.kind == "constructor");
                // (by name and staticness, looked up - not searched: a base may bring hundreds of members)
                let own: HashSet<(String, bool)> = item.members.iter().filter(|x| x.from.is_none()).map(|x| (x.name.clone(), x.is_static)).collect();
                let mut brought: HashSet<(String, bool, String)> = item.members.iter().filter(|x| x.from.is_some()).map(|x| (x.name.clone(), x.is_static, x.signature.clone())).collect();
                for m in b.members.iter().filter(|m| !m.internal) {
                    // declared here again: the class's own (an override); a constructor only when it declares none
                    let own = if m.kind == "constructor" { has_constructor } else { own.contains(&(m.name.clone(), m.is_static)) };
                    // (an interface member another base already brought: once)
                    if !own && brought.insert((m.name.clone(), m.is_static, m.signature.clone())) {
                        item.members.push(ApiMember { from: Some(m.from.clone().unwrap_or_else(|| label.clone())), ..m.clone() });
                    }
                }
            }
        }
        item.unresolved_bases.dedup();
    }

    /// The class or interface a base expression (`Base`, `Base<T>`, `ns.Base`, `Mixin(Base)`) stands for, into
    /// `found`; false when what it brings can't all be read (a mixin's own members, a name declared nowhere here).
    fn resolve_base(&mut self, path: &Path, bindings: &HashMap<String, Binding>, base: &str, class: bool, depth: usize, found: &mut Vec<ApiItem>) -> bool {
        let base = base.trim();
        // `Mixin(Base)`: what the mixin adds is a call's result - Base's members are still inherited
        if let Some(open) = base.find('(').filter(|i| !base[..*i].contains('<')) {
            let args = base[open + 1..].trim_end().strip_suffix(')').unwrap_or(&base[open + 1..]);
            for a in split_top(args, ',') {
                let a = a.trim();
                if !a.is_empty() && a.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$') {
                    self.resolve_base(path, bindings, a, class, depth, found);
                }
            }
            return false;
        }
        let name = base.split('<').next().unwrap_or(base).trim();
        let wanted = |i: &ApiItem| i.kind == if class { "class" } else { "interface" } || (!class && i.kind == "type" && !i.members.is_empty());
        let item = match name.split_once('.') {
            // `ns.Base`: a namespace import's export
            Some((ns, member)) => match bindings.get(ns) {
                Some(Binding::Import { src, imported }) if imported == "*" => {
                    let (src, member) = (src.clone(), member.to_string());
                    match self.resolve(path, &src).filter(|t| is_code(t)) {
                        Some(t) => self.export_named(&t, &member),
                        None if class => self.installed_export(path, &src, &member),
                        None => None,
                    }
                }
                _ => None,
            },
            None => match bindings.get(name) {
                Some(Binding::Item(i)) => {
                    let mut i = i.clone();
                    self.inherit(path, bindings, &mut i, depth + 1);
                    Some(i)
                }
                Some(Binding::Import { src, imported }) => {
                    let (src, imported) = (src.clone(), imported.clone());
                    let problems = self.problems.len();
                    let i = self.import_item(path, &src, &imported, name);
                    self.problems.truncate(problems);
                    match i {
                        Some(i) if i.kind == "re-export" && class => self.installed_export(path, &src, &imported),
                        other => other,
                    }
                }
                None => None,
            },
        };
        match item.filter(|i| wanted(i)) {
            Some(i) => {
                found.push(ApiItem { name: name.to_string(), ..i });
                true
            }
            None => false,
        }
    }

    /// Export `name` of an installed package (`src` from `path`), read from its type declarations: a base class
    /// from another package.
    fn installed_export(&mut self, path: &Path, src: &str, name: &str) -> Option<ApiItem> {
        let file = self.installed_types(path, src)?;
        let problems = self.problems.len();
        let item = self.export_named(&file, name);
        self.problems.truncate(problems);
        item
    }

    /// The exports of an installed package (`src` from `path`), read from its type declarations; None when it has
    /// none here. Its parse problems aren't the package's.
    fn installed_exports(&mut self, path: &Path, src: &str) -> Option<Vec<ApiItem>> {
        let file = self.installed_types(path, src)?;
        let problems = self.problems.len();
        let items = self.exports_of(&file);
        self.problems.truncate(problems);
        Some(items)
    }

    /// `const x = Y` / `const x = Y.m` (zod: `const recordType = ZodRecord.create`): the signature of what it
    /// aliases when this package declares it - a function's (all its overloads), a class's, or a class member's (all
    /// its overloads, static ones first). Syntax only: the const's type isn't inferred, the name is followed.
    fn alias_signature(&mut self, path: &Path, bindings: &HashMap<String, Binding>, item: &ApiItem) -> Option<String> {
        let rest = item.signature.strip_prefix("const ")?;
        let (_, rhs) = rest.split_once(" = ")?;
        let ident = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') && !s.starts_with(|c: char| c.is_ascii_digit());
        let (base, member) = match rhs.split_once('.') {
            Some((b, m)) if ident(b) && ident(m) => (b, Some(m)),
            None if ident(rhs) => (rhs, None),
            _ => return None,
        };
        let target = match bindings.get(base)? {
            Binding::Item(i) => i.clone(),
            Binding::Import { src, imported } => {
                let (src, imported) = (src.clone(), imported.clone());
                self.import_item(path, &src, &imported, base)?
            }
        };
        match member {
            // a function, a class, or a const holding a function (`const useX = (…): R => …`, its signature has `=>`)
            None => (matches!(target.kind.as_str(), "function" | "class") || (target.kind == "variable" && target.signature.contains("=>"))).then(|| target.signature.clone()),
            Some(m) if target.kind == "class" => {
                let named: Vec<&ApiMember> = target.members.iter().filter(|x| x.name == m).collect();
                let statics: Vec<&ApiMember> = named.iter().copied().filter(|x| x.is_static).collect();
                let pick = if statics.is_empty() { named } else { statics };
                (!pick.is_empty()).then(|| pick.iter().map(|x| x.signature.as_str()).collect::<Vec<_>>().join("\n"))
            }
            Some(_) => None,
        }
    }

    /// The item a local name of `path` stands for, exported as `exported`.
    fn binding_item(&mut self, path: &Path, bindings: &HashMap<String, Binding>, local: &str, exported: &str) -> Option<ApiItem> {
        match bindings.get(local)? {
            Binding::Item(item) => Some(ApiItem { name: exported.to_string(), ..item.clone() }),
            Binding::Import { src, imported } => {
                let (src, imported) = (src.clone(), imported.clone());
                self.import_item(path, &src, &imported, exported)
            }
        }
    }

    /// Export `name` of the module `src` imports from `path`, exported again as `exported`.
    fn import_item(&mut self, path: &Path, src: &str, name: &str, exported: &str) -> Option<ApiItem> {
        if let Some(target) = self.resolve(path, src).filter(|t| !is_code(t)) {
            // a style, document or asset module: exported as a value, not parsed
            let signature = if name == exported { format!("export {{ {name} }} from '{src}'") } else { format!("export {{ {name} as {exported} }} from '{src}'") };
            return Some(ApiItem { name: exported.to_string(), kind: "asset".into(), signature, file: self.rel(&target), type_only: false, summary: String::new(), members: Vec::new(), ..Default::default() });
        }
        let Some(target) = self.resolve(path, src) else {
            // another package's export, re-exported
            let signature = if name == exported { format!("export {{ {name} }} from '{src}'") } else { format!("export {{ {name} as {exported} }} from '{src}'") };
            return Some(ApiItem { name: exported.to_string(), kind: "re-export".into(), signature, file: src.to_string(), type_only: false, summary: String::new(), members: Vec::new(), ..Default::default() });
        };
        if name == "*" {
            let members = module_members(&self.exports_of(&target));
            return Some(ApiItem { name: exported.to_string(), kind: "module".into(), signature: format!("export * as {exported} from '{src}'"), file: self.rel(&target), type_only: false, summary: String::new(), members, ..Default::default() });
        }
        let found = self.export_named(&target, name);
        if found.is_none() {
            self.problems.push((format!("{} → {src}", self.rel(path)), format!("no export named {name}")));
            // another workspace package followed in, whose API as read here lacks the name: the re-export stays as
            // written (what it was before packages were followed), never dropped
            if !src.starts_with('.') {
                let signature = if name == exported { format!("export {{ {name} }} from '{src}'") } else { format!("export {{ {name} as {exported} }} from '{src}'") };
                return Some(ApiItem { name: exported.to_string(), kind: "re-export".into(), signature, file: src.to_string(), type_only: false, summary: String::new(), members: Vec::new(), ..Default::default() });
            }
        }
        found.map(|i| ApiItem { name: exported.to_string(), ..i })
    }
}

/// A module's exports as the members of a namespace that re-exports it (`export * as ns`, `export * from 'pkg'`):
/// each by name, kind and one-line signature; `@internal` ones aren't API.
fn module_members(items: &[ApiItem]) -> Vec<ApiMember> {
    items
        .iter()
        .filter(|i| !i.name.starts_with("* from "))
        .map(|i| {
            let summary = if i.summary.is_empty() { one_line(&i.signature) } else { one_line(&i.summary) };
            ApiMember { internal: i.release.as_deref() == Some("internal"), release: i.release.clone().filter(|r| r != "internal"), doc: i.doc.clone(), value: i.value.clone(), ..member(i.name.clone(), &i.kind, summary, false) }
        })
        .collect()
}

/// `path` with its `.` and `..` components resolved, so a module has one path however it's reached (`a/b/../c.ts` is
/// `a/c.ts`). Lexically - but a `..` after a link (a pnpm package directory) goes where the file system goes: up
/// from the link's target.
fn normalized(path: PathBuf) -> PathBuf {
    use std::path::Component;
    if !path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return path;
    }
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                if std::fs::symlink_metadata(&out).is_ok_and(|m| m.file_type().is_symlink()) {
                    match std::fs::canonicalize(&out) {
                        Ok(real) => out = real,
                        Err(_) => return path,
                    }
                }
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// The type declarations of an installed package `spec` (`pkg`, `@scope/pkg`, `pkg/sub`), from the nearest
/// `node_modules` above `from`: its package.json's `types`/`typings`, its `exports` `types` condition, else the
/// `.d.ts` beside its `main` or `index.d.ts`.
fn installed_types(from: &Path, spec: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = spec.split('/').collect();
    let (pkg, sub) = if spec.starts_with('@') { (parts.get(..2)?.join("/"), parts[2..].join("/")) } else { (parts[0].to_string(), parts[1..].join("/")) };
    let mut dir = from.parent();
    while let Some(d) = dir {
        let root = d.join("node_modules").join(&pkg);
        if root.join("package.json").is_file() {
            return declaration_entry(&root, &sub);
        }
        dir = d.parent();
    }
    None
}

/// The declaration file of a package directory's entry (`sub` empty) or subpath.
fn declaration_entry(root: &Path, sub: &str) -> Option<PathBuf> {
    let pj: Value = std::fs::read_to_string(root.join("package.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    let key = if sub.is_empty() { ".".to_string() } else { format!("./{sub}") };
    let mut candidates: Vec<String> = Vec::new();
    fn types_of(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                if let Some(t) = m.get("types").and_then(|t| t.as_str()) {
                    out.push(t.to_string());
                }
                for (k, x) in m {
                    if k != "types" {
                        types_of(x, out);
                    }
                }
            }
            Value::String(s) if s.ends_with(".d.ts") || s.ends_with(".d.mts") || s.ends_with(".d.cts") => out.push(s.clone()),
            _ => {}
        }
    }
    match &pj["exports"] {
        Value::Object(m) if m.keys().any(|k| k.starts_with('.')) => types_of(m.get(&key).unwrap_or(&Value::Null), &mut candidates),
        other if sub.is_empty() => types_of(other, &mut candidates),
        _ => {}
    }
    if sub.is_empty() {
        for k in ["types", "typings"] {
            candidates.extend(pj[k].as_str().map(String::from));
        }
        if let Some(m) = pj["main"].as_str() {
            candidates.extend(declaration_beside(m));
        }
        candidates.push("index.d.ts".into());
    } else {
        candidates.push(format!("{sub}.d.ts"));
        candidates.push(format!("{sub}/index.d.ts"));
    }
    candidates.into_iter().map(|c| root.join(c.trim_start_matches("./"))).find(|p| p.is_file())
}

/// The declaration files that may sit beside a JavaScript file: `index.js` → `index.d.ts`, `x.cjs` → `x.d.cts`.
fn declaration_beside(js: &str) -> Vec<String> {
    let js = js.trim_start_matches("./");
    for (ext, decl) in [(".mjs", ".d.mts"), (".cjs", ".d.cts"), (".jsx", ".d.ts"), (".js", ".d.ts")] {
        if let Some(stem) = js.strip_suffix(ext) {
            return vec![format!("{stem}{decl}"), format!("{stem}.d.ts")];
        }
    }
    Vec::new()
}

/// A module bitx parses (JavaScript or TypeScript), not a style, document or asset one.
fn is_code(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()), Some("ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs"))
}

/// Each declaration's doc comment, by where the declaration starts: its TSDoc release tag (`@internal`, `@alpha`,
/// `@beta`, `@experimental`) and its text.
type Tags = HashMap<swc_common::BytePos, DocComment>;

#[derive(Debug, Clone, Default)]
struct DocComment {
    release: Option<&'static str>,
    text: Option<String>,
}

fn tag_at(tags: &Tags, pos: swc_common::BytePos) -> Option<String> {
    tags.get(&pos).and_then(|d| d.release).map(|t| t.to_string())
}

fn doc_at(tags: &Tags, pos: swc_common::BytePos) -> Option<String> {
    tags.get(&pos).and_then(|d| d.text.clone())
}

/// A `/** … */` comment's text: each line without its leading `*`, the common indentation gone, blank edges trimmed.
fn doc_text(raw: &str) -> Option<String> {
    let lines: Vec<&str> = raw.lines().map(|l| l.trim_start()).map(|l| l.strip_prefix('*').unwrap_or(l)).collect();
    // (counted and cut in characters: a comment's indentation may be a full-width or non-breaking space)
    let indent = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.chars().take_while(|c| c.is_whitespace()).count()).min().unwrap_or(0);
    fn dedent(l: &str, indent: usize) -> &str {
        let cut = l.char_indices().take(indent).take_while(|(_, c)| c.is_whitespace()).last().map(|(i, c)| i + c.len_utf8()).unwrap_or(0);
        &l[cut..]
    }
    let text: Vec<&str> = lines.iter().map(|l| dedent(l, indent)).map(|l| l.trim_end()).collect();
    let text = text.join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// A doc comment's release tag: `@internal`, `@alpha`, `@beta` or `@experimental` as a whole word.
fn release_tag(doc: &str) -> Option<&'static str> {
    ["internal", "alpha", "beta", "experimental"].into_iter().find(|t| {
        doc.match_indices(&format!("@{t}")).any(|(i, m)| !doc[i + m.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-') && (i == 0 || !doc[..i].ends_with('{')))
    })
}

fn parse_module(path: &Path) -> Result<(Module, Tags)> {
    let src = std::fs::read_to_string(path)?;
    let name = path.to_string_lossy();
    let syntax = if name.ends_with(".ts") || name.ends_with(".mts") || name.ends_with(".cts") {
        Syntax::Typescript(TsSyntax { decorators: true, dts: name.ends_with(".d.ts"), ..Default::default() })
    } else if name.ends_with(".tsx") {
        Syntax::Typescript(TsSyntax { tsx: true, decorators: true, ..Default::default() })
    } else {
        Syntax::Es(EsSyntax { jsx: true, decorators: true, ..Default::default() })
    };
    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(Lrc::new(FileName::Custom(name.to_string())), src);
    let comments = swc_common::comments::SingleThreadedComments::default();
    let mut parser = Parser::new(syntax, StringInput::from(&*fm), Some(&comments));
    let module = parser.parse_module().map_err(|e| anyhow!("parse error: {:?}", e.kind()))?;
    let (leading, _) = comments.borrow_all();
    // the doc comment right before a declaration (its last `/** */`)
    let tags = leading
        .iter()
        .filter_map(|(pos, cs)| {
            let doc = cs.iter().rev().find(|c| c.kind == swc_common::comments::CommentKind::Block && c.text.starts_with('*'))?;
            // (`/**` leaves a leading `*` in the comment's text)
            Some((*pos, DocComment { release: release_tag(&doc.text), text: doc_text(&doc.text[1..]) }))
        })
        .collect();
    Ok((module, tags))
}

/// TypeScript overloads: for each function declared more than once in a module, its body-less declarations'
/// (signature, summary) - what a caller sees (the implementation's signature isn't). Functions declared once aren't
/// listed: their item is the declaration itself.
fn overloads_of(module: &Module) -> HashMap<String, Vec<(String, String)>> {
    let mut decls: HashMap<String, Vec<&FnDecl>> = HashMap::new();
    // `export default function f(…): T;` overloads (redux's compose, uuid's v1ToV6), under "default"
    let mut defaults: Vec<&FnExpr> = Vec::new();
    for item in &module.body {
        let f = match item {
            ModuleItem::Stmt(Stmt::Decl(Decl::Fn(f))) => f,
            ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(ExportDecl { decl: Decl::Fn(f), .. })) => f,
            ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(ExportDefaultDecl { decl: DefaultDecl::Fn(f), .. })) => {
                defaults.push(f);
                continue;
            }
            _ => continue,
        };
        decls.entry(f.ident.sym.to_string()).or_default().push(f);
    }
    let default_sigs: Vec<(String, String)> = if defaults.len() > 1 {
        defaults
            .iter()
            .filter(|f| f.function.body.is_none())
            .map(|f| {
                let (_, s) = default_decl_signature(&DefaultDecl::Fn((*f).clone()));
                let summary = one_line(&s);
                (s, summary)
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut out: HashMap<String, Vec<(String, String)>> = decls
        .into_iter()
        .filter(|(_, ds)| ds.len() > 1)
        .filter_map(|(name, ds)| {
            let sigs: Vec<(String, String)> = ds
                .iter()
                .filter(|d| d.function.body.is_none())
                .map(|d| {
                    let mut f = (*d).clone();
                    strip_function(&mut f.function);
                    f.declare = false;
                    (code(&Decl::Fn(f.clone())), fn_summary(&f.ident.sym, &f.function))
                })
                .collect();
            (!sigs.is_empty()).then_some((name, sigs))
        })
        .collect();
    if !default_sigs.is_empty() {
        out.insert("default".into(), default_sigs);
    }
    out
}

/// A function item with its overloads, when it has them: every overload's signature, one per line (so removing or
/// changing one changes the signature), and the first one's summary with how many more there are.
fn with_overloads(mut item: ApiItem, overloads: &HashMap<String, Vec<(String, String)>>, local: &str) -> ApiItem {
    if item.kind == "function" {
        if let Some(sigs) = overloads.get(local) {
            item.signature = sigs.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>().join("\n");
            item.summary = match sigs.len() {
                1 => sigs[0].1.clone(),
                n => format!("{} (+{} overloads)", sigs[0].1, n - 1),
            };
            // each overload a member too, so a diff pairs them one by one (an overload added is a feature, a changed
            // one is judged like any signature) - one declaration is a plain function
            item.members = if sigs.len() > 1 { sigs.iter().map(|(_, summary)| member(local.to_string(), "overload", one_line(summary), false)).collect() } else { Vec::new() };
        }
    }
    item
}

/// Names declared or imported at the top level of a module.
fn local_bindings(module: &Module, file: &str, tags: &Tags) -> HashMap<String, Binding> {
    let overloads = overloads_of(module);
    let mut out = HashMap::new();
    for item in &module.body {
        match item {
            ModuleItem::Stmt(Stmt::Decl(d)) => {
                for i in decl_items(d, file, tags) {
                    let local = i.name.clone();
                    let i = with_overloads(i, &overloads, &local);
                    match out.get_mut(&local) {
                        Some(Binding::Item(prev)) if merges_over(prev, &i) || merges_over(&i, prev) || (prev.kind == "interface" && matches!(i.kind.as_str(), "variable" | "function")) => merge_declaration(prev, i),
                        _ => {
                            out.insert(local.clone(), Binding::Item(i));
                        }
                    }
                }
            }
            ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(e)) => {
                for i in decl_items(&e.decl, file, tags) {
                    let local = i.name.clone();
                    let mut i = with_overloads(i, &overloads, &local);
                    i.release = i.release.or_else(|| tag_at(tags, e.span.lo));
                    i.doc = i.doc.or_else(|| doc_at(tags, e.span.lo));
                    // (an interface and the const of its name: the interface is what a base names)
                    match out.get_mut(&local) {
                        Some(Binding::Item(prev)) if merges_over(prev, &i) || merges_over(&i, prev) || (prev.kind == "interface" && matches!(i.kind.as_str(), "variable" | "function")) => merge_declaration(prev, i),
                        _ => {
                            out.insert(local.clone(), Binding::Item(i));
                        }
                    }
                }
            }
            ModuleItem::ModuleDecl(ModuleDecl::Import(imp)) => {
                let src = imp.src.value.to_atom_lossy().to_string();
                for s in &imp.specifiers {
                    let (local, imported) = match s {
                        ImportSpecifier::Named(n) => (n.local.sym.to_string(), n.imported.as_ref().map(export_name).unwrap_or_else(|| n.local.sym.to_string())),
                        ImportSpecifier::Default(d) => (d.local.sym.to_string(), "default".to_string()),
                        ImportSpecifier::Namespace(n) => (n.local.sym.to_string(), "*".to_string()),
                    };
                    out.insert(local, Binding::Import { src: src.clone(), imported });
                }
            }
            _ => {}
        }
    }
    out
}

/// The names a declaration declares, as `decl_items` names its items - None when that can't be told without them.
fn declared_names(decl: &Decl) -> Option<Vec<String>> {
    Some(match decl {
        Decl::Fn(f) => vec![f.ident.sym.to_string()],
        Decl::Class(c) => vec![c.ident.sym.to_string()],
        Decl::TsInterface(i) => vec![i.id.sym.to_string()],
        Decl::TsTypeAlias(t) => vec![t.id.sym.to_string()],
        Decl::TsEnum(e) => vec![e.id.sym.to_string()],
        _ => return None,
    })
}

fn export_name(n: &ModuleExportName) -> String {
    match n {
        ModuleExportName::Ident(i) => i.sym.to_string(),
        ModuleExportName::Str(s) => s.value.to_atom_lossy().to_string(),
    }
}

fn code<N: swc_ecma_codegen::Node>(node: &N) -> String {
    swc_ecma_codegen::to_code(node).trim().trim_end_matches(';').to_string()
}

/// The items a declaration introduces, each with its body-less signature.
fn decl_items(decl: &Decl, file: &str, tags: &Tags) -> Vec<ApiItem> {
    use swc_common::Spanned;
    let release = tag_at(tags, decl.span().lo);
    let doc = doc_at(tags, decl.span().lo);
    let item = |name: String, kind: &str, signature: String| ApiItem { summary: one_line(&signature), name, kind: kind.into(), signature, file: file.to_string(), release: release.clone(), doc: doc.clone(), ..Default::default() };
    match decl {
        Decl::Fn(f) => {
            let refs = function_refs(&f.function);
            let mut f = f.clone();
            strip_function(&mut f.function);
            f.declare = false;
            let mut i = item(f.ident.sym.to_string(), "function", code(&Decl::Fn(f.clone())));
            i.summary = fn_summary(&f.ident.sym, &f.function);
            i.refs = refs;
            vec![i]
        }
        Decl::Class(c) => {
            // an untyped property holding a function (`static create = (p?: P): T => …`): its signature is read from
            // the declaration before stripping drops the value
            let with_values = class_members(&c.class, tags);
            let refs = class_refs(&c.class);
            let mut c = c.clone();
            strip_class(&mut c.class);
            c.declare = false;
            let mut i = item(c.ident.sym.to_string(), "class", code(&Decl::Class(c.clone())));
            i.refs = refs;
            i.members = class_members(&c.class, tags)
                .into_iter()
                .map(|m| match with_values.iter().find(|v| m.kind == "property" && v.kind == "property" && v.name == m.name && v.is_static == m.is_static && m.signature == m.name) {
                    Some(v) => ApiMember { signature: v.signature.clone(), ..m },
                    None => m,
                })
                .collect();
            i.summary = class_summary(&c.ident.sym, &c.class);
            vec![i]
        }
        Decl::Var(v) => v
            .decls
            .iter()
            .flat_map(|d| {
                let kind = match v.kind {
                    VarDeclKind::Const => "const",
                    VarDeclKind::Let => "let",
                    VarDeclKind::Var => "var",
                };
                let Pat::Ident(b) = &d.name else {
                    // `const { a, b } = f()`: each name, with where it comes from
                    let from = d.init.as_deref().map(|i| match i {
                        Expr::Call(c) => match &c.callee {
                            Callee::Expr(e) => format!(" = {}(…)", code(&**e)),
                            _ => " = call".to_string(),
                        },
                        other => format!(" = {}", expr_kind(other)),
                    });
                    let mut names = Vec::new();
                    pat_names(&d.name, &mut names);
                    return names.into_iter().map(|n| item(n.clone(), "variable", format!("{kind} {{ {n} }}{}", from.clone().unwrap_or_default()))).collect::<Vec<_>>();
                };
                let ty = match (&b.type_ann, d.init.as_deref()) {
                    (Some(t), _) => format!(": {}", code(&*t.type_ann)),
                    (None, Some(init)) => var_init_signature(init),
                    (None, None) => String::new(),
                };
                let mut it = item(b.id.sym.to_string(), "variable", format!("{kind} {}{ty}", b.id.sym));
                // an object of constants (`const Colors = { primary: '…' } as const`, `Object.freeze({…})`): its keys
                // are API - one removed breaks `Colors.primary` (an untyped one only: a typed const has its type)
                if b.type_ann.is_none() {
                    it.members = d.init.as_deref().map(object_keys).unwrap_or_default();
                }
                vec![it]
            })
            .collect(),
        Decl::TsInterface(i) => {
            let mut it = item(i.id.sym.to_string(), "interface", code(&Decl::TsInterface(i.clone())));
            it.members = interface_members(&i.body.body, tags);
            let ext: Vec<String> = i.extends.iter().map(code).collect();
            it.summary = format!("interface {}{}{}", i.id.sym, i.type_params.as_ref().map(|t| code(&**t)).unwrap_or_default(), if ext.is_empty() { String::new() } else { format!(" extends {}", ext.join(", ")) });
            vec![it]
        }
        Decl::TsTypeAlias(t) => {
            let mut it = item(t.id.sym.to_string(), "type", code(&Decl::TsTypeAlias(t.clone())));
            // an object type (`type X = { a: string; b?: number }`) is compared member by member, as an interface is:
            // to its callers it is one - an optional property added is a feature, not a whole type changed
            if let TsType::TsTypeLit(lit) = &*t.type_ann {
                it.members = interface_members(&lit.members, tags);
                it.summary = format!("type {}{} = {{…}}", t.id.sym, t.type_params.as_ref().map(|p| code(&**p)).unwrap_or_default());
            }
            vec![it]
        }
        Decl::TsEnum(e) => {
            let mut it = item(e.id.sym.to_string(), "enum", code(&Decl::TsEnum(e.clone())));
            let names: Vec<String> = e.members.iter().map(|m| match &m.id {
                TsEnumMemberId::Ident(i) => i.sym.to_string(),
                TsEnumMemberId::Str(s) => s.value.to_atom_lossy().to_string(),
            }).collect();
            it.summary = format!("enum {} {{ {} }}", e.id.sym, names.join(", "));
            it.members = e
                .members
                .iter()
                .zip(names.iter())
                .map(|(m, n)| member(n.clone(), "member", match &m.init {
                    Some(init) => format!("{n} = {}", one_line(&code(&**init))),
                    None => n.clone(),
                }, false))
                .collect();
            vec![it]
        }
        Decl::TsModule(m) => {
            let name = match &m.id {
                TsModuleName::Ident(i) => i.sym.to_string(),
                TsModuleName::Str(s) => s.value.to_atom_lossy().to_string(),
            };
            let mut it = item(name, "namespace", code(&Decl::TsModule(m.clone())));
            // its exported declarations are its members: one removed breaks `NS.x`
            if let Some(TsNamespaceBody::TsModuleBlock(block)) = &m.body {
                for el in &block.body {
                    if let ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(e)) = el {
                        for inner in decl_items(&e.decl, file, tags) {
                            it.members.push(ApiMember { release: inner.release.clone().filter(|r| r != "internal"), internal: inner.release.as_deref() == Some("internal"), ..member(inner.name.clone(), &inner.kind, one_line(&inner.summary), false) });
                        }
                    }
                }
                it.summary = format!("namespace {}", it.name);
            }
            vec![it]
        }
        _ => Vec::new(),
    }
}

/// Whether `new`, declared under the same name as `existing`, is the one to keep: a class, function, interface or enum
/// over the namespace merged with it (TypeScript's declaration merging), and an interface or class over a const of
/// the same name (`interface ZodString extends _ZodString<…>` and `const ZodString: $constructor<ZodString>`): its
/// members, and what it inherits, are the type's surface - an interface over a function of its name, too.
fn merges_over(existing: &ApiItem, new: &ApiItem) -> bool {
    (existing.kind == "namespace" && matches!(new.kind.as_str(), "class" | "function" | "interface" | "enum"))
        || (existing.kind == "variable" && matches!(new.kind.as_str(), "class" | "interface"))
        || (existing.kind == "function" && new.kind == "interface")
}

/// `new`, declared under the same name as `existing`, merged into it: kept in its place when it `merges_over` it, an
/// interface's const of the same name kept whole as its `merged_const` either way (`diff` compares it).
fn merge_declaration(existing: &mut ApiItem, mut new: ApiItem) {
    if merges_over(existing, &new) {
        // (the value of the name: a const, or a function declared before the interface)
        if matches!(existing.kind.as_str(), "variable" | "function") {
            new.merged_const = Some(Box::new(existing.clone()));
        }
        *existing = new;
    } else if matches!(new.kind.as_str(), "variable" | "function") && existing.kind == "interface" {
        // (a function declared after the interface of its name is its value as a const is)
        existing.merged_const = Some(Box::new(new));
    }
}

/// The keys of an interface's const (`const Schema: { create(): Schema }`, `const Codes = { OK: 200 }`): (name, kind,
/// signature) each - from its object initializer's keys, else its written object type's members. Nothing when its
/// type isn't written as an object (`core.$constructor<X>`): what it has isn't read here.
fn value_keys(v: &ApiItem) -> Vec<(String, String, String)> {
    if v.kind != "variable" {
        return Vec::new();
    }
    if !v.members.is_empty() {
        return v.members.iter().filter(|m| !m.internal).map(|m| (m.name.clone(), if m.kind == "key" { "property".to_string() } else { m.kind.clone() }, m.signature.clone())).collect();
    }
    let sig = one_line(&v.signature);
    let Some(t) = sig.split_once(':').map(|(_, t)| t.trim()).filter(|t| t.starts_with('{')) else { return Vec::new() };
    let Some(end) = closing(t, 0) else { return Vec::new() };
    let mut out: Vec<(String, String, String)> = Vec::new();
    for part in split_top(&t[1..end], ';').iter().flat_map(|p| split_top(p, ',')) {
        let p = part.trim();
        let mut p = p.strip_prefix("readonly ").unwrap_or(p).trim_start();
        let word = |p: &str| -> String { p.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$').collect() };
        let mut name = word(p);
        // (an accessor: `get size(): number`)
        if (name == "get" || name == "set") && p[name.len()..].starts_with(' ') && !word(p[name.len()..].trim_start()).is_empty() {
            p = p[name.len()..].trim_start();
            name = word(p);
        }
        // (a call, construct or index signature isn't a key)
        let rest = p[name.len()..].trim_start().trim_start_matches('?').trim_start();
        if name.is_empty() || (name == "new" && (rest.starts_with('(') || rest.starts_with('<'))) {
            continue;
        }
        let kind = if rest.starts_with('(') || rest.starts_with('<') { "method" } else { "property" };
        if !out.iter().any(|(n, _, _)| *n == name) {
            out.push((name, kind.to_string(), p.to_string()));
        }
    }
    out
}

/// Whitespace collapsed: a multi-line signature on one line.
/// `s` (one line) with only the spaces that separate two words: `< const T extends X , U = Y >` →
/// `<const T extends X,U=Y>` - written any way, the same text, and its words (`const`, `extends`) still apart.
fn tight(s: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '\'');
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && word(c) && out.chars().last().is_some_and(word) {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    out
}

pub fn one_line(s: &str) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.replace("{ }", "{}").replace(";}", " }").replace("; }", " }")
}

/// A parameter as a caller sees it: no `readonly`/`private` property modifiers.
fn param_text(p: &str) -> String {
    let mut p = p.trim();
    for m in ["public ", "private ", "protected ", "readonly ", "override "] {
        while let Some(rest) = p.strip_prefix(m) {
            p = rest;
        }
    }
    one_line(p)
}

/// `name<T>(a: A, b?: B): R`
fn fn_summary(name: &str, f: &Function) -> String {
    let params: Vec<String> = f.params.iter().map(|p| param_text(&code(&p.pat))).collect();
    let tp = f.type_params.as_ref().map(|t| code(&**t)).unwrap_or_default();
    let ret = f.return_type.as_ref().map(|r| format!(": {}", one_line(&code(&*r.type_ann)))).unwrap_or_default();
    format!("{name}{tp}({}){ret}", params.join(", "))
}

fn class_summary(name: &str, c: &Class) -> String {
    let tp = c.type_params.as_ref().map(|t| code(&**t)).unwrap_or_default();
    let sup = c.super_class.as_ref().map(|s| format!(" extends {}", code(&**s))).unwrap_or_default();
    let imp: Vec<String> = c.implements.iter().map(code).collect();
    format!("class {name}{tp}{sup}{}", if imp.is_empty() { String::new() } else { format!(" implements {}", imp.join(", ")) })
}

fn prop_name(k: &PropName) -> String {
    match k {
        PropName::Ident(i) => i.sym.to_string(),
        PropName::Str(s) => s.value.to_atom_lossy().to_string(),
        PropName::Num(n) => n.value.to_string(),
        PropName::Computed(c) => format!("[{}]", code(&*c.expr)),
        PropName::BigInt(b) => b.value.to_string(),
    }
}

fn member(name: String, kind: &str, signature: String, is_static: bool) -> ApiMember {
    ApiMember { internal: name.starts_with('_'), name, kind: kind.into(), signature, is_static, ..Default::default() }
}

/// An exported object literal as written (nested objects and arrays included: a schema's fields are what it's
/// for), capped at [`VALUE_MAX`] characters; None for anything but an object literal. The app shows it on one line,
/// and whole when opened.
fn value_preview(e: &Expr) -> Option<String> {
    let obj = match e {
        Expr::Object(_) => e,
        Expr::TsAs(a) => return value_preview(&a.expr),
        Expr::TsSatisfies(s) => return value_preview(&s.expr),
        Expr::TsConstAssertion(a) => return value_preview(&a.expr),
        Expr::Paren(p) => return value_preview(&p.expr),
        _ => return None,
    };
    let text = code(obj);
    Some(if text.chars().count() > VALUE_MAX { format!("{}\n// … ({} more characters)", text.chars().take(VALUE_MAX).collect::<String>(), text.chars().count() - VALUE_MAX) } else { text })
}

const VALUE_MAX: usize = 20_000;

/// The keys of an object literal (`{ a: 1, b }`, `{…} as const`, `Object.freeze({…})`), each a member; none for
/// anything else, or an object spreading another (its keys aren't all here).
fn object_keys(e: &Expr) -> Vec<ApiMember> {
    object_keys_of(e, false)
}

/// (`literal`: under `as const` - a key set to a literal has its literal's type: `a: 'x'`)
fn object_keys_of(e: &Expr, literal: bool) -> Vec<ApiMember> {
    let object_keys = |e: &Expr| object_keys_of(e, literal);
    let obj = match e {
        Expr::Object(o) => o,
        Expr::TsAs(a) => return object_keys(&a.expr),
        Expr::TsSatisfies(s) => return object_keys(&s.expr),
        Expr::TsConstAssertion(a) => return object_keys_of(&a.expr, true),
        Expr::Paren(p) => return object_keys(&p.expr),
        Expr::Call(c) if matches!(&c.callee, Callee::Expr(f) if code(&**f) == "Object.freeze") && c.args.len() == 1 => return object_keys(&c.args[0].expr),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for p in &obj.props {
        let name = match p {
            PropOrSpread::Spread(_) => return Vec::new(),
            PropOrSpread::Prop(p) => match &**p {
                Prop::Shorthand(i) => i.sym.to_string(),
                Prop::KeyValue(kv) => prop_name(&kv.key),
                Prop::Method(m) => prop_name(&m.key),
                Prop::Getter(g) => prop_name(&g.key),
                Prop::Setter(s) => prop_name(&s.key),
                Prop::Assign(a) => a.key.sym.to_string(),
            },
        };
        if !out.iter().any(|m: &ApiMember| m.name == name) {
            let value = match p {
                PropOrSpread::Prop(p) if literal => match &**p {
                    Prop::KeyValue(kv) => const_literal(&kv.value),
                    _ => None,
                },
                _ => None,
            };
            let sig = value.map(|v| format!("{name}: {v}")).unwrap_or_else(|| name.clone());
            out.push(member(name, "key", sig, false));
        }
    }
    out
}

fn class_members(c: &Class, tags: &Tags) -> Vec<ApiMember> {
    use swc_common::Spanned;
    let mut out = Vec::new();
    for m in &c.body {
        let before = out.len();
        match m {
            ClassMember::Constructor(k) => {
                // `constructor(public x: T)`: a property of the class too
                for p in &k.params {
                    if let ParamOrTsParamProp::TsParamProp(tp) = p {
                        if tp.accessibility == Some(Accessibility::Private) {
                            continue;
                        }
                        let (b, optional) = match &tp.param {
                            TsParamPropParam::Ident(b) => (b.clone(), b.id.optional),
                            TsParamPropParam::Assign(a) => match &*a.left {
                                Pat::Ident(b) => (b.clone(), true),
                                _ => continue,
                            },
                        };
                        let name = b.id.sym.to_string();
                        let ty = b.type_ann.as_ref().map(|t| format!(": {}", one_line(&code(&*t.type_ann)))).unwrap_or_default();
                        out.push(ApiMember { protected: tp.accessibility == Some(Accessibility::Protected), ..member(name.clone(), "property", format!("{}{name}{}{ty}", if tp.readonly { "readonly " } else { "" }, if optional { "?" } else { "" }), false) });
                    }
                }
                let params: Vec<String> = k
                    .params
                    .iter()
                    .map(|p| match p {
                        ParamOrTsParamProp::Param(p) => param_text(&code(&p.pat)),
                        ParamOrTsParamProp::TsParamProp(tp) => param_text(&match &tp.param {
                            TsParamPropParam::Ident(b) => code(&Pat::Ident(b.clone())),
                            TsParamPropParam::Assign(a) => code(&Pat::Assign(a.clone())),
                        }),
                    })
                    .collect();
                out.push(member("constructor".into(), "constructor", format!("constructor({})", params.join(", ")), false));
            }
            ClassMember::Method(m) => {
                let name = prop_name(&m.key);
                let (kind, prefix) = match m.kind {
                    MethodKind::Getter => ("getter", "get "),
                    MethodKind::Setter => ("setter", "set "),
                    MethodKind::Method => ("method", ""),
                };
                out.push(ApiMember { protected: m.accessibility == Some(Accessibility::Protected), ..member(name.clone(), kind, format!("{prefix}{}", fn_summary(&name, &m.function)), m.is_static) });
            }
            ClassMember::ClassProp(p) => {
                let name = prop_name(&p.key);
                // (a property holding a function - `static create = (params?: P): ZodString => …` - has its signature)
                let ty = match (&p.type_ann, p.value.as_deref()) {
                    (Some(t), _) => format!(": {}", one_line(&code(&*t.type_ann))),
                    (None, Some(v @ (Expr::Arrow(_) | Expr::Fn(_)))) => one_line(&var_init_signature(v)),
                    _ => String::new(),
                };
                out.push(ApiMember { protected: p.accessibility == Some(Accessibility::Protected), ..member(name.clone(), "property", format!("{}{name}{}{ty}", if p.readonly { "readonly " } else { "" }, if p.is_optional { "?" } else { "" }), p.is_static) });
            }
            ClassMember::TsIndexSignature(i) => out.push(member("[index]".into(), "index", one_line(&code(i)), i.is_static)),
            // `accessor x: T`: a property to its users
            ClassMember::AutoAccessor(a) if a.accessibility != Some(Accessibility::Private) => {
                if let Key::Public(k) = &a.key {
                    let name = prop_name(k);
                    let ty = a.type_ann.as_ref().map(|t| format!(": {}", one_line(&code(&*t.type_ann)))).unwrap_or_default();
                    out.push(ApiMember { protected: a.accessibility == Some(Accessibility::Protected), ..member(name.clone(), "property", format!("{name}{ty}"), a.is_static) });
                }
            }
            _ => {}
        }
        mark_release(&mut out[before..], tag_at(tags, m.span().lo));
        let doc = doc_at(tags, m.span().lo);
        out[before..].iter_mut().for_each(|x| x.doc = doc.clone());
    }
    out
}

/// Members declared under a doc comment with a release tag: `@internal` ones aren't API, `@beta`/`@alpha` ones are
/// labelled so.
fn mark_release(members: &mut [ApiMember], tag: Option<String>) {
    for m in members {
        match tag.as_deref() {
            Some("internal") => m.internal = true,
            Some(t) => m.release = Some(t.to_string()),
            None => {}
        }
    }
}

fn interface_members(body: &[TsTypeElement], tags: &Tags) -> Vec<ApiMember> {
    use swc_common::Spanned;
    let key = |e: &Expr| match e {
        Expr::Ident(i) => i.sym.to_string(),
        Expr::Lit(Lit::Str(s)) => s.value.to_atom_lossy().to_string(),
        other => format!("[{}]", code(other)),
    };
    body.iter()
        .map(|el| match el {
            TsTypeElement::TsPropertySignature(p) => {
                let name = key(&p.key);
                let ty = p.type_ann.as_ref().map(|t| format!(": {}", one_line(&code(&*t.type_ann)))).unwrap_or_default();
                member(name.clone(), "property", format!("{}{name}{}{ty}", if p.readonly { "readonly " } else { "" }, if p.optional { "?" } else { "" }), false)
            }
            TsTypeElement::TsMethodSignature(m) => {
                let name = key(&m.key);
                member(name, "method", one_line(&code(el)), false)
            }
            // `get value(): T` / `set value(v: S)`: the property, as an accessor pair
            TsTypeElement::TsGetterSignature(g) => member(key(&g.key), "getter", one_line(&code(el)), false),
            TsTypeElement::TsSetterSignature(st) => member(key(&st.key), "setter", one_line(&code(el)), false),
            // a call signature (`{ (input: I): O; … }`): the type's overloads, under its own name - as a function's are
            TsTypeElement::TsCallSignatureDecl(_) => member(String::new(), "overload", one_line(&code(el)), false),
            TsTypeElement::TsConstructSignatureDecl(_) => member("constructor".into(), "constructor", one_line(&code(el)), false),
            TsTypeElement::TsIndexSignature(_) => member("[index]".into(), "index", one_line(&code(el)), false),
        })
        .zip(body.iter())
        .map(|(mut m, el)| {
            mark_release(std::slice::from_mut(&mut m), tag_at(tags, el.span().lo));
            m.doc = doc_at(tags, el.span().lo);
            m
        })
        .collect()
}

/// The names a destructuring pattern binds.
fn pat_names(p: &Pat, out: &mut Vec<String>) {
    match p {
        Pat::Ident(b) => out.push(b.id.sym.to_string()),
        Pat::Array(a) => a.elems.iter().flatten().for_each(|e| pat_names(e, out)),
        Pat::Rest(r) => pat_names(&r.arg, out),
        Pat::Assign(a) => pat_names(&a.left, out),
        Pat::Object(o) => {
            for prop in &o.props {
                match prop {
                    ObjectPatProp::KeyValue(kv) => pat_names(&kv.value, out),
                    ObjectPatProp::Assign(a) => out.push(a.key.sym.to_string()),
                    ObjectPatProp::Rest(r) => pat_names(&r.arg, out),
                }
            }
        }
        _ => {}
    }
}

/// `const x = (a: A) => …` reads as `const x: (a: A) => R`; other initializers by their kind.
fn var_init_signature(init: &Expr) -> String {
    match init {
        Expr::Arrow(a) => {
            let params: Vec<String> = a.params.iter().map(code).collect();
            let ret = a.return_type.as_ref().map(|r| code(&*r.type_ann)).unwrap_or_else(|| "…".into());
            format!(": {}({}) => {ret}", if a.is_async { "async " } else { "" }, params.join(", "))
        }
        Expr::Fn(f) => {
            let params: Vec<String> = f.function.params.iter().map(|p| code(&p.pat)).collect();
            let ret = f.function.return_type.as_ref().map(|r| code(&*r.type_ann)).unwrap_or_else(|| "…".into());
            format!(": ({}) => {ret}", params.join(", "))
        }
        Expr::TsAs(a) => format!(": {}", code(&*a.type_ann)),
        // (a literal `as const`: its literal type - `const D = 'a' as const` is `const D: 'a'`, what a parameter
        // defaulted to it takes)
        Expr::TsConstAssertion(a) if const_literal(&a.expr).is_some() => format!(": {}", const_literal(&a.expr).unwrap_or_default()),
        Expr::TsSatisfies(s) => format!(" satisfies {}", code(&*s.type_ann)),
        Expr::Lit(l) => format!(" = {}", code(l)),
        Expr::Call(c) => match &c.callee {
            Callee::Expr(e) => format!(" = {}(…)", one_line(&code(&**e))),
            _ => " = call".to_string(),
        },
        Expr::New(n) => format!(" = new {}(…)", one_line(&code(&*n.callee))),
        // an alias of another name (`= ZodRecord.create`, `= parse`): the name, which exports_of follows
        Expr::Ident(i) => format!(" = {}", i.sym),
        Expr::Member(m) if matches!(&*m.obj, Expr::Ident(_)) && matches!(&m.prop, MemberProp::Ident(_)) => format!(" = {}", code(m)),
        other => format!(" = {}", expr_kind(other)),
    }
}

/// A literal's text as the type `as const` gives it (`'a'`, `1`, `-1`, `true`): None for anything else.
fn const_literal(e: &Expr) -> Option<String> {
    match e {
        Expr::Lit(Lit::Str(_) | Lit::Num(_) | Lit::Bool(_) | Lit::BigInt(_)) => Some(one_line(&code(e))),
        Expr::Unary(u) if u.op == UnaryOp::Minus && matches!(&*u.arg, Expr::Lit(Lit::Num(_) | Lit::BigInt(_))) => Some(one_line(&code(e))),
        Expr::Tpl(t) if t.exprs.is_empty() => Some(one_line(&code(e))),
        Expr::Paren(p) => const_literal(&p.expr),
        _ => None,
    }
}

fn expr_kind(e: &Expr) -> &'static str {
    match e {
        Expr::Arrow(_) | Expr::Fn(_) => "function",
        Expr::Class(_) => "class",
        Expr::Object(_) => "object",
        Expr::Array(_) => "array",
        Expr::Call(_) | Expr::New(_) => "call",
        Expr::Lit(_) => "literal",
        _ => "value",
    }
}

fn expr_signature(e: &Expr) -> String {
    match e {
        Expr::Arrow(_) | Expr::Fn(_) => format!("function{}", var_init_signature(e).trim_start_matches(':')),
        Expr::Lit(l) => code(l),
        other => expr_kind(other).to_string(),
    }
}

fn default_decl_signature(d: &DefaultDecl) -> (String, String) {
    match d {
        DefaultDecl::Fn(f) => {
            let mut f = f.clone();
            strip_function(&mut f.function);
            ("function".into(), format!("export default {}", code(&Expr::Fn(f))))
        }
        DefaultDecl::Class(c) => {
            let mut c = c.clone();
            strip_class(&mut c.class);
            ("class".into(), format!("export default {}", code(&Expr::Class(c))))
        }
        DefaultDecl::TsInterfaceDecl(i) => ("interface".into(), format!("export default {}", code(&Decl::TsInterface(i.clone())))),
    }
}

fn strip_function(f: &mut Function) {
    f.body = None;
    f.decorators.clear();
    for p in &mut f.params {
        p.decorators.clear();
        strip_default(&mut p.pat);
    }
}

/// `x: T = value` is `x?: T` to a caller, and so is `{ a }: T = {}` (`{ a }?: T`). A default inside a
/// destructuring pattern (`{ a = 1 }: T`) stays: the parameter itself is still required.
/// The declaration an untyped parameter's default value names by a path (`u = Unit.A`, `size = DEFAULTS.size`): its
/// root, `Unit` - the parameter's type comes from it.
fn default_ref(pat: &Pat) -> Option<String> {
    fn root(e: &Expr) -> Option<String> {
        match e {
            Expr::Ident(i) if &*i.sym != "undefined" => Some(i.sym.to_string()),
            Expr::Member(m) if matches!(m.prop, MemberProp::Ident(_)) => root(&m.obj),
            Expr::Paren(p) => root(&p.expr),
            _ => None,
        }
    }
    match pat {
        Pat::Assign(a) => match &*a.left {
            Pat::Ident(b) if b.type_ann.is_none() => root(&a.right),
            _ => None,
        },
        _ => None,
    }
}

/// `default_ref` of each of a function's parameters
fn function_refs(f: &Function) -> Vec<String> {
    f.params.iter().filter_map(|p| default_ref(&p.pat)).collect()
}

/// `default_ref` of each of a class's methods' and constructor's parameters
fn class_refs(c: &Class) -> Vec<String> {
    let mut out = Vec::new();
    for m in &c.body {
        match m {
            ClassMember::Method(m) => out.extend(function_refs(&m.function)),
            ClassMember::Constructor(k) => out.extend(k.params.iter().filter_map(|p| match p {
                ParamOrTsParamProp::Param(p) => default_ref(&p.pat),
                ParamOrTsParamProp::TsParamProp(_) => None,
            })),
            _ => {}
        }
    }
    out
}

/// (An untyped one set to a literal `as const` - `x = 'a' as const` - takes the literal's type: written `x?: 'a'`.)
fn strip_default(pat: &mut Pat) {
    if let Pat::Assign(a) = pat {
        let mut left = (*a.left).clone();
        match &mut left {
            Pat::Ident(b) => {
                b.id.optional = true;
                if b.type_ann.is_none() {
                    if let Expr::TsConstAssertion(c) = &*a.right {
                        let lit = match &*c.expr {
                            Expr::Lit(Lit::Str(s)) => Some(TsLit::Str(s.clone())),
                            Expr::Lit(Lit::Num(n)) => Some(TsLit::Number(n.clone())),
                            Expr::Lit(Lit::Bool(v)) => Some(TsLit::Bool(*v)),
                            _ => None,
                        };
                        if let Some(lit) = lit {
                            let span = a.span;
                            b.type_ann = Some(Box::new(TsTypeAnn { span, type_ann: Box::new(TsType::TsLitType(TsLitType { span, lit })) }));
                        }
                    }
                }
            }
            Pat::Object(o) => o.optional = true,
            Pat::Array(a) => a.optional = true,
            _ => {}
        }
        *pat = left;
    }
}

/// The class as its users see it: no bodies, initializers, decorators or private members.
fn strip_class(c: &mut Class) {
    c.decorators.clear();
    // an overloaded method's implementation isn't what callers see: its overloads are
    let key = |m: &ClassMethod| (prop_name(&m.key), m.is_static, m.kind);
    let declared: HashSet<(String, bool, MethodKind)> = c.body.iter().filter_map(|m| match m {
        ClassMember::Method(m) if m.function.body.is_none() => Some(key(m)),
        _ => None,
    }).collect();
    c.body.retain(|m| match m {
        ClassMember::Method(m) => m.function.body.is_none() || !declared.contains(&key(m)),
        _ => true,
    });
    c.body.retain(|m| match m {
        ClassMember::PrivateMethod(_) | ClassMember::PrivateProp(_) | ClassMember::StaticBlock(_) | ClassMember::Empty(_) => false,
        ClassMember::Method(m) => m.accessibility != Some(Accessibility::Private),
        ClassMember::ClassProp(p) => p.accessibility != Some(Accessibility::Private),
        _ => true,
    });
    for m in &mut c.body {
        match m {
            ClassMember::Constructor(k) => {
                k.body = None;
                for p in &mut k.params {
                    if let ParamOrTsParamProp::TsParamProp(tp) = p {
                        tp.decorators.clear();
                        if let TsParamPropParam::Assign(a) = &tp.param {
                            if let Pat::Ident(b) = &*a.left {
                                let mut b = b.clone();
                                b.id.optional = true;
                                tp.param = TsParamPropParam::Ident(b);
                            }
                        }
                    }
                    if let ParamOrTsParamProp::Param(p) = p {
                        p.decorators.clear();
                        strip_default(&mut p.pat);
                    }
                }
            }
            ClassMember::Method(m) => strip_function(&mut m.function),
            ClassMember::ClassProp(p) => {
                p.value = None;
                p.decorators.clear();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn doc_text_dedents_by_characters() {
        // a full-width (U+3000) or non-breaking space as indentation: cut by character, never inside one
        assert_eq!(super::doc_text("*\n * 説明\n *\u{3000}全角\n ").as_deref(), Some("説明\n全角"));
        assert_eq!(super::doc_text("*\n *\u{a0}\n * text\n ").as_deref(), Some("text"));
        assert_eq!(super::doc_text("*\n *   a\n *     b\n ").as_deref(), Some("a\n  b"));
    }


    #[test]
    fn caught_in_the_wild_rules() {
        // a type's generic parameters (zip 2.6.0: `ZipFile<'a>` → `ZipFile<'a, R: Read>`)
        assert_eq!(generics_verdict("struct ZipFile<'a>", "struct ZipFile<'a, R: Read>").map(|v| v.0), Some(BREAKING));
        assert_eq!(generics_verdict("interface Box<T>", "interface Box<T, U = string>").map(|v| v.0), Some(FEATURE));
        assert_eq!(generics_verdict("struct A<T>", "struct A<T>"), None);
        assert_eq!(generics_verdict("struct A<'a, T>", "struct A<T>").map(|v| v.0), Some(REVIEW));
        // by position: a renamed parameter is the same one; one added with a default is compatible
        assert_eq!(generics_verdict("type Newable<T> = X", "type Newable<TInstance = unknown> = X").map(|v| v.0), Some(FEATURE));
        assert_eq!(generics_verdict("class ObservableQuery<T>", "class ObservableQuery<TData = any, TVariables = OperationVariables>").map(|v| v.0), Some(FEATURE));
        assert_eq!(generics_verdict("class A<T>", "class A<U>").map(|v| v.0), Some(COMPATIBLE));
        assert_eq!(generics_verdict("class A<T = string>", "class A<T>").map(|v| v.0), Some(BREAKING));
        // fewer type parameters: the one gone by name (@apollo/client 3.4: `<V, K extends keyof V, D = any>` → `<V, D = any>`)
        assert_eq!(generics_verdict("interface F<V, K extends keyof V, D = any>", "interface F<V, D = any>"), Some((BREAKING, "type parameter `K` removed".into())));
        // a Rust function's type parameter the arguments don't determine: every call names it (fastlanes 0.6.2)
        let call = |b: &str, a: &str| callable_verdict(b, a).map(|v| v.0);
        assert_eq!(call("fn t(input: &[u64; 16])", "fn t<T: FastLanes>(input: &[u64; 16])"), Some(BREAKING));
        assert_eq!(call("fn t<T: FastLanes>(input: &[u64; 16])", "fn t(input: &[u64; 16])"), Some(BREAKING));
        assert_eq!(call("fn t(input: &[u64])", "fn t<T: AsRef<[u64]>>(input: T)"), Some(REVIEW));
        assert_eq!(call("fn t<T>(x: T)", "fn t(x: u32)"), Some(REVIEW));
        assert_eq!(call_shapes_accepted("fn t<T: X>(a: u32)", &["fn t(a: u32)".into()]), None);
        // a TypeScript function's type parameter added with a default: calls naming the type arguments still compile -
        // read past its modifier and constraint (@trpc/client 11.33: `const TLinks extends … = …`)
        let reason = |b: &str, a: &str| callable_verdict(b, a).map(|v| v.1).unwrap_or_default();
        let trpc = (
            "createTRPCClient<TRouter extends AnyRouter>(opts: O): C",
            "createTRPCClient<TRouter extends AnyRouter, const TLinks extends readonly TRPCLink<TRouter, any>[] = TRPCLink<TRouter>[]>(opts: O): C",
        );
        assert_eq!(callable_verdict(trpc.0, trpc.1), Some((FEATURE, "type parameter `TLinks` added, with a default: calls naming the type arguments (`f<…>(…)`) still compile".into())));
        assert_eq!(call("f<in out T>(a: T): R", "f<in out T, U = string>(a: T): R"), Some(FEATURE));
        // without a default, TypeScript's form of naming them - not Rust's
        assert_eq!(reason("f<T>(a: T): R", "f<T, U>(a: T): R"), "type parameter `U` added: calls naming the type arguments (`f<…>(…)`) must name it too");
        assert_eq!(reason("f<T, U>(a: T): R", "f<T>(a: T): R"), "type parameter `U` removed: calls naming the type arguments (`f<…>(…)`) stop compiling");
        assert!(reason("fn t(input: &[u64; 16])", "fn t<T: FastLanes>(input: &[u64; 16])").contains("(`f::<…>(…)`)"));
        // spaces only where they part two words: written any way, the same type parameters
        assert_eq!(tight("< const T extends X , U = Y [ ] >"), "<const T extends X,U=Y[]>");
        assert_eq!(call("f<T extends A,U = B>(a: T): R", "f< T extends A, U=B >(a: T): R"), Some(COMPATIBLE));
        // a callback called with fewer arguments (class-transformer 0.3.2), a closure with another arity
        assert_eq!(call("Transform(transformFn: (value: any, obj: any, type: TransformationType) => any)", "Transform(transformFn: (params: TransformFnParams) => any)"), Some(BREAKING));
        assert_eq!(call("on(cb: (a: string) => void)", "on(cb: (a: string, b: number) => void)"), Some(REVIEW));
        assert_eq!(call("fn each(f: impl Fn(u32))", "fn each(f: impl Fn(u32, u32))"), Some(BREAKING));
        // redundant parentheses aren't a different type; a function type's own parameter list stays
        assert_eq!(unwrap_parens("(A | B)"), "A | B");
        assert_eq!(unwrap_parens("((A))"), "A");
        assert_eq!(unwrap_parens("(a: A) => B"), "(a: A) => B");
        assert_eq!(unwrap_parens("(A) | (B)"), "(A) | (B)");
        // a const whose type is what set it (inversify 6.1.0's `postConstruct`)
        assert!(inferred_from_init("const postConstruct = propertyEventDecorator(…)"));
        assert!(!inferred_from_init("const postConstruct: () => (target: {…}) => void"));
        let mut c = ApiChange { name: "postConstruct".into(), kind: "variable".into(), change: "changed".into(), before: Some("const postConstruct = propertyEventDecorator(…)".into()), after: Some("const postConstruct: () => (target: { constructor: NewableFunction }, propertyKey: string) => void".into()), verdict: String::new(), reason: None, probe: false };
        classify(&mut c, None);
        assert_eq!(c.verdict, REVIEW, "{c:?}");
        // an exhaustive enum variant gaining a field breaks building and matching it
        assert_eq!(variant_verdict("Typescript { options: Value, esm: bool }", "Typescript { options: Value, esm: bool, ts: TsFrom }").0, BREAKING);
        assert_eq!(variant_verdict("A(u32)", "A(u64)").0, REVIEW);
        assert_eq!(variant_verdict("A(u32)", "A(u32, String)").0, BREAKING);
        // a required trait item's new signature breaks implementors; renamed parameters alone don't
        let req = |b: &str, a: &str| {
            let mut c = ApiChange { name: "Guard.check".into(), kind: "required".into(), change: "changed".into(), before: Some(b.into()), after: Some(a.into()), verdict: String::new(), reason: None, probe: false };
            classify(&mut c, Some("trait"));
            c.verdict
        };
        assert_eq!(req("async fn check(&self, ctx: &Context<'_>) -> Result<()>", "fn check(&self, ctx: &Context<'_>) -> impl Future<Output = Result<()>> + Send"), BREAKING);
        assert_eq!(req("fn check(&self, ctx: &Context)", "fn check(&self, context: &Context)"), COMPATIBLE);
    }

    use super::*;

    #[test]
    fn diffs_exports_and_members() {
        let item = |name: &str, kind: &str, sig: &str, members: Vec<ApiMember>| ApiItem { name: name.into(), kind: kind.into(), signature: sig.into(), file: "x.ts".into(), type_only: false, summary: sig.into(), members, ..Default::default() };
        let m = |name: &str, sig: &str| ApiMember { name: name.into(), kind: "method".into(), signature: sig.into(), is_static: false, internal: name.starts_with('_'), ..Default::default() };
        let old = vec![
            item("signIn", "function", "signIn(user: string)", vec![]),
            item("Gone", "type", "type Gone = string", vec![]),
            item("Svc", "class", "class Svc", vec![m("a", "a(): void"), m("b", "b(x: number)"), m("_i", "_i()")]),
        ];
        let new = vec![
            item("signIn", "function", "signIn(user: string, opts: Opts)", vec![]),
            item("refresh", "function", "refresh(token: string)", vec![]),
            item("Svc", "class", "class Svc", vec![m("a", "a(): void"), m("c", "c()"), m("_j", "_j()")]),
        ];
        let d = diff(&old, &new);
        let get = |n: &str| d.iter().find(|c| c.name == n).map(|c| c.change.as_str());
        assert_eq!(get("signIn"), Some("changed"));
        assert_eq!(get("refresh"), Some("added"));
        assert_eq!(get("Gone"), Some("removed"));
        assert_eq!(get("Svc.c"), Some("added"));
        assert_eq!(get("Svc.b"), Some("removed"));
        assert_eq!(get("Svc.a"), None);
        assert!(d.iter().all(|c| !c.name.contains('_')), "{d:?}");
        assert_eq!(d.len(), 5);
        let verdict = |n: &str| d.iter().find(|c| c.name == n).map(|c| (c.verdict.as_str(), c.reason.clone().unwrap_or_default()));
        assert_eq!(verdict("signIn"), Some((BREAKING, "required parameter `opts` added".to_string())));
        assert_eq!(verdict("refresh").map(|v| v.0), Some(FEATURE));
        assert_eq!(verdict("Gone"), Some((BREAKING, "export removed".to_string())));
        assert_eq!(verdict("Svc.c").map(|v| v.0), Some(FEATURE));
        assert_eq!(verdict("Svc.b"), Some((BREAKING, "method removed".to_string())));
        assert_eq!(bump(&d), "major");
    }

    #[test]
    fn classifies_changes_from_a_consumers_side() {
        let f = |before: &str, after: &str| {
            let item = |sig: &str| ApiItem { name: "f".into(), kind: "function".into(), signature: sig.into(), file: "x.ts".into(), type_only: false, summary: sig.into(), members: vec![], ..Default::default() };
            let d = diff(&[item(before)], &[item(after)]);
            assert_eq!(d.len(), 1, "{before} → {after}: {d:?}");
            (d[0].verdict.clone(), d[0].reason.clone().unwrap_or_default())
        };
        let v = |before: &str, after: &str| f(before, after).0;
        assert_eq!(f("f(input: string)", "f(input: string, sep?: string)"), (FEATURE.into(), "optional parameter `sep` added".into()));
        assert_eq!(f("f(input: string)", "f(input: string, sep: string)"), (BREAKING.into(), "required parameter `sep` added".into()));
        assert_eq!(f("f(a: string, b: number)", "f(a: string)"), (BREAKING.into(), "parameter `b` removed".into()));
        assert_eq!(f("f(a?: string)", "f(a: string)"), (BREAKING.into(), "parameter `a` is now required".into()));
        assert_eq!(f("f(a: string)", "f(a?: string)"), (FEATURE.into(), "parameter `a` is now optional".into()));
        assert_eq!(f("f(a: string)", "f(a: string | number)"), (REVIEW.into(), "parameter `a` type changed".into()));
        assert_eq!(f("f(a: string): void", "f(a: string): string"), (REVIEW.into(), "return type changed".into()));
        assert_eq!(f("f(a: string)", "f(x: string)"), (COMPATIBLE.into(), "parameter names only".into()));
        assert_eq!(v("f<T>(a: T)", "f<T, U>(a: T)"), REVIEW);
        // commas and arrows inside types aren't parameter boundaries
        assert_eq!(v("f(o: { a: number; b: string }, cb: (x: number, y: number) => void)", "f(o: { a: number; b: string }, cb: (x: number, y: number) => void, n?: number)"), FEATURE);
        assert_eq!(v("f(m: Map<string, number>)", "f(m: Map<string, number>, extra: boolean)"), BREAKING);
        // arrow constants are callables too
        assert_eq!(v("const f: (token: string) => boolean", "const f: (token: string, force?: boolean) => boolean"), FEATURE);
        // a breaking change outranks the rest of the same signature
        assert_eq!(f("f(a: string): void", "f(a: string, b: number): string"), (BREAKING.into(), "required parameter `b` added".into()));
        // a type written out where it was inferred: still review, said so
        assert_eq!(f("f(a)", "f(a: string)"), (REVIEW.into(), "parameter `a` type now written out (was inferred): likely the same".into()));
        // a default dropped: the calls that left it out break, the type written out or not
        assert_eq!(f("f(id: string, attempts?)", "f(id: string, attempts: number)").0, BREAKING);
        assert_eq!(f("f(id: string, attempts?)", "f(id: string, attempts: number)").1, "parameter `attempts` is now required");
        assert_eq!(f("f(a?: number)", "f(a: string)").0, BREAKING);
        // a default inside a destructured parameter isn't the parameter's: it was required and still is
        assert_eq!(f("X({ a, b = 'x' }: Props)", "X({ a, b }: Props)"), (REVIEW.into(), "default value removed for `b`".into()));
        assert_eq!(f("X({ a, b = 'x', c = 2 }: Props)", "X({ a, b = 'y', c }: Props)"), (REVIEW.into(), "default value changed for `b`; default value removed for `c`".into()));
        assert_eq!(f("X({ a, b = 'x' }?: Props)", "X({ a, b = 'x' }: Props)").0, BREAKING);
        assert_eq!(f("f(opts = {})", "f(opts: Opts)"), (BREAKING.into(), "parameter `opts` is now required".into()));
        assert_eq!(required_params("X({ a, b = 'x' }: Props)"), Some(1));
        assert_eq!(f("f()", "f(): void"), (REVIEW.into(), "return type now written out (was inferred): likely the same".into()));
        // a rest parameter takes what was removed
        assert_eq!(v("f(a: string, b: string)", "f(...args: string[])"), REVIEW);
        // Rust: a closure type's `->` inside the parameters, a `mut` binding
        assert_eq!(f("fn wait_for(&mut self, mut f: impl FnMut(&T) -> bool,) -> Result<T>", "fn wait_for(&mut self, f: impl FnMut(&T) -> bool,) -> Result<T>"), (COMPATIBLE.into(), "parameter names only".into()));
        // inserted before an existing parameter: existing calls shift, optional or not
        assert_eq!(f("parse(input: string, opts?: Options)", "parse(input: string, sep: string, opts?: Options)"), (BREAKING.into(), "required parameter `sep` inserted before `opts`".into()));
        assert_eq!(f("f(a: string, cb?: Cb)", "f(a: string, n?: number, cb?: Cb)"), (BREAKING.into(), "parameter `n` inserted before `cb`".into()));
        // removed from the middle
        assert_eq!(f("f(a: string, b: number, c: boolean)", "f(a: string, c: boolean)"), (BREAKING.into(), "parameter `b` removed".into()));
    }

    #[test]
    fn overloads_and_enum_members_are_api() {
        let items = |src: &str| api(&[("index.ts", src)]);
        let one = items("export function f(a: string): void;\nexport function f(a: any): void {}\nexport enum E { A, B = 'b' }\n");
        let two = items("export function f(a: string): void;\nexport function f(a: number): void;\nexport function f(a: any): void {}\nexport enum E { A, C = 'c' }\n");
        let f = two.iter().find(|i| i.name == "f").unwrap();
        assert_eq!(f.members.len(), 2, "the implementation isn't an overload: {f:?}");
        assert!(one.iter().find(|i| i.name == "f").unwrap().members.is_empty(), "one declaration is a plain function");
        let d = diff(&one, &two);
        let get = |n: &str| d.iter().find(|c| c.name == n).map(|c| (c.verdict.as_str(), c.reason.clone().unwrap_or_default())).unwrap_or_else(|| panic!("{n}: {d:#?}"));
        assert_eq!(get("f"), (FEATURE, String::new()));
        assert_eq!(get("E.C").0, FEATURE);
        assert_eq!(get("E.B"), (BREAKING, "member removed".into()));
        // an interface's accessor pair is its property
        let r1 = items("export interface Ref<T> { value: T }\n");
        let r2 = items("export interface Ref<T, S = T> { get value(): T; set value(_: S) }\n");
        let d = diff(&r1, &r2);
        assert!(d.iter().all(|c| c.verdict != BREAKING), "a property turned accessors isn't removed: {d:#?}");
        assert_eq!(d.len(), 3, "{d:#?}");
        let back = diff(&two, &one);
        assert_eq!(back.iter().find(|c| c.name == "f").map(|c| c.verdict.as_str()), Some(REVIEW), "f keeps an overload: {back:#?}");
        // an overload whose return type changed is a changed signature, not one removed and one added
        let v1 = items("export function ref<T>(value: T): Ref<T>;\nexport function ref<T = any>(): Ref<T | undefined>;\nexport function ref(value?: unknown) {}\n");
        let v2 = items("export function ref<T>(value: T): Ref<T, T>;\nexport function ref<T = any>(): Ref<T | undefined>;\nexport function ref(value?: unknown) {}\n");
        let d = diff(&v1, &v2);
        assert_eq!(d.iter().map(|c| (c.name.as_str(), c.change.as_str(), c.verdict.as_str())).collect::<Vec<_>>(), vec![("ref", "changed", REVIEW)], "{d:#?}");
    }

    #[test]
    fn overloads_pair_by_parameters_not_position() {
        let items = |src: &str| api(&[("index.ts", src)]);
        // two overloads merged into one: the rest pair by their parameters; the merged-away ones aren't "breaking"
        let v1 = items("export function m(o: { a: 1 }): R;\nexport function m(o: { b: 1 }): R;\nexport function m(name: string, o: { a: 1 }): R;\nexport function m(name: string, o: { b: 1 }): R;\nexport function m(): any {}\n");
        let v2 = items("export function m(o: { a: 1 } | { b: 1 }): R;\nexport function m(name: string, o: { a: 1 } | { b: 1 }): R;\nexport function m(): any {}\n");
        let d = diff(&v1, &v2);
        assert!(d.iter().all(|c| c.verdict == if c.change == "removed" { COMPATIBLE } else { REVIEW }), "the merged-away overloads' calls are all still accepted: {d:#?}");
        assert_eq!(d.iter().filter(|c| c.change == "changed").count(), 2, "{d:#?}");
    }

    #[test]
    fn overloaded_methods_pair_by_signature() {
        let m = |sig: &str| ApiMember { name: "component".into(), kind: "method".into(), signature: sig.into(), is_static: false, internal: false, ..Default::default() };
        let app = |members: Vec<ApiMember>| ApiItem { name: "App".into(), kind: "interface".into(), signature: "interface App".into(), file: "x.ts".into(), type_only: false, summary: "interface App".into(), members, ..Default::default() };
        let d = diff(
            &[app(vec![m("component(name: string): Component | undefined"), m("component(name: string, component: Component): this")])],
            &[app(vec![m("component(name: string): Component | undefined"), m("component<T extends Component>(name: string, component: T): this")])],
        );
        assert_eq!(d.len(), 1, "{d:#?}");
        assert_eq!((d[0].name.as_str(), d[0].verdict.as_str()), ("App.component", REVIEW));
    }

    #[test]
    fn classifies_rust_changes() {
        let rust = |src: &str| {
            let dir = std::env::temp_dir().join(format!("bitx-api-rs-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/lib.rs"), src).unwrap();
            let a = package_api("x", &dir, "src/lib.rs");
            assert!(a.problems.is_empty(), "{:?}", a.problems);
            let _ = std::fs::remove_dir_all(&dir);
            a.items
        };
        let v = |old: &str, new: &str| {
            let d = diff(&rust(old), &rust(new));
            d.iter().map(|c| (c.name.clone(), c.verdict.clone(), c.reason.clone().unwrap_or_default())).collect::<Vec<_>>()
        };
        let one = |old: &str, new: &str| {
            let d = v(old, new);
            assert_eq!(d.len(), 1, "{old} → {new}: {d:?}");
            (d[0].1.clone(), d[0].2.clone())
        };
        // no optional parameters in Rust: any new one breaks every call
        assert_eq!(one("pub fn f(a: u32) {}", "pub fn f(a: u32, b: u32) {}"), (BREAKING.into(), "required parameter `b` added".into()));
        assert_eq!(one("pub fn f(mut a: u32) {}", "pub fn f(a: u32) {}").0, COMPATIBLE);
        assert_eq!(one("pub fn f() -> u32 { 0 }", "pub fn f() -> u64 { 0 }"), (REVIEW.into(), "return type changed".into()));
        // a path written longer or shorter is the same type
        assert_eq!(one("pub fn f(s: std::string::String) -> std::io::Result<()> { todo!() }", "pub fn f(s: String) -> io::Result<()> { todo!() }").0, COMPATIBLE);
        assert_eq!(one("pub struct P { pub name: std::string::String, inner: u8 }", "pub struct P { pub name: String, inner: u8 }").0, COMPATIBLE);
        // a struct literal elsewhere names every public field: a new one breaks it, unless it can't be built there
        assert_eq!(one("pub struct P { pub x: i32 }", "pub struct P { pub x: i32, pub y: i32 }").0, BREAKING);
        assert_eq!(one("pub struct P { pub x: i32, inner: u8 }", "pub struct P { pub x: i32, pub y: i32, inner: u8 }").0, FEATURE);
        assert_eq!(one("#[non_exhaustive]\npub struct P { pub x: i32 }", "#[non_exhaustive]\npub struct P { pub x: i32, pub y: i32 }").0, FEATURE);
        // a match elsewhere covers every variant: a new one breaks it, unless the enum is non_exhaustive
        assert_eq!(one("pub enum E { A }", "pub enum E { A, B }"), (BREAKING.into(), "variant added: exhaustive matches elsewhere must handle it".into()));
        assert_eq!(one("#[non_exhaustive]\npub enum E { A }", "#[non_exhaustive]\npub enum E { A, B }").0, FEATURE);
        // implementors write every required item; a provided one they get
        assert_eq!(one("pub trait T { fn a(&self); }", "pub trait T { fn a(&self); fn b(&self); }").0, BREAKING);
        assert_eq!(one("pub trait T { fn a(&self); }", "pub trait T { fn a(&self); fn b(&self) {} }").0, FEATURE);
        // methods and trait impls are the type's API
        assert_eq!(one("pub struct S;\nimpl S { pub fn go(&self) {} }", "pub struct S;\nimpl S { pub fn go(&self, n: u8) {} }").0, BREAKING);
        assert_eq!(one("pub struct S;\nimpl Clone for S { fn clone(&self) -> S { S } }", "pub struct S;"), (BREAKING.into(), "trait implementation removed".into()));
        // what isn't pub isn't API
        assert!(v("fn private() {}\npub(crate) fn c() {}", "").is_empty());
    }

    #[test]
    fn members_that_may_be_inherited_now_are_reviewed() {
        let items = |src: &str| api(&[("index.ts", src)]);
        // the members moved into a parent the interface now extends (date-fns 4's IntlFormatDistanceOptions)
        let d = diff(&items("export interface O { unit?: U; numeric?: N }\n"), &items("export interface O extends Intl.RelativeTimeFormatOptions { unit?: U }\n"));
        let numeric = d.iter().find(|c| c.name == "O.numeric").unwrap_or_else(|| panic!("{d:#?}"));
        assert_eq!(numeric.verdict, REVIEW, "{d:#?}");
        assert!(numeric.reason.as_deref().unwrap().contains("Intl.RelativeTimeFormatOptions"), "{d:#?}");
        // an interface that became an alias of one carrying the members (date-fns 4's NormalizedInterval)
        let d = diff(&items("export interface N<D> { start: D; end: D }\n"), &items("export type N<D> = Interval<D, D>\n"));
        assert!(d.iter().filter(|c| c.change == "removed").all(|c| c.verdict == REVIEW), "{d:#?}");
        // a member really removed, the interface's parents unchanged: still breaking
        let d = diff(&items("export interface P extends B { a: A; b: B }\n"), &items("export interface P extends B { a: A }\n"));
        assert_eq!(d.iter().find(|c| c.name == "P.b").map(|c| c.verdict.as_str()), Some(BREAKING), "{d:#?}");
    }

    #[test]
    fn classifies_interface_members() {
        let prop = |name: &str, sig: &str| ApiMember { name: name.into(), kind: "property".into(), signature: sig.into(), is_static: false, internal: false, ..Default::default() };
        let opts = |members: Vec<ApiMember>| ApiItem { name: "Options".into(), kind: "interface".into(), signature: "interface Options".into(), file: "x.ts".into(), type_only: false, summary: "interface Options".into(), members, ..Default::default() };
        let d = diff(
            &[opts(vec![prop("timeout", "timeout: number"), prop("legacyMode", "legacyMode?: boolean"), prop("retries", "retries?: number")])],
            &[opts(vec![prop("timeout", "timeout?: number"), prop("retries", "retries: number"), prop("signal", "signal?: AbortSignal"), prop("name", "name: string")])],
        );
        let get = |n: &str| d.iter().find(|c| c.name == n).map(|c| (c.verdict.as_str(), c.reason.clone().unwrap_or_default())).unwrap_or_else(|| panic!("{n}: {d:?}"));
        assert_eq!(get("Options.legacyMode"), (BREAKING, "property removed".into()));
        assert_eq!(get("Options.signal").0, FEATURE);
        assert_eq!(get("Options.name").0, REVIEW);
        assert_eq!(get("Options.retries"), (REVIEW, "property is now required".into()));
        // a single method or constructor whose parameter count changed is one changed signature
        let m = |name: &str, kind: &str, sig: &str| ApiMember { name: name.into(), kind: kind.into(), signature: sig.into(), is_static: false, internal: false, ..Default::default() };
        let class = |members: Vec<ApiMember>| ApiItem { name: "C".into(), kind: "class".into(), signature: "class C".into(), file: "x.ts".into(), type_only: false, summary: "class C".into(), members, ..Default::default() };
        let d = diff(&[class(vec![m("m", "method", "m(a: string): void"), m("constructor", "constructor", "constructor(a: string, b: number)")])], &[class(vec![m("m", "method", "m(a: string, b?: number): void"), m("constructor", "constructor", "constructor(a: string)")])]);
        assert_eq!(d.iter().map(|c| (c.name.as_str(), c.change.as_str(), c.verdict.as_str())).collect::<Vec<_>>(), vec![("C.m", "changed", FEATURE), ("C.constructor", "changed", BREAKING)], "{d:#?}");
        assert_eq!(get("Options.timeout"), (REVIEW, "property is now optional: readers may get undefined".into()));
    }

    /// TypeScript overloads (TanStack Query v4's `useQuery`): every overload is in the signature, the implementation's
    /// isn't - so removing one (v5's positional `useQuery(key, fn)`) shows as a change
    #[test]
    fn function_overloads_are_all_listed() {
        let dir = std::env::temp_dir().join(format!("bitx-api-overloads-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("index.ts"),
            "export function useQuery(options: Options): Result;\n\
             export function useQuery(queryKey: Key, queryFn?: Fn): Result;\n\
             export function useQuery(arg1: Options | Key, arg2?: Fn): Result { return run(arg1, arg2); }\n\
             function local(a: string): string;\n\
             function local(a: number): number;\n\
             function local(a: any) { return a; }\n\
             export { local };\n\
             export function single(x: number): number { return x; }\n\
             export * from './src/declared';\n\
             export { default as compose } from './src/compose';\n",
        )
        .unwrap();
        // overloaded default export, re-exported by name (redux's compose)
        std::fs::write(dir.join("src/compose.ts"), "export default function compose(): number;\nexport default function compose(f: string): string;\nexport default function compose(...fns: any[]) { return fns; }\n").unwrap();
        // a .d.ts-style module: every declaration is an overload
        std::fs::write(dir.join("src/declared.ts"), "export declare function fmt(d: Date): string;\nexport declare function fmt(d: number, f: string): string;\n").unwrap();
        let a = package_api("x", &dir, "index.ts");
        std::fs::remove_dir_all(&dir).ok();
        let get = |n: &str| a.items.iter().find(|i| i.name == n).unwrap_or_else(|| panic!("{n} missing: {:?}", a.items));
        let uq = get("useQuery");
        assert_eq!(uq.signature, "function useQuery(options: Options): Result\nfunction useQuery(queryKey: Key, queryFn?: Fn): Result");
        assert_eq!(uq.summary, "useQuery(options: Options): Result (+1 overloads)");
        assert!(!uq.signature.contains("arg1"), "the implementation signature isn't public");
        assert_eq!(get("local").signature, "function local(a: string): string\nfunction local(a: number): number");
        assert_eq!(get("single").signature, "function single(x: number): number", "a single declaration is unchanged");
        assert_eq!(get("fmt").signature, "function fmt(d: Date): string\nfunction fmt(d: number, f: string): string");
        assert_eq!(get("compose").signature, "export default function compose(): number\nexport default function compose(f: string): string");
        assert_eq!(a.items.iter().filter(|i| i.name == "useQuery").count(), 1, "still one item per export");
    }

    /// a const aliasing a function or a class's static method (zod v3: `const recordType = ZodRecord.create;
    /// export { recordType as record }`) carries the aliased signature - so `z.record(value)` → `z.record(key, value)`
    /// is visible; anything else stays as it was
    #[test]
    fn const_aliases_carry_the_aliased_signature() {
        let dir = std::env::temp_dir().join(format!("bitx-api-alias-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("index.ts"),
            "export class ZodRecord {\n\
               static create<V>(valueType: V): ZodRecord;\n\
               static create<K, V>(keySchema: K, valueType: V): ZodRecord;\n\
               static create(a: any, b?: any): ZodRecord { return new ZodRecord(); }\n\
             }\n\
             export class ZodString { static create = (params?: Params): ZodString => new ZodString(); }\n\
             const recordType = ZodRecord.create;\n\
             const stringType = ZodString.create;\n\
             function parseImpl(s: string): number { return 1; }\n\
             export const parse = parseImpl;\n\
             const useInfiniteQuery = (options: Opts): Result => run(options);\n\
             export const createInfiniteQuery = useInfiniteQuery;\n\
             export const notAlias = someCall();\n\
             export const unknownRef = Elsewhere.thing;\n\
             export { recordType as record, stringType as string };\n",
        )
        .unwrap();
        let a = package_api("x", &dir, "index.ts");
        std::fs::remove_dir_all(&dir).ok();
        let get = |n: &str| a.items.iter().find(|i| i.name == n).unwrap_or_else(|| panic!("{n} missing: {:?}", a.items));
        let record = &get("record").signature;
        assert!(record.starts_with("const recordType = ZodRecord.create\n"), "{record}");
        assert!(record.contains("create<V>(valueType: V): ZodRecord") && record.contains("create<K, V>(keySchema: K, valueType: V): ZodRecord"), "{record}");
        assert_eq!(get("string").signature, "const stringType = ZodString.create\ncreate: (params?: Params) => ZodString");
        assert_eq!(get("parse").signature, "const parse = parseImpl\nfunction parseImpl(s: string): number");
        assert_eq!(get("createInfiniteQuery").signature, "const createInfiniteQuery = useInfiniteQuery\nconst useInfiniteQuery: (options: Opts) => Result");
        assert_eq!(get("notAlias").signature, "const notAlias = someCall(…)");
        assert_eq!(get("unknownRef").signature, "const unknownRef = Elsewhere.thing", "an unresolvable alias keeps its name, nothing invented");
    }

    /// every `exports` subpath is an entry point with its own API (date-fns' `date-fns/addDays`, zod's `zod/v4`), and a
    /// diff names changes inside one `<subpath>:<export>` and reports subpaths removed (`date-fns/esm`)
    #[test]
    fn subpath_entry_points_and_their_diff() {
        let pkg = |name: &str, files: &[(&str, &str)], exports: Value| {
            let dir = std::env::temp_dir().join(format!("bitx-api-entries-{name}-{}", uuid::Uuid::new_v4().simple()));
            for (f, src) in files {
                let p = dir.join(f);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, src).unwrap();
            }
            std::fs::write(dir.join("package.json"), serde_json::json!({ "name": "lib", "exports": exports }).to_string()).unwrap();
            let a = package_api("x", &dir, "src/index.ts");
            std::fs::remove_dir_all(&dir).ok();
            a
        };
        let v2 = pkg(
            "v2",
            &[("src/index.ts", "export function addDays(d: Date, n: number): Date { return d; }\n"), ("src/addDays/index.ts", "export default function addDays(d: Date, n: number): Date { return d; }\n"), ("src/esm/index.ts", "export const x = 1;\n")],
            serde_json::json!({ ".": "./dist/index.js", "./addDays": { "types": "./dist/addDays/index.d.ts", "default": "./dist/addDays/index.js" }, "./esm": "./dist/esm/index.js", "./package.json": "./package.json", "./locale/*": "./dist/locale/*.js", "./styles.css": "./dist/styles.css" }),
        );
        assert_eq!(v2.items.len(), 1, "the main entry's items are as before");
        assert_eq!(v2.entries.iter().map(|e| (e.subpath.as_str(), e.main_file.as_str())).collect::<Vec<_>>(), vec![("./addDays", "src/addDays/index.ts"), ("./esm", "src/esm/index.ts")], "wildcards, package.json and styles aren't entries");
        assert_eq!(v2.entries[0].items[0].name, "default");
        // v3: default -> named in the deep import, ./esm gone
        let v3 = pkg(
            "v3",
            &[("src/index.ts", "export function addDays(d: Date, n: number): Date { return d; }\n"), ("src/addDays/index.ts", "export function addDays(d: Date, n: number): Date { return d; }\n")],
            serde_json::json!({ ".": "./dist/index.js", "./addDays": { "types": "./dist/addDays/index.d.ts", "default": "./dist/addDays/index.js" } }),
        );
        let d = package_diff(&v2, &v3);
        let names: Vec<(String, String)> = d.iter().map(|c| (c.name.clone(), c.change.clone())).collect();
        assert!(names.contains(&("./addDays:default".into(), "removed".into())), "{names:?}");
        assert!(names.contains(&("./addDays:addDays".into(), "added".into())), "{names:?}");
        assert!(names.contains(&("./esm".into(), "removed".into())), "{names:?}");
        assert!(!names.iter().any(|(n, _)| !n.starts_with("./")), "the main entry didn't change: {names:?}");
        // no exports map (or only `.`): no entries, the output as before
        let single = pkg("single", &[("src/index.ts", "export const a = 1;\n")], serde_json::json!({ ".": "./dist/index.js" }));
        assert!(single.entries.is_empty());
    }

    /// a re-export of another workspace package (react-query's `export * from '@tanstack/query-core'`, a named one,
    /// a subpath) is followed into that package's source; without the workspace's packages it stays as written
    #[test]
    fn reexports_of_workspace_packages_are_followed() {
        let root = std::env::temp_dir().join(format!("bitx-api-ws-{}", uuid::Uuid::new_v4().simple()));
        let write = |rel: &str, src: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        };
        write("core/src/index.ts", "export class QueryClient { fetch(key: string): void {} }\nexport function hashKey(k: string): string { return k; }\nexport interface Settings { retries: number }\nclass SettingsImpl implements Settings { retries = 1 }\n");
        write("core/src/utils.ts", "export const isServer = typeof window === 'undefined';\n");
        write("react/src/index.ts", "export * from '@x/core';\nexport { isServer } from '@x/core/utils';\nexport function useQuery(key: string): void {}\nexport * from 'react';\n");
        let mut packages = WorkspacePackages::default();
        packages.entries.insert("@x/core".into(), root.join("core/src/index.ts"));
        packages.entries.insert("@x/core/utils".into(), root.join("core/src/utils.ts"));
        packages.dirs.push(("@x/core".into(), root.join("core")));
        let followed = package_api_in("x", &root.join("react"), "src/index.ts", &std::sync::Arc::new(packages));
        let names: Vec<&str> = followed.items.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains(&"QueryClient") && names.contains(&"hashKey") && names.contains(&"isServer") && names.contains(&"useQuery"), "{names:?}");
        assert_eq!(followed.items.iter().find(|i| i.name == "hashKey").unwrap().file, "@x/core/src/index.ts");
        // an interface re-exported from the package that implements it: implemented there
        assert!(followed.items.iter().find(|i| i.name == "Settings").unwrap().implemented);
        // an external package isn't in the workspace: still a module line
        assert!(names.contains(&"* from react"), "{names:?}");
        // without the workspace's packages: as before
        let plain = package_api("x", &root.join("react"), "src/index.ts");
        std::fs::remove_dir_all(&root).ok();
        let names: Vec<&str> = plain.items.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains(&"* from @x/core") && !names.contains(&"hashKey"), "{names:?}");
    }

    #[test]
    fn types_left_to_inference_are_recognized() {
        let items = api(&[("index.ts", "function helper() { return 42; }\nexport const total = () => helper();\nexport function sum(a: number) { return helper() + a; }\nexport const LIMIT = helper();\nexport const typed = (): number => 1;\nexport function ann(a: number): number { return a; }\nexport interface Shape { a: number }\nexport class Box { get v() { return helper(); } size(): number { return 1; } }\n")]);
        let pkg = PackageApi { id: "x".into(), main_file: "index.ts".into(), items, ..Default::default() };
        let mut names = inferred_names(&pkg);
        names.sort();
        // `typed`, `ann` and `Shape` are written out; `Box` has a getter whose type is inferred
        assert_eq!(names, ["Box", "LIMIT", "sum", "total"]);
        // the same source on both sides: a probe for each inferred export and member, nothing for the rest
        let probes = inferred_probes(&pkg, &pkg);
        let mut probed: Vec<&str> = probes.iter().map(|p| p.name.as_str()).collect();
        probed.sort();
        assert_eq!(probed, ["Box.v", "LIMIT", "sum", "total"]);
        assert!(probes.iter().all(|p| p.probe && p.verdict == REVIEW && p.before == p.after));
    }

    #[test]
    fn settled_probes_go_unless_typescript_found_a_change() {
        let probe = |name: &str, verdict: &str, reason: &str| ApiChange { name: name.into(), kind: "function".into(), change: "changed".into(), before: Some("() => number".into()), after: Some("() => string".into()), verdict: verdict.into(), reason: Some(reason.into()), probe: true };
        let mut changes = std::collections::BTreeMap::new();
        changes.insert("a".to_string(), vec![probe("same", COMPATIBLE, "same type (TypeScript)"), probe("broke", BREAKING, "the new type doesn't fit where the old one was used (TypeScript): () => number → () => string"), probe("unjudged", REVIEW, PROBE_REASON)]);
        changes.insert("b".to_string(), vec![probe("only", COMPATIBLE, "same type (TypeScript)")]);
        let mut pass = TypesPass { ran: true, refined: 3, ..Default::default() };
        settle_probes(&mut changes, &mut pass);
        // b had nothing but an unchanged type: gone; a keeps the change TypeScript found
        assert_eq!(changes.keys().collect::<Vec<_>>(), ["a"]);
        let a = &changes["a"];
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "broke");
        assert!(!a[0].probe);
        assert_eq!(a[0].reason.as_deref(), Some("inferred type: the new type doesn't fit where the old one was used"));
        // the unjudged one is said, not hidden; the unchanged ones aren't counted as verdicts
        assert_eq!(pass.uncompared["a"], ["unjudged"]);
        assert_eq!(pass.refined, 1);
    }

    /// internal API's inferred types are probed too: what TypeScript finds changed is listed as internal, an
    /// unchanged or uncompared one isn't said
    #[test]
    fn internal_apis_probes_are_listed_as_internal() {
        let item = |name: &str| ApiItem { name: name.into(), kind: "variable".into(), signature: "const x = make()".into(), ..Default::default() };
        let pkg = |items: Vec<ApiItem>, entry: Vec<ApiItem>| PackageApi { id: "x".into(), items, entries: vec![EntryApi { subpath: "./internal".into(), main_file: "i.ts".into(), items: entry, ..Default::default() }], ..Default::default() };
        let probes = inferred_probes(&pkg(vec![item("_hidden"), item("open")], vec![item("helper")]), &pkg(vec![item("_hidden"), item("open")], vec![item("helper")]));
        let why = |n: &str| probes.iter().find(|c| c.name == n).and_then(|c| c.reason.clone()).unwrap();
        assert_eq!(why("open"), PROBE_REASON);
        assert_eq!(why("_hidden"), INTERNAL_PROBE_REASON);
        assert_eq!(why("./internal:helper"), INTERNAL_PROBE_REASON);
        let mut changes = std::collections::BTreeMap::from([("x".to_string(), probes)]);
        for c in changes.get_mut("x").unwrap().iter_mut() {
            let internal = c.reason.as_deref() == Some(INTERNAL_PROBE_REASON);
            if c.name == "_hidden" {
                apply_typescript_verdict(c, BREAKING, Some("the new type doesn't fit where the old one was used (TypeScript)"));
                label_internal(c);
            } else if !internal {
                apply_typescript_verdict(c, COMPATIBLE, Some("same type (TypeScript)"));
            }
        }
        let mut pass = TypesPass::default();
        settle_probes(&mut changes, &mut pass);
        let list = &changes["x"];
        assert_eq!(list.len(), 1, "{list:#?}");
        assert_eq!((list[0].name.as_str(), list[0].verdict.as_str()), ("_hidden", INTERNAL));
        assert_eq!(list[0].reason.as_deref(), Some("internal API: inferred type: the new type doesn't fit where the old one was used"));
        assert!(pass.uncompared.is_empty(), "internal API left uncompared isn't said: {:?}", pass.uncompared);
    }

    #[test]
    fn a_default_inside_a_destructured_parameter_is_behaviour_not_optionality() {
        let reasons = |before: &str, after: &str| {
            let props = "type Props = { a: string; b?: string; c?: { d?: number } };\n";
            let old = api(&[("index.ts", &format!("{props}export function X({before}) {{ return null; }}\n"))]);
            let new = api(&[("index.ts", &format!("{props}export function X({after}) {{ return null; }}\n"))]);
            let d = diff(&old, &new);
            assert_eq!(d.len(), 1, "{before} → {after}: {d:#?}");
            (d[0].verdict.clone(), d[0].reason.clone().unwrap_or_default())
        };
        // the props parameter was required before and after: only `b`'s default went
        assert_eq!(reasons("{ a, b = 'x' }: Props", "{ a, b }: Props"), (REVIEW.into(), "default value removed for `b`".into()));
        assert_eq!(reasons("{ a, b }: Props", "{ a, b = 'x' }: Props"), (REVIEW.into(), "default value added for `b`".into()));
        assert_eq!(reasons("{ a, b = 'x, y' }: Props", "{ a, b = 'z' }: Props"), (REVIEW.into(), "default value changed for `b`".into()));
        assert_eq!(reasons("{ a, c: { d = 1 } = {} }: Props", "{ a, c: { d } = {} }: Props"), (REVIEW.into(), "default value removed for `c.d`".into()));
        assert_eq!(reasons("[a, b = 1]: number[]", "[a, b]: number[]"), (REVIEW.into(), "default value removed for `b`".into()));
        // the whole parameter's default removed: the calls leaving it out break
        assert_eq!(reasons("{ a, b = 'x' }: Props = { a: '' }", "{ a, b = 'x' }: Props").0, BREAKING);
        assert!(reasons("{ a, b = 'x' }: Props = { a: '' }", "{ a, b = 'x' }: Props").1.ends_with("is now required"));
        assert_eq!(reasons("opts: Props = { a: '' }", "opts: Props"), (BREAKING.into(), "parameter `opts` is now required".into()));
        assert_eq!(reasons("n = 1", "n: number").0, BREAKING);
        assert_eq!(reasons("n = 1", "n: number").1, "parameter `n` is now required");
    }

    #[test]
    fn an_object_type_alias_is_compared_member_by_member() {
        let old = api(&[("index.ts", "export type Purchase = { id: string; amount: number };\n")]);
        let optional = api(&[("index.ts", "export type Purchase = { id: string; amount: number; trialEndsAt?: Date };\n")]);
        let changes = diff(&old, &optional);
        // one optional property added: a feature, not the whole type changed
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!((changes[0].name.as_str(), changes[0].change.as_str(), changes[0].verdict.as_str()), ("Purchase.trialEndsAt", "added", FEATURE));
        let required = api(&[("index.ts", "export type Purchase = { id: string; amount: number; currency: string };\n")]);
        let changes = diff(&old, &required);
        assert_eq!(changes[0].verdict, REVIEW, "{changes:?}");
        assert!(changes[0].reason.as_deref().unwrap_or("").contains("required property added"), "{changes:?}");
        // a non-object alias is still one item
        let union = api(&[("index.ts", "export type Status = 'ok' | 'failed';\n")]);
        assert!(union[0].members.is_empty());
    }

    /// (name, change, verdict) of each change - for asserting a whole diff at once
    fn summary(d: &[ApiChange]) -> Vec<(String, String, String)> {
        d.iter().map(|c| (c.name.clone(), c.change.clone(), c.verdict.clone())).collect()
    }

    fn breaking(d: &[ApiChange]) -> Vec<String> {
        d.iter().filter(|c| c.verdict == BREAKING).map(|c| format!("{} {}: {}", c.name, c.change, c.reason.clone().unwrap_or_default())).collect()
    }

    /// zod 3 → 4: a class (`class ZodString extends ZodType<…>`, its own `min`) becomes an interface extending a base
    /// interface that declares `min` (`interface ZodString extends _ZodString<core.$ZodStringInternals<string>>`), each
    /// interface with a const of its name (`const _ZodString: core.$constructor<_ZodString>`): the base read is the
    /// interface, not the const - `min` is inherited, not removed; `core` in the base's type arguments isn't a type
    /// parameter; and the constructor, now the const's, is to review
    #[test]
    fn an_interface_inherits_members_from_a_base_interface_merged_with_a_const() {
        let old = api(&[("index.ts", "export class ZodType<Output = any, Def = any, Input = Output> {\n  constructor(def: Def) {}\n  optional(): this { return this; }\n}\nexport class ZodString extends ZodType<string, StringDef, string> {\n  min(minLength: number, message?: string): this { return this; }\n  max(maxLength: number, message?: string): this { return this; }\n}\nexport class ZodNumber extends ZodType<number, NumberDef, number> {}\ninterface StringDef {}\ninterface NumberDef {}\n")]);
        let new = api(&[
            ("index.ts", "import * as core from './core';\nexport interface _ZodType<out Internals extends core.$ZodTypeInternals = core.$ZodTypeInternals> {\n  optional(): this;\n}\nexport interface ZodType<out Output = unknown, out Input = unknown, out Internals extends core.$ZodTypeInternals = core.$ZodTypeInternals> extends _ZodType<Internals> {}\nexport const ZodType: core.$constructor<ZodType> = core.$constructor('ZodType');\nexport interface _ZodString<T extends core.$ZodStringInternals<unknown> = core.$ZodStringInternals<unknown>> extends _ZodType<T> {\n  min(minLength: number, params?: string | core.$ZodCheckMinLengthParams): this;\n  max(maxLength: number, params?: string | core.$ZodCheckMaxLengthParams): this;\n}\nexport const _ZodString: core.$constructor<_ZodString> = core.$constructor('_ZodString');\nexport interface ZodString extends _ZodString<core.$ZodStringInternals<string>> {}\nexport const ZodString: core.$constructor<ZodString> = core.$constructor('ZodString');\nexport interface ZodNumber extends _ZodType<core.$ZodNumberInternals<number>> {}\nexport const ZodNumber: core.$constructor<ZodNumber> = core.$constructor('ZodNumber');\n"),
            ("core.ts", "export interface $ZodTypeInternals {}\nexport interface $ZodStringInternals<T> {}\nexport interface $ZodNumberInternals<T> {}\nexport interface $ZodCheckMinLengthParams {}\nexport interface $ZodCheckMaxLengthParams {}\nexport type $constructor<T> = { new (def: unknown): T };\nexport function $constructor(name: string): any { return null; }\n"),
        ]);
        let string = new.iter().find(|i| i.name == "ZodString").unwrap();
        assert_eq!(string.kind, "interface", "{string:#?}");
        assert!(string.merged_const.as_ref().is_some_and(|v| v.signature.contains("$constructor<ZodString>")), "{string:#?}");
        assert!(string.members.iter().any(|m| m.name == "min" && m.from.as_deref() == Some("_ZodString")), "{:#?}", string.members);
        assert!(string.members.iter().any(|m| m.name == "optional"), "inherited through the base's base: {:#?}", string.members);
        let d = diff(&old, &new);
        // (only the constructor, now the const's type's: breaking for the bump - it can't be read - marked as maybe
        // still there, for code elsewhere to be reviewed, not broken)
        assert!(breaking(&d).iter().all(|b| b.contains(".constructor removed") && b.contains(MAY_STILL_BE_THERE)), "nothing removed, no type parameter added: {:#?}", breaking(&d));
        assert!(!d.iter().any(|c| c.reason.as_deref().is_some_and(|r| r.contains("`core`"))), "{d:#?}");
        assert!(!d.iter().any(|c| c.name == "ZodString.min" && c.change == "removed"), "{d:#?}");
        let ctor = d.iter().find(|c| c.name == "ZodType.constructor").expect("the constructor is listed");
        assert_eq!((ctor.change.as_str(), ctor.verdict.as_str()), ("removed", BREAKING), "{ctor:#?}");
        assert!(ctor.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE) && ctor.reason.as_deref().unwrap().contains("now an interface and a const"), "{ctor:#?}");
    }

    /// the type parameters of a declaration are its own `<…>`, not a base's type arguments (namespace-qualified ones
    /// included), with their variance and `const` modifiers left out of the name
    #[test]
    fn type_parameters_are_the_declarations_own() {
        assert_eq!(type_generics("interface ZodNumber extends _ZodNumber<core.$ZodNumberInternals<number>> {}"), None);
        assert_eq!(type_generics("class ZodNumber extends ZodType<number, ZodNumberDef, number>"), None);
        assert_eq!(generics_verdict("class ZodNumber extends ZodType<number, ZodNumberDef, number>", "interface ZodNumber extends _ZodNumber<core.$ZodNumberInternals<number>>"), None);
        assert_eq!(type_generics("interface ZodType<out Output = unknown, in out Input = unknown, const T>"), Some(vec![("Output".into(), true), ("Input".into(), true), ("T".into(), false)]));
        assert_eq!(type_generics("pub trait Visitor: Sink<u8>"), None);
        assert_eq!(type_generics("interface Box<T extends core.X<number> = core.X<number>> extends Base<core.Y>"), Some(vec![("T".into(), true)]));
        // modifiers, attributes, a space before `<`: still its own
        assert_eq!(type_generics("pub(crate) struct Slab<T>"), Some(vec![("T".into(), false)]));
        assert_eq!(type_generics("#[non_exhaustive] pub enum E<'a, T: Clone>"), Some(vec![("'a".into(), false), ("T".into(), false)]));
        assert_eq!(type_generics("export declare abstract class Box <T = string>"), Some(vec![("T".into(), true)]));
        assert_eq!(type_generics("const X: Factory<number>"), None);
        // added without a default, or removed: still breaking
        assert_eq!(generics_verdict("export interface Box<T> extends Base<core.A>", "export interface Box<T, U> extends Base<core.A>").map(|v| v.0), Some(BREAKING));
        assert_eq!(generics_verdict("pub struct Slab<T, U>", "pub struct Slab<T>").map(|v| v.0), Some(BREAKING));
    }

    /// the heads the type-parameter reading walks past: a generator's `*`, an ABI string, a raw identifier, an
    /// attribute whose string has a `>`; one it can't walk reads as before, and isn't counted as taking none
    #[test]
    fn type_parameters_past_generators_abis_raw_names_and_attribute_strings() {
        assert_eq!(type_generics("export function* gen<T>(items: T[]): Generator<T>"), Some(vec![("T".into(), false)]));
        assert_eq!(type_generics("pub unsafe extern \"C\" fn call<T>(x: T)"), Some(vec![("T".into(), false)]));
        assert_eq!(type_generics("pub struct r#type<T>"), Some(vec![("T".into(), false)]));
        assert_eq!(type_generics("#[doc = \"a > b\"] pub struct S<T, U>"), Some(vec![("T".into(), false), ("U".into(), false)]));
        assert_eq!(type_param_count("#[doc = \"a > b\"] pub struct S<T, U>"), Some(2));
        assert_eq!(type_param_count("interface ZodNumber extends _ZodNumber<core.$ZodNumberInternals<number>> {}"), Some(0));
        assert_eq!(type_param_count("export class Box<A, B, C>"), Some(3));
        // (a head it can't walk: no count - not "none")
        assert_eq!(type_param_count("export class ~Box<A>"), None);
        assert_eq!(type_generics("export class ~Box<A>"), Some(vec![("A".into(), false)]), "read as before");
    }

    /// a parameter widened (`string` → `string | number`, → `unknown`) breaks no call passing it
    #[test]
    fn a_widened_parameter_breaks_no_call() {
        assert_eq!(args_breaking_from("function f(a: string, b?: string): void", "function f(a: string, b?: string | number): void"), None);
        assert_eq!(args_breaking_from("function f(a: string, b?: string): void", "function f(a: string, b?: unknown): void"), None);
        assert_eq!(args_breaking_from("function f(a: string, b?: string | number): void", "function f(a: string, b?: string): void"), Some(2));
        // a parameter TypeScript names: the calls reaching it
        assert_eq!(args_reaching_named("function f(cb: (a: A) => void, o?: X): void", "function f(cb: (a: B) => void, o?: X): void", "parameter `cb`: (a: A) => void no longer accepted (now (a: B) => void) (TypeScript)"), Some(0));
        assert_eq!(args_reaching_named("function f(a: string, o?: X): void", "function f(a: string, o?: Y): void", "parameter 2: X no longer accepted (now Y) (TypeScript)"), Some(2));
        assert_eq!(args_reaching_named("function f(a: string): R", "function f(a: string): S", "return type: S lacks `x` (TypeScript)"), None);
        assert_eq!(args_reaching_named("function f<T>(a: T): R", "function f<T extends string>(a: T): R", "type parameter `T`: its constraint narrowed: unknown → string (TypeScript)"), None);
    }

    /// an interface and a const that became a class: a key of the const's without a static of the class's is removed,
    /// breaking; one the class has as a static isn't
    #[test]
    fn an_interface_and_const_turned_class_keeps_the_consts_keys() {
        let old = api(&[("index.ts", "export interface Schema { parse(v: unknown): unknown }\nexport const Schema: { create(): Schema; readonly version: string; new (): Schema } = null as any;\n")]);
        let new = api(&[("index.ts", "export class Schema {\n  static version = '1';\n  parse(v: unknown): unknown { return v; }\n}\n")]);
        let d = diff(&old, &new);
        assert_eq!(breaking(&d), vec!["Schema.create removed: method removed".to_string()], "{d:#?}");
        assert_eq!(bump(&d), "major");
        let new = api(&[("index.ts", "export class Schema {\n  static version = '1';\n  static create(): Schema { return new Schema(); }\n  parse(v: unknown): unknown { return v; }\n}\n")]);
        assert!(breaking(&diff(&old, &new)).is_empty(), "{:#?}", diff(&old, &new));
        // keys of an object const: the same
        let old = api(&[("index.ts", "export interface Codes { a: 1 }\nexport const Codes = { OK: 200, GONE: 410 };\n")]);
        let d = diff(&old, &api(&[("index.ts", "export class Codes {\n  static OK = 200;\n  a!: 1;\n}\n")]));
        assert!(breaking(&d).iter().any(|b| b.starts_with("Codes.GONE removed")), "{d:#?}");
    }

    /// an interface's const that became a function is compared as the value it is (not "export removed"); a plain
    /// const that gained an interface of its name lists no member changes, its own keys still compared
    #[test]
    fn a_value_beside_an_interface_changing_kind_is_compared_as_the_value() {
        let d = diff(
            &api(&[("index.ts", "export interface Schema { parse(v: unknown): unknown }\nexport const Schema: (v: unknown) => Schema = null as any;\n")]),
            &api(&[("index.ts", "export interface Schema { parse(v: unknown): unknown }\nexport function Schema(v: unknown): Schema { return null as any; }\n")]),
        );
        assert!(!d.iter().any(|c| c.change == "removed" && c.name == "Schema"), "{d:#?}");
        let d = diff(&api(&[("index.ts", "export const Codes = { OK: 200, GONE: 410 };\n")]), &api(&[("index.ts", "export interface Codes { a: 1; b: 2 }\nexport const Codes = { OK: 200, GONE: 410 };\n")]));
        assert!(d.iter().all(|c| !c.name.starts_with("Codes.")), "{d:#?}");
        let d = diff(&api(&[("index.ts", "export const Codes = { OK: 200, GONE: 410 };\n")]), &api(&[("index.ts", "export interface Codes { a: 1 }\nexport const Codes = { OK: 200 };\n")]));
        assert_eq!(bump(&d), "major", "{d:#?}");
    }

    /// a static `message` removed from a class extending `Error` stays breaking: `Error` has no static of the name
    #[test]
    fn a_static_error_member_removed_stays_breaking() {
        let d = diff(&api(&[("index.ts", "export class E extends Error {\n  static message: string = 'x';\n}\n")]), &api(&[("index.ts", "export class E extends Error {}\n")]));
        let m = d.iter().find(|c| c.name == "E.message").unwrap();
        assert!(m.verdict == BREAKING && !m.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE), "{d:#?}");
        assert_eq!(bump(&d), "major");
    }

    /// a removed or reordered optional parameter breaks only the calls passing that position; a required one's, every
    /// call; a parameter made required or added isn't this rule's (the calls passing too few break)
    #[test]
    fn the_arguments_a_parameter_change_breaks_from() {
        assert_eq!(args_breaking_from("function any(params?: RawCreateParams): ZodAny", "function any(): ZodAny"), Some(1));
        assert_eq!(args_breaking_from("strict(message?: ErrMessage): ZodObject<T>", "strict(): ZodObject<T>"), Some(1));
        assert_eq!(args_breaking_from("function f(a: string, b?: number, c?: boolean): void", "function f(a: string, c?: boolean): void"), Some(2));
        assert_eq!(args_breaking_from("function f(a: string): void", "function f(): void"), Some(0));
        assert_eq!(args_breaking_from("function f(a?: string): void", "function f(a: string): void"), None);
        assert_eq!(args_breaking_from("function f(): void", "function f(a: string): void"), None);
        // a parameter's type changed: the calls passing it
        assert_eq!(args_breaking_from("function f(a: string, b?: number): void", "function f(a: string, b?: string): void"), Some(2));
        assert_eq!(args_breaking_from("function f(a: string, b?: number): void", "function f(a: number): void"), Some(0));
        // a callback's type with the same arity (a renamed type parameter) isn't counted
        assert_eq!(args_breaking_from("create: (getter: () => Inner, params?: P) => ZodLazy<Inner>", "lazy<T>(getter: () => T): ZodLazy<T>"), Some(2));
        // nor a parameter now typed by the signature's own type parameter (zod's `promise(schema: Inner, params?)` →
        // `promise<T>(innerType: T)`)
        assert_eq!(args_breaking_from("create: (schema: Inner, params?: P) => ZodPromise<Inner>", "promise<T extends core.SomeType>(innerType: T): ZodPromise<T>"), Some(2));
        // a required parameter inserted: the calls passing too few (`required_params`), not this rule
        assert_eq!(args_breaking_from("create<V>(valueType: V, params?: P): R", "record<K, V>(keyType: K, valueType: V, params?: P): R"), None);
        // TypeScript's `this:` isn't an argument
        assert_eq!(args_breaking_from("function f(this: Window, a?: string): void", "function f(this: Window): void"), Some(1));
        assert_eq!(required_params("function f(this: Window, a: string): void"), Some(1));
        // made required and shifted: this rule gives the shift; `required_params` the calls passing too few
        assert_eq!(args_breaking_from("function f(a?: string, b?: number): void", "function f(a: string): void"), Some(2));
        // an optional parameter inserted before another optional one: calls passing that one now pass it to the new one
        assert_eq!(args_breaking_from("function f(a: string, b?: number): void", "function f(a: string, x?: boolean, b?: number): void"), Some(2));
        // renamed in place: the same parameter
        assert_eq!(args_breaking_from("function f(message?: string): void", "function f(params?: string): void"), None);
    }

    /// a method's or constructor's overload removed stays breaking for the bump (its calls break); only a true
    /// overload reduction - the same member, static or not, keeping a public signature of its kind - is marked maybe
    /// still there, for code elsewhere to be reviewed: a static `foo` removed while an instance `foo` stays, or an
    /// overload whose sibling is now `@internal`, isn't marked
    #[test]
    fn only_a_true_overload_reduction_is_marked() {
        let d = diff(&api(&[("index.ts", "export class C {\n  static foo(a: string): void {}\n  foo(): void {}\n}\n")]), &api(&[("index.ts", "export class C {\n  foo(): void {}\n}\n")]));
        assert_eq!(breaking(&d), vec!["C.foo removed: method removed".to_string()], "{d:#?}");
        let d = diff(&api(&[("index.ts", "export declare class C {\n  foo(a: string): void;\n  foo(a: number): void;\n}\n")]), &api(&[("index.ts", "export declare class C {\n  foo(a: string): void;\n}\n")]));
        let removed = d.iter().find(|c| c.change == "removed").unwrap();
        assert!(removed.verdict == BREAKING && removed.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE), "{d:#?}");
        assert_eq!(bump(&d), "major");
        let d = diff(&api(&[("index.ts", "export declare class C {\n  constructor(a: string);\n  constructor(a: number);\n}\n")]), &api(&[("index.ts", "export declare class C {\n  constructor(a: string);\n}\n")]));
        let removed = d.iter().find(|c| c.change == "removed").unwrap();
        assert!(removed.verdict == BREAKING && removed.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE), "{d:#?}");
        assert_eq!(bump(&d), "major");
        // (a function's overload: reviewed, as it was)
        let d = diff(&api(&[("index.ts", "export function f(a: string): void;\nexport function f(a: number): void;\nexport function f(a: any): void {}\n")]), &api(&[("index.ts", "export function f(a: string): void;\nexport function f(a: any): void {}\n")]));
        assert!(d.iter().filter(|c| c.change == "removed").all(|c| c.verdict == REVIEW), "{d:#?}");
        let d = diff(&api(&[("index.ts", "export declare class C {\n  foo(a: string): void;\n  foo(a: number): void;\n}\n")]), &api(&[("index.ts", "export declare class C {\n  /** @internal */\n  foo(a: string): void;\n}\n")]));
        assert!(d.iter().filter(|c| c.name == "C.foo" && c.change == "removed").all(|c| c.verdict == BREAKING) && d.iter().any(|c| c.name == "C.foo" && c.change == "removed"), "{d:#?}");
        assert_eq!(bump(&d), "major");
    }

    /// the const merged with an interface of its name is compared: removed while the interface stays, breaking; its
    /// signature changed, listed; declared before the interface, the same
    #[test]
    fn the_const_merged_with_an_interface_is_compared() {
        let both = "export interface Schema { parse(v: unknown): unknown }\nexport const Schema: { create(): Schema } = { create: () => null as any };\n";
        let d = diff(&api(&[("index.ts", both)]), &api(&[("index.ts", "export interface Schema { parse(v: unknown): unknown }\n")]));
        assert_eq!(breaking(&d), vec!["Schema removed: export removed".to_string()], "{d:#?}");
        assert_eq!(bump(&d), "major");
        let first = "export const Schema: { create(): Schema } = { create: () => null as any };\nexport interface Schema { parse(v: unknown): unknown }\n";
        let d = diff(&api(&[("index.ts", first)]), &api(&[("index.ts", "export const Schema: { make(): Schema } = { make: () => null as any };\nexport interface Schema { parse(v: unknown): unknown }\n")]));
        assert!(d.iter().any(|c| c.name == "Schema" && c.kind == "variable" && c.change == "changed"), "the const's signature: {d:#?}");
        // a key of an object const removed
        let d = diff(&api(&[("index.ts", "export interface Codes { a: 1 }\nexport const Codes = { OK: 200, GONE: 410 };\n")]), &api(&[("index.ts", "export interface Codes { a: 1 }\nexport const Codes = { OK: 200 };\n")]));
        assert!(!d.is_empty() && bump(&d) != "patch", "{d:#?}");
    }

    /// a class that became an interface and a const: an instance member removed is removed (a static of its name
    /// staying doesn't make it one); a static or the constructor the const's written type visibly lacks is removed;
    /// one it may have stays breaking for the bump, marked maybe still there
    #[test]
    fn a_class_turned_interface_and_const_keeps_its_breaks() {
        let old = api(&[("index.ts", "export class C {\n  constructor(a: string) {}\n  static foo(): C { return null as any; }\n  foo(): void {}\n  static make(): C { return null as any; }\n}\n")]);
        let new = api(&[("index.ts", "export interface C {}\nexport const C: { foo(): C } = null as any;\n")]);
        let d = diff(&old, &new);
        let marked = |c: &&ApiChange| c.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE);
        // the instance `foo()` and the static `foo(): C` both removed, both breaking; only the static, which the
        // const's type has, marked maybe still there
        let foos: Vec<&ApiChange> = d.iter().filter(|c| c.name == "C.foo" && c.change == "removed").collect();
        assert_eq!(foos.len(), 2, "{d:#?}");
        assert!(foos.iter().all(|c| c.verdict == BREAKING), "{d:#?}");
        assert_eq!(foos.iter().filter(|c| marked(c)).map(|c| c.before.as_deref().unwrap()).collect::<Vec<_>>(), ["foo(): C"], "{d:#?}");
        let make = d.iter().find(|c| c.name == "C.make").unwrap();
        assert!(make.verdict == BREAKING && !make.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE), "the const's type lacks it: {d:#?}");
        let ctor = d.iter().find(|c| c.name == "C.constructor").unwrap();
        assert!(ctor.verdict == BREAKING && !ctor.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE), "no `new` in the const's type: {d:#?}");
        assert_eq!(bump(&d), "major");
        let opaque = api(&[("index.ts", "export interface C {}\nexport const C: Ctor<C> = null as any;\n")]);
        let d = diff(&old, &opaque);
        let ctor = d.iter().find(|c| c.name == "C.constructor").unwrap();
        assert!(ctor.verdict == BREAKING && ctor.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE), "{d:#?}");
        assert_eq!(bump(&d), "major");
    }

    /// `Error`'s members: one declared exactly as lib.d.ts does is still there through an `Error` base; one declared
    /// otherwise (a getter whose type is inferred) stays breaking for the bump
    #[test]
    fn error_members_are_compatible_only_as_lib_declares_them() {
        let d = diff(&api(&[("index.ts", "export class E extends Error {\n  message: string;\n}\n")]), &api(&[("index.ts", "export class E extends Error {}\n")]));
        assert_eq!(d.iter().find(|c| c.name == "E.message").map(|c| c.verdict.as_str()), Some(COMPATIBLE), "{d:#?}");
        let d = diff(&api(&[("index.ts", "export class E extends Error {\n  get message() { return 'x'; }\n}\n")]), &api(&[("index.ts", "export class E extends Error {}\n")]));
        let m = d.iter().find(|c| c.name == "E.message").unwrap();
        assert!(m.verdict == BREAKING && m.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE), "{d:#?}");
        assert_eq!(bump(&d), "major");
    }

    /// an `Error` imported or declared in the file isn't the global one: a member removed stays breaking, unmarked
    #[test]
    fn an_error_base_bound_in_the_file_is_not_the_global() {
        for before in [
            "import { Error } from 'x';\nexport class E extends Error {\n  message: string;\n}\n",
            "class Error { code = 1; }\nexport class E extends Error {\n  message: string;\n}\n",
        ] {
            let after = before.replace("  message: string;\n", "");
            let d = diff(&api(&[("index.ts", before)]), &api(&[("index.ts", &after)]));
            let m = d.iter().find(|c| c.name == "E.message").unwrap();
            assert!(m.verdict == BREAKING && !m.reason.as_deref().unwrap_or("").contains("extends `Error`"), "{d:#?}");
            assert_eq!(bump(&d), "major");
        }
    }

    /// a class whose members move into a base it now extends (an `abstract class Base` in the same file, in another
    /// file, in another workspace package, in an installed package's types) keeps them: nothing is removed
    #[test]
    fn members_moved_into_a_base_class_are_inherited_not_removed() {
        let own = "export class Button {\n  constructor(label: string) {}\n  label: string;\n  click(times?: number): void {}\n  get pressed(): boolean { return false; }\n  static create(label: string): Button { return new Button(label); }\n  protected render(): string { return ''; }\n}\n";
        let old = api(&[("index.ts", own)]);
        // the same file
        let same_file = api(&[("index.ts", "abstract class Base {\n  constructor(label: string) {}\n  label: string;\n  click(times?: number): void {}\n  get pressed(): boolean { return false; }\n  static create(label: string): Button { return new Button(label); }\n  protected render(): string { return ''; }\n}\nexport class Button extends Base {}\n")]);
        let d = diff(&old, &same_file);
        assert_eq!(summary(&d), vec![("Button".to_string(), "changed".to_string(), COMPATIBLE.to_string())], "{d:#?}");
        assert!(d[0].reason.as_deref().unwrap().contains("now extends Base"), "{d:#?}");
        let button = same_file.iter().find(|i| i.name == "Button").unwrap();
        assert!(button.members.iter().all(|m| m.from.as_deref() == Some("Base")), "{:#?}", button.members);
        // another file, the base exported from there - and a chain of bases (Base extends Root)
        let other_file = api(&[
            ("index.ts", "import { Base } from './base';\nexport class Button extends Base {\n  click(times?: number): void {}\n}\n"),
            ("base.ts", "import { Root } from './root';\nexport abstract class Base extends Root {\n  constructor(label: string) { super(); }\n  label: string;\n  get pressed(): boolean { return false; }\n  protected render(): string { return ''; }\n}\n"),
            ("root.ts", "export abstract class Root {\n  static create(label: string): Button { return null as any; }\n}\n"),
        ]);
        assert!(breaking(&diff(&old, &other_file)).is_empty(), "{:#?}", diff(&old, &other_file));
        // a member really removed - from the class, or from the base it inherits it from - still breaks
        let removed = api(&[
            ("index.ts", "import { Base } from './base';\nexport class Button extends Base {}\n"),
            ("base.ts", "export abstract class Base {\n  constructor(label: string) {}\n  label: string;\n  get pressed(): boolean { return false; }\n  static create(label: string): Button { return null as any; }\n  protected render(): string { return ''; }\n}\n"),
        ]);
        let d = diff(&old, &removed);
        assert_eq!(breaking(&d), vec!["Button.click removed: method removed".to_string()], "{d:#?}");
        let base_v2 = api(&[
            ("index.ts", "import { Base } from './base';\nexport class Button extends Base {}\n"),
            ("base.ts", "export abstract class Base {\n  constructor(label: string) {}\n  label: string;\n  click(times?: number): void {}\n  get pressed(): boolean { return false; }\n  static create(label: string): Button { return null as any; }\n  protected render(): string { return ''; }\n}\n"),
        ]);
        let base_v3 = api(&[
            ("index.ts", "import { Base } from './base';\nexport class Button extends Base {}\n"),
            ("base.ts", "export abstract class Base {\n  constructor(label: string) {}\n  label: string;\n  click(times: number, force: boolean): void {}\n  get pressed(): boolean { return false; }\n  protected render(): string { return ''; }\n}\n"),
        ]);
        let d = diff(&base_v2, &base_v3);
        let b = breaking(&d);
        assert!(b.iter().any(|x| x.starts_with("Button.create removed")), "a member removed from the base is removed from the class: {d:#?}");
        assert!(b.iter().any(|x| x.starts_with("Button.click changed") && x.contains("required parameter `force` added")), "{d:#?}");
        // a changed type through the base: review, not hidden
        let base_v4 = api(&[
            ("index.ts", "import { Base } from './base';\nexport class Button extends Base {}\n"),
            ("base.ts", "export abstract class Base {\n  constructor(label: string) {}\n  label: number;\n  click(times?: number): void {}\n  get pressed(): boolean { return false; }\n  static create(label: string): Button { return null as any; }\n  protected render(): string { return ''; }\n}\n"),
        ]);
        let d = diff(&base_v2, &base_v4);
        assert_eq!(d.iter().find(|c| c.name == "Button.label").map(|c| c.verdict.as_str()), Some(REVIEW), "{d:#?}");
    }

    /// a type an export names, exported too now (`interface CacheConfig` → `export interface CacheConfig`): only
    /// added - what changed in it is still the export's change
    #[test]
    fn a_local_type_exported_now_isnt_removed() {
        let root = std::env::temp_dir().join(format!("bitx-api-local-{}", uuid::Uuid::new_v4().simple()));
        let api = |dir: &str, index: &str, cache: &str| {
            let dir = root.join(dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("index.ts"), index).unwrap();
            std::fs::write(dir.join("cache.ts"), cache).unwrap();
            package_api("x", &dir, "index.ts")
        };
        let class = "export class Cache {\n  constructor(public config: CacheConfig) {}\n}\nexport type Options = CacheConfig & { name: string };\n";
        let before = api("before", "export { Cache } from './cache';\nexport type { Options } from './cache';\n", &format!("interface CacheConfig {{\n  max?: number;\n  ttl?: number;\n}}\n{class}"));
        assert!(before.locals.iter().any(|l| l.name == "CacheConfig"), "{:?}", before.locals);
        let index = "export { Cache } from './cache';\nexport type { CacheConfig, Options } from './cache';\n";
        let same = api("same", index, &format!("export interface CacheConfig {{\n  max?: number;\n  ttl?: number;\n}}\n{class}"));
        let less = api("less", index, &format!("export interface CacheConfig {{\n  max?: number;\n}}\n{class}"));
        std::fs::remove_dir_all(&root).ok();
        let d = package_diff(&before, &same);
        assert_eq!(d.iter().map(|c| (c.name.as_str(), c.change.as_str(), c.verdict.as_str())).collect::<Vec<_>>(), [("CacheConfig", "added", FEATURE)], "{d:#?}");
        // exported and a property of it removed: breaking for the exports that include it, as when it isn't exported
        let d = package_diff(&before, &less);
        assert!(d.iter().any(|c| c.name == "Options.ttl" && c.change == "removed" && c.verdict == BREAKING), "{d:#?}");
    }

    #[test]
    fn a_base_class_from_another_package_is_read() {
        let root = std::env::temp_dir().join(format!("bitx-api-base-{}", uuid::Uuid::new_v4().simple()));
        let write = |rel: &str, src: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        };
        // a workspace package (followed from source) and an installed one (its .d.ts)
        write("core/src/index.ts", "export abstract class FieldBase {\n  value: string;\n  validate(): boolean { return true; }\n}\n");
        write("ui/node_modules/@ds/elements/package.json", r#"{ "name": "@ds/elements", "main": "dist/index.js", "types": "dist/index.d.ts" }"#);
        // (re-exported from another installed package, whose class extends a third one's: a Lit-style chain)
        write("ui/node_modules/@ds/elements/dist/index.d.ts", "export * from '@ds/element-base';\n");
        write("ui/node_modules/@ds/element-base/package.json", r#"{ "name": "@ds/element-base", "exports": { ".": { "types": "./lib/index.d.ts", "default": "./lib/index.js" } } }"#);
        write("ui/node_modules/@ds/element-base/lib/index.d.ts", "import { Reactive } from '@ds/reactive';\nexport declare class LitLike extends Reactive {\n    connectedCallback(): void;\n}\n");
        write("ui/node_modules/@ds/reactive/package.json", r#"{ "name": "@ds/reactive", "typings": "index.d.ts" }"#);
        write("ui/node_modules/@ds/reactive/index.d.ts", "export declare abstract class Reactive extends HTMLElement {\n    requestUpdate(name?: string): void;\n}\n");
        write("ui/old/index.ts", "export class Field {\n  value: string;\n  validate(): boolean { return true; }\n}\nexport class Panel {\n  connectedCallback(): void {}\n  requestUpdate(name?: string): void {}\n  open(): void {}\n}\n");
        write("ui/new/index.ts", "import { FieldBase } from '@ds/core';\nimport { LitLike } from '@ds/elements';\nexport class Field extends FieldBase {}\nexport class Panel extends LitLike {\n  open(): void {}\n}\n");
        let mut packages = WorkspacePackages::default();
        packages.entries.insert("@ds/core".into(), root.join("core/src/index.ts"));
        packages.dirs.push(("@ds/core".into(), root.join("core")));
        let packages = std::sync::Arc::new(packages);
        let old = package_api_in("x", &root.join("ui/old"), "index.ts", &packages);
        let new = package_api_in("x", &root.join("ui/new"), "index.ts", &packages);
        std::fs::remove_dir_all(&root).ok();
        assert!(new.problems.is_empty(), "{:?}", new.problems);
        let d = diff(&old.items, &new.items);
        assert!(breaking(&d).is_empty(), "{d:#?}");
        assert!(d.iter().all(|c| c.change == "changed" && !c.name.contains('.')), "only the classes' lines changed: {d:#?}");
        let panel = new.items.iter().find(|i| i.name == "Panel").unwrap();
        assert_eq!(panel.unresolved_bases, vec!["HTMLElement".to_string()], "a global base is named, not read");
    }

    /// the same package read from a copy under `node_modules/.cache` (`impact --base`'s) has the same API: an
    /// `export *` of an installed package stays one line in both
    #[test]
    fn a_copy_under_node_modules_reads_the_same() {
        let root = std::env::temp_dir().join(format!("bitx-api-copy-{}", uuid::Uuid::new_v4().simple()));
        let write = |rel: &str, src: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        };
        write("node_modules/chains/package.json", r#"{ "name": "chains", "types": "index.d.ts" }"#);
        write("node_modules/chains/index.d.ts", "export declare const mainnet: number;\nexport declare const sepolia: number;\n");
        let copy = "node_modules/.cache/bitx-base/tree";
        for at in ["packages", &format!("{copy}/packages")] {
            write(&format!("{at}/ui/index.ts"), "export * from 'chains';\nexport * from '@x/core';\n");
            write(&format!("{at}/core/index.ts"), "export * from 'chains';\nexport const core = 1;\n");
        }
        let read = |base: PathBuf| {
            let mut packages = WorkspacePackages::default();
            packages.entries.insert("@x/core".into(), base.join("packages/core/index.ts"));
            packages.dirs.push(("@x/core".into(), base.join("packages/core")));
            package_api_in("x", &base.join("packages/ui"), "index.ts", &std::sync::Arc::new(packages))
        };
        let (now, before) = (read(root.clone()), read(root.join(copy)));
        std::fs::remove_dir_all(&root).ok();
        assert!(now.items.iter().any(|i| i.name == "* from chains") && now.items.iter().any(|i| i.name == "core"), "{:#?}", now.items);
        let d = package_diff(&before, &now);
        assert!(d.is_empty(), "{d:#?}");
    }

    /// a mixin (`extends Focusable(Base)`): Base's members are read, the mixin's can't be - a member "removed" that may
    /// come from it is review (TypeScript settles it), not breaking
    /// a class extending a base from an installed package, read where the package is installed (the workspace) and
    /// where it isn't (a version extracted elsewhere): with no source change, no API change - the base's members are
    /// unknown on the side that couldn't read it, never "added" or "removed"
    #[test]
    fn a_base_read_on_one_side_only_changes_nothing() {
        let src = "import { BaseEnv } from '@scope/base-env';\nexport class AppEnv extends BaseEnv {\n  name = 'app-env';\n  compiler(): string { return ''; }\n}\nexport default new AppEnv();\n";
        let dir = write_tree(&[
            ("installed/index.ts".to_string(), src.to_string()),
            ("installed/env.jsonc".to_string(), "{ \"policy\": { \"runtime\": [{ \"name\": \"webpack\" }] } }\n".to_string()),
            ("installed/node_modules/@scope/base-env/package.json".to_string(), r#"{ "name": "@scope/base-env", "types": "index.d.ts" }"#.to_string()),
            ("installed/node_modules/@scope/base-env/index.d.ts".to_string(), "export declare class BaseEnv {\n  [key: string]: any;\n  icon: string;\n  snap(): void;\n  tag(): void;\n}\n".to_string()),
            ("extracted/index.ts".to_string(), src.to_string()),
            ("extracted/env.jsonc".to_string(), "{}\n".to_string()),
        ]);
        let (before, now) = (package_api("x", &dir.join("extracted"), "index.ts"), package_api("x", &dir.join("installed"), "index.ts"));
        std::fs::remove_dir_all(&dir).ok();
        let env = now.items.iter().find(|i| i.name == "AppEnv").unwrap();
        assert!(env.members.iter().any(|m| m.name == "snap" && m.from.is_some()), "read where it's installed: {:?}", env.members);
        assert!(!before.items.iter().find(|i| i.name == "AppEnv").unwrap().unresolved_bases.is_empty());
        let d = package_diff(&before, &now);
        assert!(d.is_empty(), "{d:#?}");
        // and the other way round
        assert!(package_diff(&now, &before).is_empty());
        // an own member added is still a change
        let mut grown = now.items.clone();
        grown.iter_mut().find(|i| i.name == "AppEnv").unwrap().members.push(ApiMember { name: "linter".into(), kind: "method".into(), signature: "linter(): string".into(), ..Default::default() });
        let d = diff(&before.items, &grown);
        assert_eq!(d.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["AppEnv.linter"], "{d:#?}");
        // a base read on both sides (another one unread on the old side): a member it newly brings is still added
        let member = |name: &str, from: Option<&str>| ApiMember { name: name.into(), kind: "method".into(), signature: format!("{name}(): void"), from: from.map(String::from), ..Default::default() };
        let class = |members: Vec<ApiMember>, unresolved: &[&str]| ApiItem { name: "Client".into(), kind: "class".into(), signature: "class Client extends Methods".into(), summary: "class Client extends Methods".into(), members, unresolved_bases: unresolved.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        let d = diff(&[class(vec![member("list", Some("Methods"))], &["Emitter"])], &[class(vec![member("list", Some("Methods")), member("search", Some("Methods")), member("emit", Some("Emitter"))], &[])]);
        assert_eq!(d.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Client.search"], "{d:#?}");
    }

    #[test]
    fn a_mixin_base_leaves_its_members_to_review() {
        let old = api(&[("index.ts", "export class Input {\n  value: string;\n  focus(): void {}\n}\n")]);
        let new = api(&[("index.ts", "class Base { value: string; }\nexport class Input extends Focusable(Base) {}\n")]);
        let d = diff(&old, &new);
        assert_eq!(d.iter().find(|c| c.name == "Input.value"), None, "inherited from Base: {d:#?}");
        let focus = d.iter().find(|c| c.name == "Input.focus").unwrap_or_else(|| panic!("{d:#?}"));
        assert_eq!(focus.verdict, REVIEW, "{d:#?}");
        assert!(focus.reason.as_deref().unwrap().contains("Focusable(Base)"), "{d:#?}");
        assert_eq!(new.iter().find(|i| i.name == "Input").unwrap().unresolved_bases, vec!["Focusable(Base)".to_string()]);
        // the same mixin in both: a member removed is a removal
        let still = api(&[("index.ts", "class Base { value: string; }\nexport class Input extends Focusable(Base) { focus(): void {} }\n")]);
        let d = diff(&still, &new);
        assert_eq!(breaking(&d), vec!["Input.focus removed: method removed".to_string()], "{d:#?}");
    }

    /// a class body reorganised - members reordered, a property made a constructor parameter property, a method given
    /// overloads whose implementation isn't public, an `accessor` - is the same API
    #[test]
    fn a_reorganised_class_body_is_the_same_api() {
        let old = api(&[("index.ts", "export class Store {\n  readonly name: string;\n  size: number;\n  constructor(name: string) { this.name = name; }\n  get(key: string): string | undefined { return undefined; }\n  set(key: string, value: string): this { return this; }\n  label: string;\n}\n")]);
        let new = api(&[("index.ts", "export class Store {\n  accessor label: string;\n  set(key: string, value: string): this;\n  set(key: any, value: any): this { return this; }\n  get(key: string): undefined | string { return undefined; }\n  size: number;\n  constructor(readonly name: string) {}\n}\n")]);
        let d = diff(&old, &new);
        assert!(d.is_empty(), "{d:#?}");
    }

    #[test]
    fn reordered_unions_are_not_changes() {
        let v = |a: &str, b: &str| diff(&api(&[("index.ts", a)]), &api(&[("index.ts", b)]));
        assert!(v("export type Size = 'sm' | 'md' | 'lg';\n", "export type Size = 'lg' | 'sm' | 'md';\n").is_empty());
        assert!(v("export function f(s: 'a' | 'b', o?: { k: 1 | 2 }): 'x' | 'y' { return 'x'; }\n", "export function f(s: 'b' | 'a', o?: { k: 2 | 1 }): 'y' | 'x' { return 'x'; }\n").is_empty());
        assert!(v("export interface P { size: 'sm' | 'md'; on?: (e: A | B) => void }\n", "export interface P { size: 'md' | 'sm'; on?: (e: B | A) => void }\n").is_empty());
        assert!(v("export type T = Array<'a' | 'b'> & Base;\n", "export type T = Base & Array<'b' | 'a'>;\n").is_empty());
        // a member really added to a union is still a change
        assert_eq!(v("export type Size = 'sm' | 'md';\n", "export type Size = 'md' | 'sm' | 'lg';\n").len(), 1);
        assert_eq!(canon_type("'a' | 'b'"), canon_type("| 'b' | 'a'"));
    }

    /// a parameter's own default (not a destructured one's): optional to callers
    #[test]
    fn parameter_defaults_are_optional_parameters() {
        let v = |a: &str, b: &str| {
            let d = diff(&api(&[("index.ts", a)]), &api(&[("index.ts", b)]));
            d.iter().map(|c| (c.verdict.clone(), c.reason.clone().unwrap_or_default())).collect::<Vec<_>>()
        };
        // the same optional parameter, written as a default or with `?`
        assert!(v("export function f(x?: number): void {}\n", "export function f(x: number = 1): void {}\n").is_empty());
        assert!(v("export class C { m(x?: number): void {} }\n", "export class C { m(x: number = 1): void {} }\n").is_empty());
        // made optional by a default: a feature
        assert_eq!(v("export function f(x: number): void {}\n", "export function f(x: number = 1): void {}\n"), vec![(FEATURE.to_string(), "parameter `x` is now optional".to_string())]);
        // its default removed: breaking
        assert_eq!(v("export function f(x: number = 1): void {}\n", "export function f(x: number): void {}\n"), vec![(BREAKING.to_string(), "parameter `x` is now required".to_string())]);
        // the default moved into an overload: `f()` and `f(x)` still compile
        let d = v("export function f(x: number = 1): void {}\n", "export function f(): void;\nexport function f(x: number): void;\nexport function f(x = 1): void {}\n");
        assert!(d.iter().all(|(v, _)| v != BREAKING), "{d:#?}");
    }

    /// a signature split into overloads is compatible when every old call is still accepted; an overload removed
    /// whose calls no other takes breaks
    #[test]
    fn overload_splits_keep_every_call() {
        let v = |a: &str, b: &str| diff(&api(&[("index.ts", a)]), &api(&[("index.ts", b)]));
        let d = v("export function on(type: string, cb?: Cb): Off { return null as any; }\n", "export function on(type: string): Off;\nexport function on(type: string, cb: Cb): Off;\nexport function on(type: string, cb?: Cb): Off { return null as any; }\n");
        assert!(breaking(&d).is_empty(), "{d:#?}");
        let d = v("export function on(type: 'a' | 'b'): Off { return null as any; }\n", "export function on(type: 'a'): Off;\nexport function on(type: 'b'): Off;\nexport function on(type: any): Off { return null as any; }\n");
        assert!(breaking(&d).is_empty(), "{d:#?}");
        // in a class
        let d = v("export class E { on(type: string, cb?: Cb): Off { return null as any; } }\n", "export class E {\n  on(type: string): Off;\n  on(type: string, cb: Cb): Off;\n  on(type: string, cb?: Cb): Off { return null as any; }\n}\n");
        assert!(breaking(&d).is_empty(), "{d:#?}");
        // an overload removed that took two arguments: those calls break
        let d = v("export function on(type: string): Off;\nexport function on(type: string, cb: Cb): Off;\nexport function on(type: string, cb?: Cb): Off { return null as any; }\n", "export function on(type: string): Off;\nexport function on(type: string, cb?: Cb): Off { return null as any; }\n");
        assert_eq!(breaking(&d), vec!["on removed: overload removed: calls that used it match no remaining overload".to_string()], "{d:#?}");
    }

    /// a const typed by its call signatures (Effect's `dual`: data-last and data-first) is compared as a set of
    /// overloads: reordered or with one added it isn't breaking; one whose calls no other takes is
    #[test]
    fn dual_const_overloads_compare_as_a_set() {
        let v = |a: &str, b: &str| diff(&api(&[("index.ts", a)]), &api(&[("index.ts", b)]));
        let verdict = |d: &[ApiChange]| d.iter().find(|c| c.name == "bodyJson").map(|c| (c.verdict.clone(), c.reason.clone().unwrap_or_default()));
        let dual = "export interface Req { url: string }\nexport declare const bodyJson: {\n  (body: unknown): (self: Req) => Req\n  (self: Req, body: unknown): Req\n}\n";
        // reordered, an optional parameter added to each (HttpClientRequest.bodyJson in effect 4.2.2)
        let reordered = "export interface Req { url: string }\nexport declare const bodyJson: {\n  (self: Req, body: unknown, options?: { readonly contentType?: string }): Req\n  (body: unknown, options?: { readonly contentType?: string }): (self: Req) => Req\n}\n";
        let d = v(dual, reordered);
        assert!(breaking(&d).is_empty(), "{d:#?}");
        assert_eq!(verdict(&d).map(|x| x.0), Some(FEATURE.to_string()), "{d:#?}");
        // the same overloads, in another order
        let swapped = "export interface Req { url: string }\nexport declare const bodyJson: {\n  (self: Req, body: unknown): Req\n  (body: unknown): (self: Req) => Req\n}\n";
        assert_eq!(verdict(&v(dual, swapped)), Some((COMPATIBLE.to_string(), "the same overloads, in another order".to_string())));
        // a single signature made dual (KeyValueStore.toSchemaStore): its calls are still taken
        let single = "export interface Req { url: string }\nexport declare const bodyJson: (self: Req, body: unknown) => Req\n";
        let d = v(single, swapped);
        assert!(breaking(&d).is_empty(), "{d:#?}");
        assert_eq!(verdict(&d).map(|x| x.0), Some(FEATURE.to_string()), "{d:#?}");
        // an optional parameter split into overloads (Effect.catchReasons): every argument count still taken
        let optional = "export declare const bodyJson: {\n  (tag: string, orElse?: () => void): number\n  (self: number, tag: string, orElse?: () => void): number\n}\n";
        let split = "export declare const bodyJson: {\n  (tag: string, orElse: () => void): number\n  (tag: string): number\n  (self: number, tag: string, orElse: () => void): number\n  (self: number, tag: string): number\n}\n";
        assert!(breaking(&v(optional, split)).is_empty(), "{:#?}", v(optional, split));
        // the data-first form removed: its two-argument calls match nothing now
        let d = v(dual, "export interface Req { url: string }\nexport declare const bodyJson: {\n  (body: unknown): (self: Req) => Req\n}\n");
        assert_eq!(verdict(&d).map(|x| x.0), Some(BREAKING.to_string()), "{d:#?}");
        assert!(verdict(&d).unwrap().1.starts_with("overload removed: calls matching `(self: Req, body: unknown) : Req`"), "{d:#?}");
    }

    #[test]
    fn const_call_signatures_reads_function_types_and_call_signature_literals() {
        assert_eq!(const_call_signatures("export declare const f: { (a: A): B; <T>(a: A, t: T): B }"), Some(vec!["(a: A): B".to_string(), "<T>(a: A, t: T): B".to_string()]));
        assert_eq!(const_call_signatures("const f: <T = never>(a: T) => T"), Some(vec!["<T = never>(a: T) => T".to_string()]));
        // an object with a property, a construct signature, or a parenthesized type isn't a set of call signatures
        assert_eq!(const_call_signatures("const f: { (a: A): B; name: string }"), None);
        assert_eq!(const_call_signatures("const f: { new (a: A): B }"), None);
        assert_eq!(const_call_signatures("const f: (A | B)[]"), None);
        assert_eq!(const_call_signatures("function f(a: A): B"), None);
    }

    /// A local class's `protected` member, a class consumers can't subclass: no API (extended by an export, or its
    /// constructor handed out, it is). A local enum only returned losing a member: a feature (taken, a break).
    #[test]
    fn protected_members_of_sealed_local_classes_and_enums_only_read() {
        let changes = |files0: &[(&str, &str)], files1: &[(&str, &str)]| {
            let dir = std::env::temp_dir().join(format!("bitx-api-sealed-{}", uuid::Uuid::new_v4().simple()));
            let write = |side: &str, files: &[(&str, &str)]| {
                for (rel, src) in files {
                    let p = dir.join(side).join(rel);
                    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                    std::fs::write(p, src).unwrap();
                }
            };
            write("old", files0);
            write("new", files1);
            let (old, new) = (package_api("x", &dir.join("old"), "index.ts"), package_api("x", &dir.join("new"), "index.ts"));
            std::fs::remove_dir_all(&dir).ok();
            package_diff(&old, &new).into_iter().map(|c| (c.name, c.verdict)).collect::<Vec<_>>()
        };
        let ctx = |m: &str| format!("export class Ctx {{ name(): string {{ return ''; }} {m} }}\n");
        let make = "import { Ctx } from './ctx';\nexport function make(): Ctx { return new Ctx(); }\n";
        assert_eq!(changes(&[("index.ts", make), ("ctx.ts", &ctx("protected run(): void {}"))], &[("index.ts", make), ("ctx.ts", &ctx(""))]), vec![]);
        let extended = "import { Ctx } from './ctx';\nexport class Sub extends Ctx {}\nexport function make(): Ctx { return new Ctx(); }\n";
        let d = changes(&[("index.ts", extended), ("ctx.ts", &ctx("protected run(): void {}"))], &[("index.ts", extended), ("ctx.ts", &ctx(""))]);
        assert!(d.iter().any(|(n, v)| n == "make" && v == BREAKING), "{d:?}");
        let handed = "import { Ctx } from './ctx';\nexport function kind(): typeof Ctx { return Ctx; }\n";
        let d = changes(&[("index.ts", handed), ("ctx.ts", &ctx("protected run(): void {}"))], &[("index.ts", handed), ("ctx.ts", &ctx(""))]);
        assert!(d.iter().any(|(n, v)| n == "kind" && v == BREAKING), "{d:?}");
        let unit = |m: &str| format!("export enum Unit {{ A = 'a'{m} }}\n");
        let returned = "import { Unit } from './unit';\nexport function g(): Unit { return Unit.A; }\n";
        assert_eq!(changes(&[("index.ts", returned), ("unit.ts", &unit(", B = 'b'"))], &[("index.ts", returned), ("unit.ts", &unit(""))]), vec![("g".to_string(), FEATURE.to_string())]);
        let taken = "import { Unit } from './unit';\nexport function g(u: Unit): Unit { return u; }\n";
        assert_eq!(changes(&[("index.ts", taken), ("unit.ts", &unit(", B = 'b'"))], &[("index.ts", taken), ("unit.ts", &unit(""))]), vec![("g".to_string(), BREAKING.to_string())]);
        let factory = "import { Ctx } from './ctx';\nexport function factory(): abstract new () => Ctx { return Ctx; }\n";
        let d = changes(&[("index.ts", factory), ("ctx.ts", &ctx("protected run(): void {}"))], &[("index.ts", factory), ("ctx.ts", &ctx(""))]);
        assert!(d.iter().any(|(n, v)| n == "factory" && v == BREAKING), "{d:?}");
        let numeric = "import { Unit } from './unit';\nexport function g(): Unit { return Unit.A; }\n";
        assert_eq!(changes(&[("index.ts", numeric), ("unit.ts", "export enum Unit { A, B }\n")], &[("index.ts", numeric), ("unit.ts", "export enum Unit { A }\n")]), vec![("g".to_string(), BREAKING.to_string())]);
        let defaulted = "import { Unit } from './unit';\nexport function g(u = Unit.A): void {}\n";
        assert_eq!(changes(&[("index.ts", defaulted), ("unit.ts", &unit(", B = 'b'"))], &[("index.ts", defaulted), ("unit.ts", &unit(""))]), vec![("g".to_string(), BREAKING.to_string())]);
        let callback = "import { Unit } from './unit';\nexport function g(): (u: Unit) => void { return () => {}; }\n";
        assert_eq!(changes(&[("index.ts", callback), ("unit.ts", &unit(", B = 'b'"))], &[("index.ts", callback), ("unit.ts", &unit(""))]), vec![("g".to_string(), BREAKING.to_string())]);
    }

    /// `readonly` added breaks code writing to what it gets: a class's instances, a type the package hands out (also
    /// inside another it hands out); an options type only handed in loses nothing, and removing `readonly` nothing
    #[test]
    fn readonly_added_or_removed() {
        let a = api(&[("index.ts", "export interface Opts { a: number }\nexport interface Inner { b: number }\nexport interface Result { inner: Inner }\nexport function run(o: Opts): Result { return null as any; }\nexport class C { a = 1; }\n")]);
        let pkg = PackageApi { items: a, ..Default::default() };
        let received = received_types(&pkg);
        assert!(received.contains("Result") && received.contains("Inner") && received.contains("C") && !received.contains("Opts"), "{received:?}");
        assert_eq!(readonly_verdict("Opts", "interface", Some("a: number"), Some("readonly a: number"), &received).map(|v| v.0), Some(COMPATIBLE));
        assert_eq!(readonly_verdict("Inner", "interface", Some("b: number"), Some("readonly b: number"), &received).map(|v| v.0), Some(BREAKING));
        assert_eq!(readonly_verdict("C", "class", Some("readonly a"), Some("a"), &received).map(|v| v.0), Some(COMPATIBLE));
        assert_eq!(readonly_verdict("C", "class", Some("a: number"), Some("readonly a: string"), &received), None);
        // inside a member's type literal: a received type's breaks, a type consumers make loses nothing; a parameter's
        // takes more
        assert_eq!(readonly_verdict("Result", "interface", Some("inner: { v: string }"), Some("inner: { readonly v: string }"), &received).map(|v| v.0), Some(BREAKING));
        assert_eq!(readonly_verdict("Opts", "interface", Some("inner: { v: string }"), Some("inner: { readonly v: string }"), &received).map(|v| v.0), Some(COMPATIBLE));
        assert_eq!(readonly_verdict("Result", "interface", Some("inner: { readonly v: string }"), Some("inner: { v: string }"), &received).map(|v| v.0), Some(COMPATIBLE));
        assert_eq!(readonly_verdict("Result", "interface", Some("run(x: string[]): void"), Some("run(x: readonly string[]): void"), &received), None);
        assert_eq!(readonly_verdict("Result", "interface", Some("inner: { v: string }"), Some("inner: { readonly w: string }"), &received), None);
        assert_eq!(without_readonly("{ readonly a: unreadonly b }"), (1, "{ a: unreadonly b }".to_string()));
        let f = api(&[("index.ts", "export function f(x = 'a' as const) { return x; }\nexport function g(x = 1): number { return x; }\n")]);
        let get = |n: &str| f.iter().find(|i| i.name == n).unwrap();
        assert!(get("f").signature.contains("x?: 'a'") || get("f").signature.contains("x?: \"a\""), "{}", get("f").signature);
        assert!(!result_written(get("f")) && result_written(get("g")));
    }

    /// a literal `as const` is its literal's type - the constant's, an object's key's - and an index signature added
    /// to a type consumers hand in is a break, to one they only get a feature
    #[test]
    fn const_literals_and_index_signatures_added() {
        let a = api(&[("index.ts", "export const D = 'a' as const;\nexport const N = -1 as const;\nexport const O = { a: 'x', b: f() } as const;\nexport const P = { a: 'x' };\nexport const W = make() as const;\nfunction f() { return 1; }\nfunction make() { return 1; }\n")]);
        let get = |n: &str| a.iter().find(|i| i.name == n).unwrap();
        assert_eq!(get("D").signature, "const D: 'a'");
        assert_eq!(get("N").signature, "const N: -1");
        assert_eq!(get("O").members.iter().map(|m| m.signature.as_str()).collect::<Vec<_>>(), vec!["a: 'x'", "b"]);
        assert_eq!(get("P").members.iter().map(|m| m.signature.as_str()).collect::<Vec<_>>(), vec!["a"]);
        assert!(!get("W").signature.contains(':'), "{}", get("W").signature);
        let b = api(&[("index.ts", "export interface Opts { a: number }\nexport interface Inner { b: number }\nexport interface Result { inner: Inner }\nexport function run(o: Opts, cb: (r: Result) => void): Result { return null as any; }\nexport class C { set(x: Inner): void {} }\n")]);
        let pkg = PackageApi { items: b, ..Default::default() };
        let (received, passed) = (received_types(&pkg), passed_types(&pkg));
        assert!(passed.contains("Opts") && passed.contains("Inner") && !passed.contains("Result"), "{passed:?}");
        assert_eq!(index_added_verdict("Opts", "interface", &received, &passed).map(|v| v.0), Some(BREAKING));
        assert_eq!(index_added_verdict("Inner", "interface", &received, &passed).map(|v| v.0), Some(BREAKING));
        assert_eq!(index_added_verdict("Result", "interface", &received, &passed).map(|v| v.0), Some(FEATURE));
        assert_eq!(index_added_verdict("C", "class", &received, &passed), None);
    }

    /// a constant's type as a parameter defaulted to it takes it
    #[test]
    fn a_default_constants_type() {
        assert_eq!(default_value_type("const D = 10").as_deref(), Some("number"));
        assert_eq!(default_value_type("export const D = -1.5").as_deref(), Some("number"));
        assert_eq!(default_value_type("const S = 'x'").as_deref(), Some("string"));
        assert_eq!(default_value_type("let B = true").as_deref(), Some("boolean"));
        assert_eq!(default_value_type("const T: number | string").as_deref(), Some("number | string"));
        assert_eq!(default_value_type("const O = object"), None);
        assert_eq!(default_value_type("const N = 10n").as_deref(), Some("bigint"));
    }

    /// an untyped parameter set from a name or a property path takes that value's type: what it names is one of the
    /// function's references (reached, never compared), its signature `u?` as before - a default switched to another
    /// value of the same type is no change
    #[test]
    fn a_parameter_defaulted_from_a_path_names_it() {
        let a = api(&[("index.ts", "enum Unit { A, B }\nexport function g(u = Unit.A, n = 1, v = undefined, k = make(), t: Unit = Unit.A): void {}\nfunction make() { return 1; }\nexport class C { m(u = Unit.A): void {} }\n")]);
        let g = a.iter().find(|i| i.name == "g").unwrap();
        assert_eq!(g.refs, vec!["Unit".to_string()], "{g:?}");
        assert!(g.signature.contains("u?,") && !g.signature.contains("typeof"), "{}", g.signature);
        assert_eq!(a.iter().find(|i| i.name == "C").unwrap().refs, vec!["Unit".to_string()]);
        let b = api(&[("index.ts", "enum Unit { A, B }\nexport function g(u = Unit.B, n = 1, v = undefined, k = make(), t: Unit = Unit.A): void {}\nfunction make() { return 1; }\nexport class C { m(u = Unit.B): void {} }\n")]);
        assert!(diff(&a, &b).is_empty(), "{:#?}", diff(&a, &b));
    }

    /// an export moved into a sibling package the package now re-exports (`export * from '@scope/core'`) is still
    /// exported; one the sibling doesn't export is removed
    #[test]
    fn exports_moved_to_a_reexported_sibling_package() {
        let dir = std::env::temp_dir().join(format!("bitx-api-star-{}", uuid::Uuid::new_v4().simple()));
        let write = |rel: &str, src: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        };
        write("node_modules/@scope/core/package.json", r#"{ "name": "@scope/core", "exports": { ".": { "types": "./dist/index.d.ts", "default": "./dist/index.js" } } }"#);
        write("node_modules/@scope/core/dist/index.d.ts", "export * from './tooltip';\n");
        write("node_modules/@scope/core/dist/tooltip.d.ts", "export declare function tooltip(el: HTMLElement): void;\n");
        write("old/index.ts", "export function tooltip(el: HTMLElement): void {}\nexport function popover(el: HTMLElement): void {}\n");
        write("new/index.ts", "export * from '@scope/core';\n");
        let old = package_api("x", &dir.join("old"), "index.ts");
        let new = package_api("x", &dir.join("new"), "index.ts");
        std::fs::remove_dir_all(&dir).ok();
        let d = diff(&old.items, &new.items);
        let get = |n: &str| d.iter().find(|c| c.name == n).map(|c| (c.verdict.as_str(), c.reason.clone().unwrap_or_default())).unwrap_or_else(|| panic!("{n}: {d:#?}"));
        assert_eq!(get("tooltip").0, REVIEW, "{d:#?}");
        assert!(get("tooltip").1.contains("now re-exported from `@scope/core`"), "{d:#?}");
        assert_eq!(get("popover"), (BREAKING, "export removed".into()));
    }

    /// TSDoc release tags: `@internal` isn't consumer API (its changes are listed as internal, never breaking),
    /// `@beta`/`@alpha` API's breaking changes are review, labelled so
    #[test]
    fn release_tags_decide_what_is_consumer_api() {
        let old = api(&[("index.ts", "/** @internal */\nexport function helper(a: string): void {}\n/**\n * Experimental.\n * @beta\n */\nexport function preview(a: string): void {}\nexport class Grid {\n  /** @internal */\n  _cache: Map<string, number>;\n  /** @internal */\n  layout(): void {}\n  /** @alpha */\n  virtualize(): void {}\n  render(): void {}\n}\nexport function stable(a: string): void {}\n")]);
        let new = api(&[("index.ts", "/** @beta */\nexport function preview(a: string, b: number): void {}\nexport class Grid {\n  render(): void {}\n}\n/** @internal */\nexport function stable(a: string): void {}\n/** {@link internal} isn't a tag */\nexport function linked(): void {}\n")]);
        let d = diff(&old, &new);
        let get = |n: &str| d.iter().find(|c| c.name == n).map(|c| (c.verdict.as_str(), c.reason.clone().unwrap_or_default()));
        assert_eq!(get("helper"), Some((INTERNAL, "internal API: export removed".into())), "an @internal export removed is listed as internal: {d:#?}");
        assert_eq!(get("Grid.layout"), None, "{d:#?}");
        assert_eq!(get("preview").map(|v| v.0), Some(REVIEW), "{d:#?}");
        assert!(get("preview").unwrap().1.starts_with("@beta API: required parameter `b` added"), "{d:#?}");
        assert_eq!(get("Grid.virtualize").map(|v| v.0), Some(REVIEW), "{d:#?}");
        assert_eq!(get("stable"), Some((REVIEW, "now marked @internal: no longer public API".into())), "{d:#?}");
        assert_eq!(get("linked").map(|v| v.0), Some(FEATURE), "{d:#?}");
        assert!(breaking(&d).is_empty(), "{d:#?}");
    }

    /// a required member added to an interface only the package implements: compatible (code outside reads it); to
    /// one nobody is known to implement: review, labelled
    #[test]
    fn required_members_added_to_interfaces_only_the_package_implements_are_compatible() {
        let dir = std::env::temp_dir().join(format!("bitx-api-impl-{}", uuid::Uuid::new_v4().simple()));
        let write = |rel: &str, src: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        };
        write("old/index.ts", "export interface Adapter { read(): string }\nexport interface Snapshot { size: number }\n");
        write("new/index.ts", "export interface Adapter { read(): string; write(s: string): void; flush?(): void }\nexport interface Snapshot { size: number; mode: string; label?: string; reset(): void }\n");
        write("new/memory.ts", "import type { Adapter } from './index';\nexport class MemoryAdapter implements Adapter { read() { return ''; } write(s: string) {} }\n");
        let old = package_api("x", &dir.join("old"), "index.ts");
        let new = package_api("x", &dir.join("new"), "index.ts");
        std::fs::remove_dir_all(&dir).ok();
        assert!(new.items.iter().find(|i| i.name == "Adapter").unwrap().implemented);
        let d = diff(&old.items, &new.items);
        let get = |n: &str| d.iter().find(|c| c.name == n).map(|c| c.verdict.as_str()).unwrap_or_else(|| panic!("{n}: {d:#?}"));
        assert_eq!(get("Adapter.write"), COMPATIBLE);
        assert_eq!(get("Adapter.flush"), FEATURE);
        assert_eq!(get("Snapshot.mode"), REVIEW);
        assert_eq!(get("Snapshot.reset"), REVIEW);
        assert_eq!(get("Snapshot.label"), FEATURE);
        let reason = |n: &str| d.iter().find(|c| c.name == n).and_then(|c| c.reason.clone()).unwrap_or_default();
        assert!(reason("Adapter.write").contains("only this package implements `Adapter`"), "{d:#?}");
        assert!(reason("Snapshot.mode").contains("breaks code that implements `Snapshot`"), "{d:#?}");
    }

    /// interfaces consumers implement - handed in through an exported function, a class's method or an options
    /// type's property: a required member added breaks them; what a member receives changing doesn't; what a
    /// callback in those positions receives isn't theirs to implement
    #[test]
    fn interfaces_consumers_implement_are_judged_from_their_side() {
        let src = |extra_member: &str, init_param: &str| {
            format!(
                "export interface InitOptions {{ config: string; {init_param} }}\n\
                 export interface Plugin {{ name: string; onInit?(options: InitOptions): void; teardown(): Promise<void>; {extra_member} }}\n\
                 export interface Formatter {{ format(v: string): string; {extra_member} }}\n\
                 export interface ClientSettings {{ plugins?: Plugin[]; onEvent?: (e: EventPayload) => void }}\n\
                 export interface EventPayload {{ kind: string; {extra_member} }}\n\
                 export interface Report {{ total: number; {extra_member} }}\n\
                 export function createClient(settings: ClientSettings): Report {{ return null as any; }}\n\
                 export class Registry {{ add(formatter: Formatter): void {{}} }}\n"
            )
        };
        let dir = write_tree(&[("old/index.ts".to_string(), src("", "")), ("new/index.ts".to_string(), src("priority: number;", "region?: string; debug: boolean;"))]);
        let (old, new) = (package_api("x", &dir.join("old"), "index.ts"), package_api("x", &dir.join("new"), "index.ts"));
        std::fs::remove_dir_all(&dir).ok();
        let flag = |n: &str| new.items.iter().find(|i| i.name == n).unwrap().consumer_implemented;
        // handed in: a settings type's property, a method's parameter
        assert!(flag("Plugin") && flag("Formatter") && flag("ClientSettings"));
        // what a callback receives, what a function returns, what a plugin's hook receives: not theirs to implement
        assert!(!flag("EventPayload") && !flag("Report") && !flag("InitOptions"), "{} {} {}", flag("EventPayload"), flag("Report"), flag("InitOptions"));
        let d = diff(&old.items, &new.items);
        let get = |n: &str| d.iter().find(|c| c.name == n).map(|c| (c.verdict.clone(), c.reason.clone().unwrap_or_default())).unwrap_or_else(|| panic!("{n}: {d:#?}"));
        assert_eq!(get("Plugin.priority").0, BREAKING);
        assert!(get("Plugin.priority").1.contains("breaks code that implements `Plugin`"));
        assert_eq!(get("Formatter.priority").0, BREAKING);
        // what a plugin's hook receives changed shape: its implementations still compile
        assert_eq!(get("InitOptions.debug").0, REVIEW, "a required field on what plugins receive: who implements it can't be told");
        assert_eq!(get("EventPayload.priority").0, REVIEW);
        assert_eq!(get("Report.priority").0, REVIEW);
        let changed = |extra: &str| {
            let a = api(&[("index.ts", "export interface Plugin { onInit(options: { a: string }): void; describe(): string }\nexport function use(p: Plugin): void {}\n")]);
            let b = api(&[("index.ts", &format!("export interface Plugin {{ {extra} }}\nexport function use(p: Plugin): void {{}}\n"))]);
            diff(&a, &b)
        };
        let d = changed("onInit(options: { a: string; b: number }): void; describe(): string");
        assert_eq!(d.len(), 1, "{d:#?}");
        assert_eq!((d[0].name.as_str(), d[0].verdict.as_str()), ("Plugin.onInit", COMPATIBLE), "{d:#?}");
        assert!(d[0].reason.as_deref().unwrap().contains("what implementations of `Plugin` receive changed"));
        // a return type narrowed: their implementations must return less; widened: what they return still fits
        let d = changed("onInit(options: { a: string }): void; describe(): 'a' | 'b'");
        assert_eq!((d[0].name.as_str(), d[0].verdict.as_str()), ("Plugin.describe", REVIEW), "not a subset of `string`: left to TypeScript {d:#?}");
        let d = changed("onInit(options: { a: string }): void | false; describe(): string");
        assert_eq!((d[0].name.as_str(), d[0].verdict.as_str()), ("Plugin.onInit", COMPATIBLE), "{d:#?}");
        let narrowed = {
            let a = api(&[("index.ts", "export interface Plugin { describe(): string | number }\nexport function use(p: Plugin): void {}\n")]);
            let b = api(&[("index.ts", "export interface Plugin { describe(): string }\nexport function use(p: Plugin): void {}\n")]);
            diff(&a, &b)
        };
        assert_eq!(narrowed[0].verdict, BREAKING, "{narrowed:#?}");
        assert!(narrowed[0].reason.as_deref().unwrap().contains("breaks code that implements `Plugin`"));
    }

    /// removals syntax used to miss: a namespace's member, a re-exported module's (`export * as ns`), a default
    /// class's member, an object of constants' key
    #[test]
    fn removals_inside_namespaces_defaults_and_constant_objects_are_seen() {
        let old = api(&[
            ("index.ts", "export namespace Utils { export function a(): void {}\nexport function b(): void {} }\nexport * as icons from './icons';\nexport { default as Dialog } from './dialog';\nexport const Colors = { primary: '#000', secondary: '#fff' } as const;\nexport const Sizes = Object.freeze({ sm: 1, md: 2 });\n"),
            ("icons.ts", "export const close = 'x';\nexport const open = 'o';\n"),
            ("dialog.ts", "export default class Dialog { open(): void {} close(): void {} }\n"),
        ]);
        let new = api(&[
            ("index.ts", "export namespace Utils { export function a(): void {} }\nexport * as icons from './icons';\nexport { default as Dialog } from './dialog';\nexport const Colors = { primary: '#111' } as const;\nexport const Sizes = Object.freeze({ md: 2, sm: 1 });\n"),
            ("icons.ts", "export const close = 'x';\n"),
            ("dialog.ts", "export default class Dialog { open(): void {} }\n"),
        ]);
        let d = diff(&old, &new);
        let mut b = breaking(&d);
        b.sort();
        assert_eq!(b, vec!["Colors.secondary removed: member removed", "Dialog.close removed: method removed", "Utils.b removed: member removed", "icons.open removed: member removed"], "{d:#?}");
    }

    /// a class exported now as a constructor-typed const, or turned into a function component: its members can't be
    /// read by syntax - review (TypeScript tells which), not every member removed
    #[test]
    fn a_class_no_longer_declared_as_one_leaves_its_members_to_review() {
        let old = api(&[("index.ts", "export class Client {\n  static VERSION: string;\n  customers: Resource;\n  on(e: string): void {}\n}\nexport class Group extends React.Component<P> {\n  state: S;\n  componentDidMount(): void {}\n  render(): Node { return null; }\n}\n")]);
        let new = api(&[("index.ts", "class ClientImpl { static VERSION: string; customers: Resource; on(e: string): void {} }\nexport const Client: ClientConstructor = ClientImpl as any;\nexport const Group = (props: P): Node => null;\n")]);
        let d = diff(&old, &new);
        assert!(breaking(&d).is_empty(), "{d:#?}");
        let on = d.iter().find(|c| c.name == "Client.on").unwrap_or_else(|| panic!("{d:#?}"));
        assert_eq!(on.verdict, REVIEW);
        assert!(on.reason.as_deref().unwrap().contains("no longer declared as a class (now a variable)"), "{d:#?}");
        assert!(d.iter().filter(|c| c.name.starts_with("Group.")).all(|c| c.verdict == REVIEW), "{d:#?}");
    }

    /// an `export *` whose module couldn't be read, gone: review - what it exported is unknown
    #[test]
    fn an_unread_export_star_removed_is_review() {
        let old = api(&[("index.ts", "export * from './icons/index';\nexport const a = 1;\n")]);
        let new = api(&[("index.ts", "export const a = 1;\n")]);
        let d = diff(&old, &new);
        assert_eq!(summary(&d), vec![("* from ./icons/index".to_string(), "removed".to_string(), REVIEW.to_string())], "{d:#?}");
    }

    /// TypeScript's verdict replaces syntax's review - but API marked @beta (or now @internal) stays review, labelled
    #[test]
    fn typescript_never_makes_unstable_api_breaking() {
        let change = |reason: &str| ApiChange { name: "P.x".into(), kind: "property".into(), change: "removed".into(), before: Some("x?: boolean".into()), after: None, verdict: REVIEW.into(), reason: Some(reason.into()), probe: false };
        let mut beta = change("@beta API: property removed");
        apply_typescript_verdict(&mut beta, BREAKING, Some("removed: not on `P`, own or inherited (TypeScript)"));
        assert_eq!((beta.verdict.as_str(), beta.reason.as_deref()), (REVIEW, Some("@beta API: removed: not on `P`, own or inherited (TypeScript)")));
        let mut internal = change("now marked @internal: no longer public API");
        apply_typescript_verdict(&mut internal, BREAKING, Some("x"));
        assert_eq!(internal.verdict, REVIEW);
        let mut plain = change("`P` now extends B: `x` may come from it");
        apply_typescript_verdict(&mut plain, BREAKING, Some("removed: not on `P`, own or inherited (TypeScript)"));
        assert_eq!(plain.verdict, BREAKING);
        let mut fine = change("@beta API: property removed");
        apply_typescript_verdict(&mut fine, COMPATIBLE, Some("still there"));
        assert_eq!((fine.verdict.as_str(), fine.reason.as_deref()), (COMPATIBLE, Some("still there")));
    }

    /// a class merged with a namespace of the same name (`class Cache {}` + `namespace Cache {}`): the class is the
    /// export, its members compared - whichever is declared first
    #[test]
    fn a_class_merged_with_a_namespace_keeps_its_members() {
        let old = api(&[("index.ts", "export class Cache {\n  restore(data: object): this { return this; }\n  extract(): object { return {}; }\n}\n")]);
        let new = api(&[("index.ts", "export declare namespace Cache { type Options = {}; }\nexport class Cache {\n  extract(): object { return {}; }\n  restore(data: object): this { return this; }\n}\n")]);
        assert_eq!(new.iter().find(|i| i.name == "Cache").unwrap().kind, "class");
        let d = diff(&old, &new);
        assert!(d.is_empty(), "{d:#?}");
        let local = api(&[("index.ts", "class Cache { restore(): void {} }\nnamespace Cache { export type O = 1; }\nexport { Cache };\n")]);
        assert_eq!(local[0].kind, "class");
    }

    /// `_`-prefixed exports (`_INTERNAL_x`) and entry points named internal aren't consumer API: their changes are
    /// listed as internal, never breaking, never dropped; an interface now re-exported from another package (no
    /// members read here) leaves its members to review
    #[test]
    fn underscore_exports_internal_entries_and_reexported_interfaces() {
        let old = api(&[("index.ts", "export function _INTERNAL_flush(): void {}\nexport interface StrategyContext { flagKey: string; flagType: string }\n")]);
        let new = api(&[("index.ts", "export { StrategyContext } from '@scope/core';\n")]);
        let d = diff(&old, &new);
        let flush = d.iter().find(|c| c.name == "_INTERNAL_flush").expect("listed");
        assert_eq!((flush.verdict.as_str(), flush.reason.as_deref()), (INTERNAL, Some("internal API: export removed")));
        assert!(breaking(&d).is_empty(), "{d:#?}");
        assert!(d.iter().filter(|c| c.name.starts_with("StrategyContext.")).all(|c| c.verdict == REVIEW && c.reason.as_deref().unwrap().contains("no longer declared as an interface")), "{d:#?}");
        let entry = |sub: &str, items: Vec<ApiItem>| EntryApi { subpath: sub.into(), main_file: "x.ts".into(), items, ..Default::default() };
        let pkg = |entries: Vec<EntryApi>| PackageApi { id: "x".into(), main_file: "index.ts".into(), entries, ..Default::default() };
        let gone = api(&[("index.ts", "export const a = 1;\n")]);
        let d = package_diff(&pkg(vec![entry("./utilities/internal", gone.clone()), entry("./internal", gone.clone())]), &pkg(vec![entry("./utilities/internal", vec![])]));
        let names: Vec<&str> = d.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names.len(), 2, "{d:#?}");
        assert!(names.contains(&"./utilities/internal:a") && names.contains(&"./internal"), "{d:#?}");
        assert!(d.iter().all(|c| c.verdict == INTERNAL && c.reason.as_deref().unwrap().starts_with("internal API: ")), "{d:#?}");
        assert_eq!(bump(&d), "patch");
    }

    /// a private package (package.json `private: true`, never published): its breaking changes are review, labelled
    #[test]
    fn a_private_packages_changes_are_not_breaking() {
        let dir = std::env::temp_dir().join(format!("bitx-api-private-{}", uuid::Uuid::new_v4().simple()));
        for (side, src) in [("old", "export function a(): void {}\nexport function b(): void {}\n"), ("new", "export function a(): void {}\n")] {
            std::fs::create_dir_all(dir.join(side)).unwrap();
            std::fs::write(dir.join(side).join("index.ts"), src).unwrap();
            std::fs::write(dir.join(side).join("package.json"), r#"{ "name": "@scope-internal/tools", "private": true }"#).unwrap();
        }
        let (old, new) = (package_api("x", &dir.join("old"), "index.ts"), package_api("x", &dir.join("new"), "index.ts"));
        std::fs::remove_dir_all(&dir).ok();
        assert!(new.private);
        let d = package_diff(&old, &new);
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].verdict.as_str(), d[0].reason.as_deref()), (REVIEW, Some("private package (not published): export removed")));
        let mut c = d[0].clone();
        apply_typescript_verdict(&mut c, BREAKING, Some("removed: not exported, re-exports included (TypeScript)"));
        assert_eq!(c.verdict, REVIEW);
    }

    /// private but published by a script (apollo-client 2.3.3's deploy.sh): its changes keep their verdicts; a
    /// TypeScript entry whose package ships hand-written declarations (stripe-js's `types/index.d.ts`) is read from them
    #[test]
    fn published_private_packages_and_hand_written_declarations() {
        let dir = std::env::temp_dir().join(format!("bitx-api-published-{}", uuid::Uuid::new_v4().simple()));
        for (side, decl) in [("old", "export interface Options { a: string }\nexport declare const load: () => void;\n"), ("new", "export declare const load: () => void;\n")] {
            std::fs::create_dir_all(dir.join(side).join("types")).unwrap();
            std::fs::write(dir.join(side).join("index.ts"), "export const load = () => {};\n").unwrap();
            std::fs::write(dir.join(side).join("types/index.d.ts"), decl).unwrap();
            std::fs::write(dir.join(side).join("package.json"), r#"{ "name": "lib", "private": true, "types": "types/index.d.ts", "scripts": { "deploy": "./scripts/deploy.sh" } }"#).unwrap();
        }
        let (old, new) = (package_api("x", &dir.join("old"), "index.ts"), package_api("x", &dir.join("new"), "index.ts"));
        std::fs::remove_dir_all(&dir).ok();
        assert!(!new.private);
        let d = package_diff(&old, &new);
        assert_eq!(summary(&d), vec![("Options".to_string(), "removed".to_string(), BREAKING.to_string())], "{d:#?}");
    }

    /// A TypeScript source entry whose `types` names its own build's declarations (sindresorhus' `distribution/`, a
    /// tsconfig `outDir`): read from the source whether the build is there or not - a git revision or a version's
    /// files have no build, and two kinds of entry compared name every type from a different declaration
    #[test]
    fn a_source_entry_is_read_from_source_when_types_names_its_build() {
        let dir = std::env::temp_dir().join(format!("bitx-api-built-types-{}", uuid::Uuid::new_v4().simple()));
        // (the output directory: a known build directory; the tsconfig's `outDir`; a build config's; one set by the
        // config it extends, relative to that config; a shared config's, by `${configDir}`)
        let cases: [(&str, &str, &[(&str, &str)]); 5] = [
            ("distribution", "distribution", &[]),
            ("own", "types-out", &[("tsconfig.json", r#"{ "compilerOptions": { "outDir": "./types-out" } }"#)]),
            ("build", "types-out", &[("tsconfig.json", "{}"), ("tsconfig.build.json", r#"{ "compilerOptions": { "declarationDir": "types-out" } }"#)]),
            ("extends", "types-out", &[("tsconfig.json", r#"{ "extends": "./config/base.json" }"#), ("config/base.json", r#"{ "compilerOptions": { "outDir": "../types-out" } }"#)]),
            ("shared", "types-out", &[("tsconfig.json", r#"{ "extends": "@acme/tsconfig" }"#), ("node_modules/@acme/tsconfig/tsconfig.json", r#"{ "compilerOptions": { "outDir": "${configDir}/types-out" } }"#)]),
        ];
        for (pkg, out_dir, configs) in cases {
            let d = dir.join(pkg);
            std::fs::create_dir_all(d.join("source")).unwrap();
            std::fs::create_dir_all(d.join(out_dir)).unwrap();
            std::fs::write(d.join("source/index.ts"), "export const load = (n: number) => n;\n").unwrap();
            std::fs::write(d.join(out_dir).join("index.d.ts"), "export declare const load: (n: number) => number;\n").unwrap();
            std::fs::write(d.join("package.json"), format!(r#"{{ "name": "lib", "types": "./{out_dir}/index.d.ts" }}"#)).unwrap();
            for (f, t) in configs {
                std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
                std::fs::write(d.join(f), t).unwrap();
            }
            let a = package_api("x", &d, "source/index.ts");
            assert_eq!(a.main_file, "source/index.ts", "{pkg}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// required type parameters added to a class, interface or type alias break references written without them; ones
    /// with defaults, or a function's (inferred at calls), don't. An object alias that became an alias of a generic
    /// base type leaves its members to review (TypeScript looks them up through the alias)
    #[test]
    fn required_type_parameters_and_aliased_object_types() {
        let v = |a: &str, b: &str| diff(&api(&[("index.ts", a)]), &api(&[("index.ts", b)]));
        let d = v("export class Strategy { run(): void {} }\n", "export class Strategy<TStatus, TProvider> { run(): void {} }\n");
        assert_eq!(breaking(&d), vec!["Strategy changed: required type parameters added: references to `Strategy` without type arguments stop compiling".to_string()], "{d:#?}");
        assert!(breaking(&v("export interface Opts { a: string }\n", "export interface Opts<T = unknown> { a: string }\n")).is_empty());
        assert!(breaking(&v("export function f(a: string): void {}\n", "export function f<T>(a: string): void {}\n")).is_empty());
        assert_eq!(breaking(&v("export type R = { a: string };\n", "export type R<T> = { a: string };\n")).len(), 1);
        let d = v("export type FinalResult<T> = { details?: T; errors?: string[] };\n", "export type FinalResult<T> = BaseFinalResult<T, Status>;\n");
        assert!(breaking(&d).is_empty(), "{d:#?}");
        assert!(d.iter().filter(|c| c.name.starts_with("FinalResult.")).all(|c| c.verdict == REVIEW), "{d:#?}");
    }

    /// a CommonJS entry with its own declarations (`index.js` + `index.d.ts`): the declarations are its API
    #[test]
    fn a_commonjs_entry_is_read_from_its_declarations() {
        let items = api(&[("index.ts", "export * from './lib/index.js';\n"), ("lib/index.js", "module.exports = { parse: function () {} };\n"), ("lib/index.d.ts", "export declare function parse(s: string): object;\n")]);
        assert_eq!(items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["parse"]);
        let dir = std::env::temp_dir().join(format!("bitx-api-cjs-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.js"), "module.exports = function f() {};\n").unwrap();
        std::fs::write(dir.join("index.d.ts"), "declare function f(a: number): void;\nexport = f;\nexport declare const version: string;\n").unwrap();
        let a = package_api("x", &dir, "index.js");
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(a.main_file, "index.d.ts");
        assert!(a.items.iter().any(|i| i.name == "version"), "{:#?}", a.items);
    }

    /// A generated SDK's shape: hundreds of models re-exported through `export *` chains, each importing the
    /// namespace that re-exports it (`import type * as Api from "../index"`) to extend another model through it -
    /// cycles through `../index` at every level - with base classes and big unions. Read in seconds, every inherited
    /// member found (a cycle reached by another relative path was once read again, and again, without end).
    fn generated_sdk(models: usize, version: usize) -> Vec<(String, String)> {
        let union = |n: usize| (0..n).map(|k| format!("\"value_{k}\"")).collect::<Vec<_>>().join(" | ");
        let mut files = vec![
            ("index.ts".to_string(), "export * as Api from \"./api/index.js\";\nexport * from \"./api/index.js\";\nexport { Client } from \"./Client.js\";\nexport * from \"./errors/index.js\";\n".to_string()),
            ("api/index.ts".into(), "export * from \"./resources/index.js\";\nexport * from \"./types/index.js\";\n".into()),
            ("errors/index.ts".into(), "export { ApiError } from \"./ApiError.js\";\nexport { TimeoutError } from \"./TimeoutError.js\";\n".into()),
            ("errors/ApiError.ts".into(), "export class ApiError extends Error {\n    readonly statusCode?: number;\n    constructor(message: string) { super(message); }\n}\n".into()),
            ("errors/TimeoutError.ts".into(), "import * as errors from \"./index.js\";\nexport class TimeoutError extends errors.ApiError {\n    readonly timeoutMs: number = 0;\n}\n".into()),
            ("Client.ts".into(), "import * as Api from \"./api/index.js\";\nexport class Client {\n    get models(): Api.Model0 { return null as any; }\n}\n".into()),
        ];
        let mut types = String::new();
        let mut resources = String::new();
        for i in 0..models {
            types.push_str(&format!("export * from \"./Model{i}.js\";\n"));
            // chains of bases through the namespace, 25 deep: Model{i} extends Model{i+1} (read before its base)
            let bases = if (i + 1) % 25 != 0 && i + 1 < models { format!(" extends Api.Model{}", i + 1) } else { String::new() };
            let extra = if version > 0 && i % 7 == 0 { format!("    added{i}?: string;\n") } else { String::new() };
            files.push((format!("api/types/Model{i}.ts"), format!("import type * as Api from \"../index.js\";\n\nexport interface Model{i}{bases} {{\n    field{i}: string;\n    kind{i}?: {} | undefined;\n    nested{i}?: Api.Model{}[] | (Api.Model{} & {{ tag: {} }});\n{extra}}}\n", union(40 + version), (i + 3) % models, (i + 5) % models, union(12))));
            if i % 10 == 0 {
                let r = i / 10;
                resources.push_str(&format!("export * as resource{r} from \"./resource{r}/index.js\";\nexport * from \"./resource{r}/types/index.js\";\n"));
                files.push((format!("api/resources/resource{r}/index.ts"), "export * from \"./types/index.js\";\nexport * from \"./client/index.js\";\n".into()));
                files.push((format!("api/resources/resource{r}/client/index.ts"), format!("import type * as Api from \"../../../index.js\";\nexport interface Resource{r}Options {{ timeout?: number }}\nexport class Resource{r}Client {{\n    list(request?: Api.Request{r}): Promise<Api.Model{i}[]> {{ return null as any; }}\n}}\n")));
                files.push((format!("api/resources/resource{r}/types/index.ts"), format!("export * from \"./Request{r}.js\";\n")));
                files.push((format!("api/resources/resource{r}/types/Request{r}.ts"), format!("import type * as Api from \"../../../../index.js\";\n\nexport interface Request{r} extends Api.Model{i} {{\n    page?: number;\n}}\n")));
            }
        }
        files.push(("api/types/index.ts".into(), types));
        files.push(("api/resources/index.ts".into(), resources));
        files
    }

    fn on_api_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
        std::thread::scope(|s| std::thread::Builder::new().stack_size(EXTRACT_STACK).spawn_scoped(s, f).unwrap().join().unwrap())
    }

    fn write_tree(files: &[(String, String)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bitx-api-{}", uuid::Uuid::new_v4().simple()));
        for (f, src) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        }
        dir
    }

    #[test]
    fn a_generated_sdk_with_cycles_through_its_index_is_read_in_seconds() {
        let (old_dir, new_dir) = (write_tree(&generated_sdk(200, 0)), write_tree(&generated_sdk(200, 1)));
        let started = std::time::Instant::now();
        let (old, new) = (package_api("x", &old_dir, "index.ts"), package_api("x", &new_dir, "index.ts"));
        let changes = package_diff(&old, &new);
        let secs = started.elapsed().as_secs_f64();
        assert!(secs < 10.0, "a generated SDK's API took {secs:.1}s");
        assert!(old.problems.is_empty() && new.problems.is_empty(), "{:?}", new.problems);
        let ns = new.items.iter().find(|i| i.name == "Api").expect("the namespace");
        assert_eq!(ns.members.iter().filter(|m| m.name.starts_with("Model")).count(), 200);
        // the first model inherits every field down its chain of bases, through the cycle
        let x = on_api_stack(|| {
            let mut x = Extractor::new(&new_dir, &std::sync::Arc::new(WorkspacePackages::default()));
            x.sorted_exports(&new_dir.join("index.ts"));
            (x.exhausted, x.exports)
        });
        assert!(x.0.is_none(), "{:?}", x.0);
        let exports = x.1;
        let model0 = exports[&new_dir.join("api/types/Model0.ts")].iter().find(|i| i.name == "Model0").unwrap().clone();
        assert!(model0.unresolved_bases.is_empty(), "{:?}", model0.unresolved_bases);
        for i in [1, 12, 24] {
            assert!(model0.members.iter().any(|m| m.name == format!("field{i}") && m.from.is_some()), "field{i} inherited: {:?}", model0.members.iter().map(|m| &m.name).collect::<Vec<_>>());
        }
        let timeout = exports[&new_dir.join("errors/TimeoutError.ts")][0].clone();
        assert!(timeout.members.iter().any(|m| m.name == "statusCode" && m.from.as_deref() == Some("errors.ApiError")), "{:?}", timeout.members);
        // what was added are optional properties: features, nothing breaks
        assert!(changes.iter().any(|c| c.name == "Api.Model0" || c.name.contains("added7")), "{changes:?}");
        assert!(changes.iter().all(|c| c.verdict != BREAKING), "{:?}", changes.iter().filter(|c| c.verdict == BREAKING).collect::<Vec<_>>());
        let _ = (std::fs::remove_dir_all(&old_dir), std::fs::remove_dir_all(&new_dir));
    }

    #[test]
    fn a_module_has_one_path_however_it_is_reached() {
        assert_eq!(normalized(PathBuf::from("/w/src/api/types/../index.ts")), PathBuf::from("/w/src/api/index.ts"));
        assert_eq!(normalized(PathBuf::from("/w/src/./a/../../b.ts")), PathBuf::from("/w/b.ts"));
        // `..` after a link goes up from where the link points (a pnpm package directory)
        let dir = write_tree(&[("store/pkg/dist/index.d.ts".to_string(), String::new()), ("store/types.d.ts".to_string(), String::new())]);
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("store/pkg"), dir.join("node_modules/pkg")).unwrap();
            let up = normalized(dir.join("node_modules/pkg/../types.d.ts"));
            assert_eq!(up.canonicalize().unwrap(), dir.join("store/types.d.ts").canonicalize().unwrap());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_budget_bounds_reading_and_leaves_bases_to_review() {
        let dir = write_tree(&generated_sdk(60, 0));
        let (items, exhausted, exports) = on_api_stack(|| {
            let mut x = Extractor::new(&dir, &std::sync::Arc::new(WorkspacePackages::default()));
            x.max_steps = 50;
            (x.sorted_exports(&dir.join("index.ts")), x.exhausted, x.exports)
        });
        assert!(exhausted.is_some());
        // every export is still read; the bases past the budget are named as unread, for review
        let ns = items.iter().find(|i| i.name == "Api").unwrap();
        assert_eq!(ns.members.iter().filter(|m| m.name.starts_with("Model")).count(), 60);
        assert!(exports.values().flatten().any(|i| !i.unresolved_bases.is_empty()));
        let a = package_api("x", &dir, "index.ts");
        assert!(partial_reason(&a).is_none(), "the default budget is far above this: {:?}", a.problems);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn api(files: &[(&str, &str)]) -> Vec<ApiItem> {
        // one directory per call: tests run in parallel
        let dir = std::env::temp_dir().join(format!("bitx-api-{}", uuid::Uuid::new_v4().simple()));
        let _ = std::fs::remove_dir_all(&dir);
        for (f, src) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        }
        let a = package_api("x", &dir, "index.ts");
        assert!(a.problems.is_empty(), "{:?}", a.problems);
        a.items
    }

    /// trpc: `createTRPCClient` gained a first overload, its old signature kept - re-exported as
    /// `createTRPCProxyClient` too. Both names list the one overload added, nothing removed.
    #[test]
    fn an_overload_added_to_a_function_reads_the_same_under_its_alias() {
        let alias = "export { create as createProxy };\n";
        let old = api(&[("index.ts", &format!("export function create(opts: {{ links: string[] }}): string {{ return ''; }}\n{alias}"))]);
        let new = api(&[("index.ts", &format!("export function create(opts: {{ router: number }}): string;\nexport function create(opts: {{ links: string[] }}): string;\nexport function create(opts: any): string {{ return ''; }}\n{alias}"))]);
        let mut rows: Vec<(String, String)> = diff(&old, &new).into_iter().map(|c| (c.name, c.change)).collect();
        rows.sort();
        assert_eq!(rows, [("create".to_string(), "added".to_string()), ("createProxy".into(), "added".into())], "{rows:?}");
    }

    /// trpc: `type SubscriptionResolver<…> = { (input, opts): Unsubscribable; <TOpts>(input, opts?): … }` - its call
    /// signatures are its overloads, listed under its name (not `SubscriptionResolver.`, kind `index`); construct and
    /// index signatures by what they are
    #[test]
    fn call_construct_and_index_signatures_are_named() {
        let old = api(&[("index.ts", "export type Resolver = { (input: string): number; <T>(input: string, opts?: T): string };\nexport interface Ctor { new (a: string): object; [key: string]: unknown }\n")]);
        let new = api(&[("index.ts", "export type Resolver = { (input: string, ctx: object): number; <T>(input: string, opts?: T): string };\nexport interface Ctor { new (a: number): object; [key: number]: unknown }\n")]);
        let mut rows: Vec<(String, String, String)> = diff(&old, &new).into_iter().map(|c| (c.name, c.kind, c.change)).collect();
        rows.sort();
        let row = |n: &str, k: &str| (n.to_string(), k.to_string(), "changed".to_string());
        assert_eq!(rows, [row("Ctor.[index]", "index"), row("Ctor.constructor", "constructor"), row("Resolver", "overload")], "{rows:?}");
    }

    #[test]
    fn a_member_removed_from_a_declaration_the_package_does_not_export_changes_the_export_naming_it() {
        let read = |stack: &str| {
            let dir = std::env::temp_dir().join(format!("bitx-api-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("index.ts"), "export { type StackProps, stack } from './stack';\n").unwrap();
            std::fs::write(dir.join("stack.ts"), stack).unwrap();
            let a = package_api("x", &dir, "index.ts");
            let _ = std::fs::remove_dir_all(&dir);
            a
        };
        let before = read("export type Base = { wrap?: string; gap?: number };\nexport type StackProps = Base & { spacing?: string };\nexport function stack(p: StackProps): string { return ''; }\n");
        let now = read("export type Base = { gap?: number };\nexport type StackProps = Base & { spacing?: string };\nexport function stack(p: StackProps): string { return ''; }\n");
        let changes = package_diff(&before, &now);
        let wrap = changes.iter().find(|c| c.name == "StackProps.wrap").unwrap_or_else(|| panic!("{changes:?}"));
        assert_eq!((wrap.change.as_str(), wrap.verdict.as_str()), ("removed", BREAKING), "{wrap:?}");
        assert!(wrap.reason.as_deref().is_some_and(|r| r.contains("`Base`")), "{wrap:?}");
        // the same package read twice: no change
        assert!(package_diff(&before, &before).is_empty());
    }

    #[test]
    fn exports_naming_a_changed_declaration_are_probed_transitively() {
        let before = "export type A = { x?: string; y?: string };\nexport type U = A | { z: number };\nexport function f(p: U): void {}\nexport function g(n: number): void {}\nexport interface H { take(u: U): void; other(): void }\n";
        let now = before.replace("y?: string ", "");
        let pkg = |src: &str| PackageApi { id: "x".into(), items: api(&[("index.ts", src)]), ..Default::default() };
        let (b, n) = (pkg(before), pkg(&now));
        let changes = package_diff(&b, &n);
        assert!(changes.iter().any(|c| c.name == "A.y"), "{changes:?}");
        let probes = dependent_probes(&b, &n, &changes);
        let names: Vec<(&str, &str)> = probes.iter().map(|c| (c.name.as_str(), c.reason.as_deref().unwrap_or(""))).collect();
        // U names A; f and H (its `take`) name U: each leads back to A, g names neither
        assert!(names.contains(&("U", "references `A`")), "{names:?}");
        assert!(names.contains(&("f", "references `A`")), "{names:?}");
        assert!(names.contains(&("H", "references `A`")), "{names:?}");
        assert!(!names.iter().any(|(n, _)| *n == "g" || *n == "A"), "{names:?}");
        assert!(probes.iter().all(|c| c.probe && c.verdict == REVIEW));
        // with the inferred ones, each export once
        let all = typescript_probes(&b, &n, &changes, true);
        let mut seen = HashSet::new();
        assert!(all.iter().all(|c| seen.insert(c.name.clone())), "{all:?}");
    }

    /// a change to a member internal by convention only (`Client._make`) doesn't make its owner a change of its own: the
    /// owner's members naming a changed declaration are still probed (`getConfig(): Config`, `Config` widened)
    #[test]
    fn a_conventional_internal_change_leaves_its_owner_probed() {
        let pkg = |src: &str| PackageApi { id: "x".into(), items: api(&[("index.ts", src)]), ..Default::default() };
        // (an untyped field holding a function: its signature is read from its value, which the class's text drops - the
        // class reads the same)
        let before = pkg("export interface Config { a: string }\nexport class Client {\n  _make = (c: Config): Config => c;\n  getConfig(): Config { return null as any; }\n}\n");
        let now = pkg("export interface Config { a: string | number }\nexport class Client {\n  _make = (c: Config, n?: number): Config => c;\n  getConfig(): Config { return null as any; }\n}\n");
        assert_eq!(before.items.iter().find(|i| i.name == "Client").map(|i| &i.signature), now.items.iter().find(|i| i.name == "Client").map(|i| &i.signature));
        let changes = package_diff(&before, &now);
        assert!(changes.iter().any(|c| c.name == "Client._make" && c.verdict == INTERNAL), "{changes:#?}");
        let probes = dependent_probes(&before, &now, &changes);
        assert!(probes.iter().any(|c| c.name == "Client.getConfig" || c.name == "Client"), "{probes:#?} {changes:#?}");
    }

    /// a key the interface also declares (`m`), added to the const merged with it: the const's change - the interface,
    /// read the same, is still probed through the type it names; and a member change either side may have is neither
    /// side's own: both sides still probed
    #[test]
    fn a_member_both_sides_have_leaves_the_interface_probed() {
        let pkg = |src: &str| PackageApi { id: "x".into(), items: api(&[("index.ts", src)]), ..Default::default() };
        let before = pkg("export interface _Dep { a: string }\nexport interface X { m: number; get(): _Dep }\nexport const X = { k: 1 };\n");
        let now = pkg("export interface _Dep { a: number }\nexport interface X { m: number; get(): _Dep }\nexport const X = { k: 1, m: 1 };\n");
        let changes = package_diff(&before, &now);
        let m = changes.iter().find(|c| c.name == "X.m").unwrap_or_else(|| panic!("{changes:#?}"));
        assert_eq!(change_side(m, "X.m", &before.items, &now.items), Some(true), "{m:?}");
        let probes = dependent_probes(&before, &now, &changes);
        assert!(probes.iter().any(|c| (c.name == "X" && c.kind == "interface") || c.name == "X.get"), "{probes:#?} {changes:#?}");
        // (the same text on both sides: can't be told)
        let mut x = now.items.iter().find(|i| i.name == "X").unwrap().clone();
        x.members = vec![member("m".into(), "property", "m".into(), false)];
        let mut ox = x.clone();
        ox.members.clear();
        if let Some(c) = ox.merged_const.as_deref_mut() {
            c.members.retain(|m| m.name != "m");
        }
        let added = ApiChange { name: "X.m".into(), kind: "property".into(), change: "added".into(), before: None, after: Some("m".into()), verdict: FEATURE.into(), reason: None, probe: false };
        assert_eq!(change_side(&added, "X.m", std::slice::from_ref(&ox), std::slice::from_ref(&x)), None);
    }

    /// the const merged with an interface, read the same, its type naming a changed declaration: probed as its own
    /// kind under the name - const first in export declarations, interface first exported by `export { X }`, and
    /// beside a change to the interface itself - by `dependent_probes` and by `import_probes`
    #[test]
    fn the_const_merged_with_an_interface_is_probed_for_what_its_type_names() {
        let pkg = |src: &str| PackageApi { id: "x".into(), items: api(&[("index.ts", src)]), ..Default::default() };
        let shapes = [
            ("export interface Dep { a: string }\nexport const X: { make(d: Dep): X } = null as any;\nexport interface X { run(): void }\n", "export interface Dep { a: number }\nexport const X: { make(d: Dep): X } = null as any;\nexport interface X { run(): void }\n"),
            ("export interface Dep { a: string }\ninterface X { run(): void }\nconst X: { make(d: Dep): X } = null as any;\nexport { X };\n", "export interface Dep { a: number }\ninterface X { run(): void }\nconst X: { make(d: Dep): X } = null as any;\nexport { X };\n"),
            ("export interface Dep { a: string }\nexport interface X { run(): void }\nexport const X: { make(d: Dep): X } = null as any;\n", "export interface Dep { a: number }\nexport interface X { run(): void; stop(): void }\nexport const X: { make(d: Dep): X } = null as any;\n"),
        ];
        for (b, n) in shapes {
            let (before, now) = (pkg(b), pkg(n));
            let x = now.items.iter().find(|i| i.name == "X").unwrap();
            assert_eq!((x.kind.as_str(), x.merged_const.as_ref().map(|c| c.kind.as_str())), ("interface", Some("variable")), "{x:#?}");
            let changes = package_diff(&before, &now);
            let probes = dependent_probes(&before, &now, &changes);
            assert!(probes.iter().any(|c| c.name == "X" && c.kind == "variable"), "{n}: {probes:#?} {changes:#?}");
            let taken: HashSet<(String, String)> = changes.iter().map(|c| (c.name.clone(), c.kind.clone())).collect();
            let probes = import_probes(&before, &now, &taken, "dep");
            assert!(probes.iter().any(|c| c.name == "X" && c.kind == "variable"), "{n}: {probes:#?}");
        }
    }

    /// a public const beside an `@internal` interface of its name is compared as the public API it is
    #[test]
    fn a_public_const_beside_an_internal_interface_is_compared() {
        let d = diff(
            &api(&[("index.ts", "/** @internal */\nexport interface X { run(): void }\nexport const X: { make(a: string): X } = null as any;\n")]),
            &api(&[("index.ts", "/** @internal */\nexport interface X { run(): void }\nexport const X: { make(a: number): X } = null as any;\n")]),
        );
        assert!(d.iter().any(|c| c.name == "X" && c.kind == "variable" && c.verdict != INTERNAL && c.verdict != COMPATIBLE), "{d:#?}");
        let d = diff(
            &api(&[("index.ts", "/** @internal */\nexport interface X { run(): void }\nexport const X: { make(a: string): X } = null as any;\n")]),
            &api(&[("index.ts", "/** @internal */\nexport interface X { run(): void }\n")]),
        );
        assert_eq!(bump(&d), "major", "{d:#?}");
    }

    /// a function declared before the interface of its name, both exported by `export { X }`: the function is kept as
    /// the interface's value, and compared
    #[test]
    fn a_function_before_its_interface_is_kept_as_its_value() {
        let src = |p: &str| format!("function X(a: {p}): X {{ return null as any; }}\ninterface X {{ run(): void }}\nexport {{ X }};\n");
        let old = api(&[("index.ts", &src("string"))]);
        let x = old.iter().find(|i| i.name == "X").unwrap();
        assert_eq!((x.kind.as_str(), x.merged_const.as_ref().map(|c| c.kind.as_str())), ("interface", Some("function")), "{x:#?}");
        let d = diff(&old, &api(&[("index.ts", &src("number"))]));
        assert!(d.iter().any(|c| c.name == "X" && c.kind == "function" && c.change == "changed"), "{d:#?}");
        let d = diff(&old, &api(&[("index.ts", "interface X { run(): void }\nexport { X };\n")]));
        assert_eq!(bump(&d), "major", "{d:#?}");
        // (in export declarations too)
        let src = |p: &str| format!("export function X(a: {p}): X {{ return null as any; }}\nexport interface X {{ run(): void }}\n");
        let d = diff(&api(&[("index.ts", &src("string"))]), &api(&[("index.ts", "export interface X { run(): void }\n")]));
        assert_eq!(bump(&d), "major", "{d:#?}");
    }

    /// an interface removed while the const of its name stays, neither with members: the interface is removed
    #[test]
    fn an_interface_removed_beside_its_kept_const_is_removed() {
        let d = diff(&api(&[("index.ts", "export interface X {}\nexport const X = 1;\n")]), &api(&[("index.ts", "export const X = 1;\n")]));
        assert!(d.iter().any(|c| c.name == "X" && c.kind == "interface" && c.change == "removed" && c.verdict == BREAKING), "{d:#?}");
        assert_eq!(bump(&d), "major");
        let d = diff(&api(&[("index.ts", "export const X = 1;\nexport interface X {}\n")]), &api(&[("index.ts", "export const X = 1;\n")]));
        assert_eq!(bump(&d), "major", "{d:#?}");
    }

    /// `Error.cause` is lib es2022's: one removed from a class extending `Error` stays breaking, marked
    #[test]
    fn an_error_cause_removed_stays_breaking() {
        let d = diff(&api(&[("index.ts", "export class E extends Error {\n  cause?: unknown;\n}\n")]), &api(&[("index.ts", "export class E extends Error {}\n")]));
        let c = d.iter().find(|c| c.name == "E.cause").unwrap();
        assert!(c.verdict == BREAKING && c.reason.as_deref().unwrap().contains(MAY_STILL_BE_THERE), "{d:#?}");
        assert_eq!(bump(&d), "major");
    }

    /// the inferred const merged with an interface in a subpath entry (`./sub:X`): probed beside the interface's change
    #[test]
    fn an_inferred_const_merged_with_an_interface_in_a_subpath_is_probed() {
        let entry = |src: &str| {
            let items = api(&[("index.ts", src)]);
            PackageApi { id: "x".into(), entries: vec![EntryApi { subpath: "./sub".into(), main_file: "sub.ts".into(), items, ..Default::default() }], ..Default::default() }
        };
        // (the interface's own line changed: a change named `./sub:X`)
        let before = entry("function makeX() { return { a: 1 }; }\nexport interface A { run(): void }\nexport interface B { run(): void }\nexport interface X extends A {}\nexport const X = makeX();\n");
        let now = entry("function makeX() { return { a: 'x' }; }\nexport interface A { run(): void }\nexport interface B { run(): void }\nexport interface X extends B {}\nexport const X = makeX();\n");
        let changes = package_diff(&before, &now);
        assert!(changes.iter().any(|c| c.name == "./sub:X" && c.kind == "interface"), "{changes:#?}");
        let probes = typescript_probes(&before, &now, &changes, true);
        assert!(probes.iter().any(|c| c.name == "./sub:X" && c.kind == "variable" && c.probe), "{probes:#?} {changes:#?}");
    }

    /// the const merged with an interface, its type left to inference (`export const X = makeX()`): probed as its own
    /// kind under the shared name - beside a change to the interface of that name, too
    #[test]
    fn an_inferred_const_merged_with_an_interface_is_probed() {
        let pkg = |src: &str| PackageApi { id: "x".into(), items: api(&[("index.ts", src)]), ..Default::default() };
        let before = pkg("function makeX() { return { a: 1 }; }\nexport interface X { run(): void }\nexport const X = makeX();\n");
        let now = pkg("function makeX() { return { a: 'x' }; }\nexport interface X { run(): void; stop(): void }\nexport const X = makeX();\n");
        assert_eq!(inferred_names(&now), vec!["X".to_string()]);
        let changes = diff(&before.items, &now.items);
        let probes = typescript_probes(&before, &now, &changes, true);
        assert!(probes.iter().any(|c| c.name == "X" && c.kind == "variable" && c.probe), "{probes:#?} {changes:#?}");
    }

    #[test]
    fn follows_exports_and_strips_bodies() {
        let items = api(&[
            ("index.ts", "export * from './auth';\nexport * from './util';\nexport { Session as AuthSession } from './session';\nimport { helper } from './util';\nexport { helper };\nexport default function main(a: number): string { return '' }\nexport function opts(o: { a: number } = { a: 1 }, n = 2): void {}\n"),
            ("auth.ts", "export async function signIn(user: string, opts?: { remember: boolean }): Promise<void> { await x(); }\nexport const refresh = (token: string): boolean => true;\nexport interface User { id: string }\n"),
            ("session.ts", "export class Session {\n  private secret = 1;\n  constructor(public id: string) { this.x = 1; }\n  renew(ms: number): void { }\n  #hidden() {}\n}\n"),
            ("util.ts", "export const helper = 42;\nexport const { useTheme, Provider: ThemeProvider } = createTheme<T>({});\nexport { default as Docs } from './docs.mdx';\n"),
            ("docs.mdx", "# Hello 💻\n"),
        ]);
        let get = |n: &str| items.iter().find(|i| i.name == n).unwrap_or_else(|| panic!("{n} missing: {items:#?}"));
        assert_eq!(get("signIn").kind, "function");
        assert!(get("signIn").signature.contains("signIn(user: string, opts?: {"), "{}", get("signIn").signature);
        assert!(!get("signIn").signature.contains("await"));
        assert_eq!(get("refresh").signature, "const refresh: (token: string) => boolean");
        assert_eq!(get("helper").signature, "const helper = 42");
        let s = &get("AuthSession").signature;
        assert!(s.contains("renew(ms: number): void") && !s.contains("secret") && !s.contains("hidden") && !s.contains("this.x"), "{s}");
        assert_eq!(get("User").kind, "interface");
        assert_eq!(get("useTheme").signature, "const { useTheme } = createTheme(…)");
        assert_eq!(get("ThemeProvider").kind, "variable");
        assert_eq!(get("Docs").kind, "asset");
        assert_eq!(get("opts").signature, "function opts(o?: {\n    a: number;\n}, n?): void");
        assert_eq!(get("default").kind, "function");
        assert!(get("default").signature.contains("main(a: number): string"), "{}", get("default").signature);
    }

    /// a dependency whose change only adds exports (comments edited beside) leaves its dependents uncompared; one that
    /// changes, narrows or removes one, or adds a member to one, doesn't
    #[test]
    fn only_exports_added_is_additive() {
        let pkg = |src: &str| PackageApi { id: "x".into(), main_file: "index.ts".into(), items: api(&[("index.ts", src)]), ..Default::default() };
        let base = "/** joins */\nexport function join(a: string[], sep?: string): string { return a.join(sep); }\nexport interface Opts { trim?: boolean }\n";
        let before = pkg(base);
        // a new export, and the comments reworded
        let added = pkg("/** joins the parts */\nexport function join(a: string[], sep?: string): string { return a.join(sep); }\nexport interface Opts { trim?: boolean }\n// new\nexport function split(s: string): string[] { return s.split(','); }\nexport type Part = string;\n");
        let d = package_diff(&before, &added);
        assert!(!d.is_empty() && additions_only(&d), "{d:#?}");
        assert_eq!(bump(&d), "minor");
        // comments only: no change at all (not a seed: its dependents aren't compared either way)
        assert!(!additions_only(&package_diff(&before, &pkg(&format!("// note\n{base}")))));
        // an export removed, a signature changed, a member added: not additive
        for now in [
            "export interface Opts { trim?: boolean }\nexport function split(s: string): string[] { return []; }\n",
            "export function join(a: string[], sep: string): string { return a.join(sep); }\nexport interface Opts { trim?: boolean }\nexport function split(s: string): string[] { return []; }\n",
            "export function join(a: string[], sep?: string): string { return a.join(sep); }\nexport interface Opts { trim?: boolean; upper?: boolean }\nexport function split(s: string): string[] { return []; }\n",
        ] {
            let d = package_diff(&before, &pkg(now));
            assert!(!d.is_empty() && !additions_only(&d), "{now}: {d:#?}");
        }
        // an entry point added, an export added in a subpath's entry: additions; a breaking addition isn't
        let entry = ApiChange { name: "./v2".into(), kind: "entry".into(), change: "added".into(), before: None, after: None, verdict: FEATURE.into(), reason: None, probe: false };
        let sub = ApiChange { name: "./v2:split".into(), kind: "function".into(), ..entry.clone() };
        assert!(additions_only(&[entry.clone(), sub.clone()]));
        assert!(!additions_only(&[ApiChange { name: "./v2:Opts.upper".into(), kind: "property".into(), ..entry.clone() }]));
        assert!(!additions_only(&[ApiChange { verdict: BREAKING.into(), ..sub }]));
    }

    /// the packages code reads as a whole module - their module object's type grows with an export added
    #[test]
    fn finds_modules_read_whole() {
        let names = ["@acme/utils", "@acme/ui"];
        let ns = |text: &str| namespace_imports(text, &names);
        assert!(ns("import { join } from '@acme/utils';\nimport type { Props } from \"@acme/ui/button\";\n").is_empty());
        assert_eq!(ns("import * as utils from '@acme/utils';\n"), vec!["@acme/utils"]);
        assert_eq!(ns("export * as ui from \"@acme/ui\";\n"), vec!["@acme/ui"]);
        assert_eq!(ns("export type U = typeof import('@acme/utils/strings');\n"), vec!["@acme/utils"]);
        assert_eq!(ns("const u = require(`@acme/utils`);\n"), vec!["@acme/utils"]);
        // a re-export of everything adds names to the dependent's API, never changes the type of one it had
        assert!(ns("export * from '@acme/utils';\n").is_empty());
        // another package with the name as a prefix isn't it
        assert!(ns("import * as x from '@acme/utils-extra';\n").is_empty());
        // through a workspace package the code imports
        let root = std::env::temp_dir().join(format!("bitx-api-whole-{}", uuid::Uuid::new_v4().simple()));
        let write = |rel: &str, src: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        };
        write("utils/index.ts", "export const a = 1;\n");
        write("ui/index.ts", "import * as utils from '@acme/utils';\nexport const all = utils;\n");
        write("card/index.ts", "import { all } from '@acme/ui';\nexport const card = all;\n");
        write("badge/index.ts", "import { a } from '@acme/utils';\nexport const badge = a;\n");
        let packages = WorkspacePackages { dirs: vec![("@acme/utils".into(), root.join("utils")), ("@acme/ui".into(), root.join("ui")), ("@acme/card".into(), root.join("card")), ("@acme/badge".into(), root.join("badge"))], ..Default::default() };
        let mut memo = ImportsMemo::default();
        assert!(reads_a_module_whole(&packages, &root.join("card"), &mut memo), "the card reaches the ui, which reads utils whole");
        assert!(!reads_a_module_whole(&packages, &root.join("badge"), &mut memo));
        std::fs::remove_dir_all(&root).ok();
    }
}

/// One change to a component's API between two versions.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ApiChange {
    /// the export, or `Export.member` for a class's or interface's member
    pub name: String,
    pub kind: String,
    /// added, removed or changed
    pub change: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// what it means for consumers: breaking, feature, compatible, or review (a type change syntax can't judge)
    pub verdict: String,
    /// why, in a consumer's terms: "required parameter `sep` added"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// an export whose type is left to inference, unchanged as written: for TypeScript to compare (`inferred_probes`),
    /// gone again once it has (`settle_probes`)
    #[serde(skip)]
    pub probe: bool,
}

pub const BREAKING: &str = "breaking";
pub const FEATURE: &str = "feature";
pub const COMPATIBLE: &str = "compatible";
pub const REVIEW: &str = "review";
/// a change to internal API (`@internal`, an internal entry point, an `_`-prefixed export): listed, never breaking
pub const INTERNAL: &str = "internal";
/// the reason's prefix for a change to internal API
pub const INTERNAL_LABEL: &str = "internal API";

/// Worst first: one breaking change makes the release breaking.
pub fn verdict_rank(v: &str) -> u8 {
    match v {
        BREAKING => 3,
        REVIEW => 2,
        FEATURE => 1,
        _ => 0,
    }
}

/// The semver bump a set of changes calls for: major (breaking), minor (feature), else patch. A change to
/// review counts as `review` - the caller decides between major and minor.
pub fn bump(changes: &[ApiChange]) -> &'static str {
    match changes.iter().map(|c| verdict_rank(&c.verdict)).max().unwrap_or(0) {
        3 => "major",
        2 => "review",
        1 => "minor",
        _ => "patch",
    }
}

/// A parameter as a caller sees it: its name, whether it can be left out, and its type (whitespace-free).
#[derive(Debug, PartialEq)]
struct Param {
    name: String,
    optional: bool,
    rest: bool,
    ty: String,
}

/// The top-level pieces of `s` split at `sep`, skipping nested brackets and `=>`'s `>`.
fn split_top(s: &str, sep: char) -> Vec<String> {
    let (mut out, mut cur, mut depth, mut prev) = (Vec::new(), String::new(), 0i32, ' ');
    for c in s.chars() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '>' if prev != '=' && prev != '-' => depth -= 1,
            _ => {}
        }
        if c == sep && depth == 0 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
        prev = c;
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// The index of the bracket closing the one opening at `open` in `s` (`=>`'s `>` isn't one).
fn closing(s: &str, open: usize) -> Option<usize> {
    let (mut depth, mut prev) = (0i32, ' ');
    for (i, c) in s[open..].char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '>' if prev != '=' && prev != '-' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(open + i);
        }
        prev = c;
    }
    None
}

/// Where `s` has `pat` at its top level (outside brackets and quotes).
fn top_level(s: &str, pat: &str) -> Option<usize> {
    let (mut depth, mut prev, mut quote) = (0i32, ' ', None::<char>);
    for (i, c) in s.char_indices() {
        if let Some(q) = quote {
            if c == q && prev != '\\' {
                quote = None;
            }
            prev = c;
            continue;
        }
        if depth == 0 && s[i..].starts_with(pat) {
            return Some(i);
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '>' if prev != '=' && prev != '-' => depth -= 1,
            _ => {}
        }
        prev = c;
    }
    None
}

/// A type written canonically, for comparing: a union's or an intersection's members sorted (`'a' | 'b'` and
/// `'b' | 'a'` are one type), at every depth, whitespace normalized. Never shown - only compared.
fn canon_type(s: &str) -> String {
    let s = s.trim();
    if let Some(i) = top_level(s, "=>") {
        return format!("{} => {}", canon_groups(&s[..i]), canon_type(&s[i + 2..]));
    }
    for sep in ['|', '&'] {
        let parts: Vec<String> = split_top(s, sep).iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
        if parts.len() > 1 {
            let mut parts: Vec<String> = parts.iter().map(|p| canon_type(p)).collect();
            parts.sort();
            parts.dedup();
            return parts.join(&format!(" {sep} "));
        }
    }
    canon_groups(s)
}

/// `s` with what's inside its brackets canonical (`canon_type` for each element: a parameter's type, a property's,
/// a type argument).
fn canon_groups(s: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    let b = s.as_bytes();
    while i < s.len() {
        let c = b[i] as char;
        if matches!(c, '(' | '[' | '{' | '<') {
            if let Some(close) = closing(s, i) {
                let inner = &s[i + 1..close];
                let elements: Vec<String> = split_top(inner, ';')
                    .iter()
                    .map(|part| {
                        split_top(part, ',')
                            .iter()
                            .map(|el| match top_level(el, ":") {
                                Some(at) => format!("{}: {}", canon_groups(el[..at].trim()), canon_type(&el[at + 1..])),
                                None => canon_type(el),
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .collect();
                out.push(c);
                out.push_str(&elements.join("; "));
                out.push(s[close..].chars().next().unwrap_or(' '));
                i = close + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    one_line(&out)
}

/// A signature written canonically, line by line (an overloaded function's are one per line): what comes after its
/// name - a type alias's `=`, a property's or a function's return `:` - as a canonical type, its brackets' contents too.
fn canon_sig(sig: &str) -> String {
    // one declaration per overload (a declaration's own text may span lines)
    let joined = one_line(sig);
    let mut pieces = Vec::new();
    let mut rest = joined.as_str();
    while let Some(at) = rest.char_indices().nth(1).and_then(|(skip, _)| top_level(&rest[skip..], " function ").map(|i| i + skip)) {
        pieces.push(&rest[..at]);
        rest = &rest[at..];
    }
    pieces.push(rest);
    pieces
        .into_iter()
        .map(|l| {
            let l = one_line(l);
            let at = [top_level(&l, " = "), top_level(&l, ":")].into_iter().flatten().min();
            match at {
                Some(at) if l[at..].starts_with(" = ") => format!("{} = {}", canon_groups(&l[..at]), canon_type(&l[at + 3..])),
                Some(at) => format!("{}: {}", canon_groups(&l[..at]), canon_type(&l[at + 1..])),
                None => canon_groups(&l),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A callable signature's type parameters, parameters and return type: `f<T>(a: A, b?: B): R`,
/// `const f: (a: A) => R`, `constructor(a: A)`. `None` when it isn't one.
fn callable(sig: &str) -> Option<(String, Vec<Param>, String)> {
    let s = one_line(sig);
    // the parameter list: the first `(` outside type parameters
    let (mut depth, mut prev, mut open) = (0i32, ' ', None);
    for (i, c) in s.char_indices() {
        match c {
            '<' => depth += 1,
            '>' if prev != '=' && prev != '-' => depth -= 1,
            '(' if depth == 0 => {
                open = Some(i);
                break;
            }
            _ => {}
        }
        prev = c;
    }
    let open = open?;
    let (mut depth, mut prev, mut close) = (0i32, ' ', None);
    for (i, c) in s[open..].char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 && c == ')' {
                    close = Some(open + i);
                    break;
                }
            }
            '>' if prev != '=' && prev != '-' => depth -= 1,
            _ => {}
        }
        prev = c;
    }
    let close = close?;
    let head = &s[..open];
    let generics = head.find('<').map(|i| tight(&head[i..])).unwrap_or_default();
    let ret = s[close + 1..].trim().trim_end_matches(';').trim();
    let ret = ret.strip_prefix("=>").or_else(|| ret.strip_prefix("->")).or_else(|| ret.strip_prefix(':')).unwrap_or(ret).trim();
    // (a union's members in any order are one type)
    let ret = crate::api_rust::short_paths(&if ret.is_empty() { String::new() } else { canon_type(ret) }.replace(' ', ""));
    let params = split_top(&s[open + 1..close], ',')
        .iter()
        .map(|p| {
            let p = param_text(p);
            let rest = p.starts_with("...");
            let p = p.trim_start_matches("...");
            let (name, ty) = match split_top(p, ':').as_slice() {
                [n] => (n.trim().to_string(), String::new()),
                [n, t @ ..] => (n.trim().to_string(), canon_type(&t.join(":")).replace(' ', "")),
                [] => (String::new(), String::new()),
            };
            // `n = 2` stripped to `n?` by the extractor; a default left in still means optional
            // (a Rust path written shorter or longer - `std::string::String`, `String` - is the same type)
            let ty = crate::api_rust::short_paths(&ty);
            // (only a top-level `=`: `{ a, b = 1 }` is a required parameter with a default inside)
            let assign = top_level_assign(&name);
            let optional = name.ends_with('?') || assign.is_some();
            // (Rust: `mut x: T` binds `x`)
            let name = name[..assign.unwrap_or(name.len())].trim().trim_end_matches('?').trim_start_matches("mut ").to_string();
            Param { name, optional, rest, ty }
        })
        .collect();
    Some((generics, params, ret))
}

/// Where `s` assigns at its top level (`opts = {}`), outside brackets and quotes; not `=>`, `==`, `<=`, `!=`.
fn top_level_assign(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let (mut depth, mut quote) = (0i32, None::<u8>);
    for (i, &c) in b.iter().enumerate() {
        if let Some(q) = quote {
            if c == q && (i == 0 || b[i - 1] != b'\\') {
                quote = None;
            }
            continue;
        }
        match c {
            b'\'' | b'"' | b'`' => quote = Some(c),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'=' if depth == 0 => {
                let prev = if i > 0 { b[i - 1] } else { b' ' };
                let next = b.get(i + 1).copied().unwrap_or(b' ');
                if !matches!(prev, b'=' | b'!' | b'<' | b'>') && !matches!(next, b'>' | b'=') {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `s` split at `sep` outside brackets and quotes (a default value's text: `'a, b'`, `{ x: 1 }`).
fn split_code(s: &str, sep: char) -> Vec<String> {
    let (mut out, mut cur, mut depth, mut quote, mut prev) = (Vec::new(), String::new(), 0i32, None::<char>, ' ');
    for c in s.chars() {
        if let Some(q) = quote {
            if c == q && prev != '\\' {
                quote = None;
            }
        } else {
            match c {
                '\'' | '"' | '`' => quote = Some(c),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            }
            if c == sep && depth == 0 {
                out.push(std::mem::take(&mut cur));
                prev = c;
                continue;
            }
        }
        cur.push(c);
        prev = c;
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// The bindings of a destructuring parameter (`{ a, b = 'x', c: { d = 1 }, ...rest }`) with their default
/// values (whitespace-free): `[("a", None), ("b", Some("'x'")), ("c.d", Some("1"))]`. Empty when `pat` isn't one.
fn pattern_defaults(pat: &str, prefix: &str, out: &mut Vec<(String, Option<String>)>) {
    let pat = pat.trim();
    let object = pat.starts_with('{') && pat.ends_with('}');
    if !object && !(pat.starts_with('[') && pat.ends_with(']')) {
        return;
    }
    for (i, el) in split_code(&pat[1..pat.len() - 1], ',').iter().enumerate() {
        let el = el.trim();
        if el.is_empty() || el.starts_with("...") {
            continue;
        }
        let (left, default) = match top_level_assign(el) {
            Some(at) => (el[..at].trim(), Some(el[at + 1..].split_whitespace().collect::<String>())),
            None => (el, None),
        };
        // `key: binding` (renamed or nested) in an object; the binding itself in an array
        let (key, binding) = match (object, split_code(left, ':').as_slice()) {
            (true, [k, b, ..]) => (k.trim().to_string(), b.trim().to_string()),
            _ if object => (left.to_string(), left.to_string()),
            _ => (if left.starts_with('{') || left.starts_with('[') { i.to_string() } else { left.to_string() }, left.to_string()),
        };
        let name = format!("{prefix}{key}");
        if binding.starts_with('{') || binding.starts_with('[') {
            pattern_defaults(&binding, &format!("{name}."), out);
        }
        out.push((name, default));
    }
}

/// How a destructuring parameter's defaults changed, binding by binding: a default removed, added or changed is
/// behaviour to review - the parameter's type and whether it can be left out are the same.
fn default_changes(before: &str, after: &str) -> Vec<String> {
    let (mut old, mut new) = (Vec::new(), Vec::new());
    pattern_defaults(before, "", &mut old);
    pattern_defaults(after, "", &mut new);
    let mut out = Vec::new();
    for (name, n) in &new {
        let Some((_, o)) = old.iter().find(|(o, _)| o == name) else { continue };
        match (o, n) {
            (Some(_), None) => out.push(format!("default value removed for `{name}`")),
            (None, Some(_)) => out.push(format!("default value added for `{name}`")),
            (Some(o), Some(n)) if o != n => out.push(format!("default value changed for `{name}`")),
            _ => {}
        }
    }
    out
}

/// How many arguments a call to `sig` must pass (its parameters before the first optional or rest one); None when
/// it isn't a callable signature
pub fn required_params(sig: &str) -> Option<usize> {
    let (_, params, _) = callable(sig)?;
    // (TypeScript's `this:` parameter isn't an argument)
    Some(params.iter().filter(|p| p.name != "this").take_while(|p| !p.optional && !p.rest).count())
}

/// The fewest arguments a call must pass to be broken by a callable's change in the parameters it already had: a
/// parameter removed, one inserted before another, a callback's arity cut, a parameter's type changed - each reaches
/// only the calls passing that position, so an optional one's (`any(params?)` → `any()`) only calls passing at least
/// that many arguments; a required one's every call (0). (A parameter made required or added breaks the calls passing
/// too few: `required_params` - the caller combines both.) A callback parameter whose function type changed but not
/// its arity (`() => Inner` → `() => T`) isn't counted: a renamed type parameter, review at most. TypeScript's `this:`
/// parameter isn't an argument. None when nothing it had changed, or for an overloaded or unreadable signature.
pub fn args_breaking_from(before: &str, after: &str) -> Option<usize> {
    if before.trim().contains('\n') || after.trim().contains('\n') {
        return None;
    }
    // (a const typed by its overloads: none of them alone says which calls break)
    if [before, after].iter().any(|s| const_call_signatures(s).is_some_and(|sigs| sigs.len() > 1)) {
        return None;
    }
    let (og, op, _) = callable(before)?;
    let (ng, np, _) = callable(after)?;
    let (op, np): (Vec<Param>, Vec<Param>) = (op.into_iter().filter(|p| p.name != "this").collect(), np.into_iter().filter(|p| p.name != "this").collect());
    let in_old = |n: &str| !n.is_empty() && op.iter().any(|o| o.name == n);
    let in_new = |n: &str| !n.is_empty() && np.iter().any(|p| p.name == n);
    let from = |j: usize| if op[j].optional || op[j].rest { j + 1 } else { 0 };
    let function_type = |t: &str| t.starts_with('(') && t.contains("=>");
    // (a parameter typed by one of the signature's own type parameters - `innerType: T` - takes what it's inferred
    // from: a type parameter renamed or introduced there isn't counted)
    let generic_names = |sig: &str| type_generics(sig).unwrap_or_default().into_iter().map(|(n, _)| n).collect::<Vec<_>>();
    let (old_generics, new_generics) = (generic_names(before), generic_names(after));
    let mut found: Vec<usize> = Vec::new();
    for (i, n) in np.iter().enumerate() {
        let o = op.iter().position(|o| !n.name.is_empty() && o.name == n.name).or_else(|| op.get(i).filter(|o| !in_new(&o.name)).map(|_| i));
        match o {
            Some(j) => {
                let (ot, nt) = (unwrap_parens(&op[j].ty), unwrap_parens(&n.ty));
                if callback_arity_change(&op[j].ty, &n.ty).is_some() {
                    found.push(from(j));
                } else if (ot != nt && !(function_type(&ot) && function_type(&nt) && callable(&ot).map(|c| c.1.len()) == callable(&nt).map(|c| c.1.len())) && !new_generics.contains(&nt) && !old_generics.contains(&ot) && !widens(&ot, &nt)) || op[j].rest != n.rest {
                    // (its type changed: the calls passing it may no longer fit; written out where it was inferred
                    // isn't a change)
                    if !ot.is_empty() {
                        found.push(from(j));
                    }
                }
            }
            // (an optional one inserted before one it had: the calls passing that one now pass it here; a required
            // one inserted is the calls passing too few - `required_params` - as the old signature shown may be one
            // of several overloads: zod 3's `record(valueType)` and `record(keyType, valueType)`)
            None if op.get(i).is_some() && (n.optional || n.rest) => found.push(from(i)),
            None => {}
        }
    }
    let rest_at_end = np.last().is_some_and(|p| p.rest);
    for (j, o) in op.iter().enumerate() {
        let renamed = np.get(j).is_some_and(|n| !in_old(&n.name)) && !in_new(&o.name);
        if !in_new(&o.name) && !renamed && !rest_at_end {
            found.push(from(j));
        }
    }
    if og != ng && one_line(before).split('(').next().is_some_and(|h| h.starts_with("fn ") || h.contains(" fn ")) {
        // (a Rust call naming the type parameters: every call may)
        found.push(0);
    }
    found.into_iter().min()
}

/// Whether `sig` reads as a callable signature (a function's, a method's, an arrow's)
pub fn callable_sig(sig: &str) -> bool {
    callable(sig).is_some()
}

/// Whether a parameter's type `new` takes every value `old` did, as written: `any`/`unknown`, or a union with each
/// of the old one's members (`string` → `string | number`). A call passing it still compiles.
fn widens(old: &str, new: &str) -> bool {
    if old == new || matches!(new, "any" | "unknown") {
        return true;
    }
    let parts = |t: &str| split_top(t, '|').into_iter().map(|p| unwrap_parens(p.trim())).filter(|p| !p.is_empty()).collect::<Vec<_>>();
    let (o, n) = (parts(old), parts(new));
    !o.is_empty() && n.len() > o.len() && o.iter().all(|p| n.contains(p))
}

/// The fewest arguments a call passes to reach a parameter a breaking reason names (TypeScript's `parameter \`cb\`:
/// … no longer accepted`, `parameter 2: …` for a destructured one): its position plus one when it was optional, else
/// every call (0); the least of them when it names several. None when the reason names none of the callable's
/// parameters (its return, a type parameter, the whole type).
pub fn args_reaching_named(before: &str, after: &str, reason: &str) -> Option<usize> {
    let (_, op, _) = callable(before)?;
    let np = callable(after).map(|c| c.1).unwrap_or_default();
    let (op, np): (Vec<Param>, Vec<Param>) = (op.into_iter().filter(|p| p.name != "this").collect(), np.into_iter().filter(|p| p.name != "this").collect());
    let mut found: Vec<usize> = Vec::new();
    for part in reason.split("; ") {
        // (`type parameter \`T\``: not an argument)
        let Some(rest) = part.strip_prefix("parameter ") else { continue };
        let at = if let Some(named) = rest.strip_prefix('`') {
            let name = named.split('`').next().unwrap_or("");
            np.iter().position(|p| p.name == name).or_else(|| op.iter().position(|p| p.name == name))
        } else {
            rest.split(|c: char| !c.is_ascii_digit()).next().and_then(|d| d.parse::<usize>().ok()).and_then(|n| n.checked_sub(1))
        };
        if let Some(j) = at {
            found.push(match op.get(j) {
                Some(o) if o.optional || o.rest => j + 1,
                _ => 0,
            });
        }
    }
    found.into_iter().min()
}

/// A callable's change from a caller's side: what breaks a call that compiled before, what only adds.
fn callable_verdict(before: &str, after: &str) -> Option<(&'static str, String)> {
    let (og, op, or) = callable(before)?;
    let (ng, np, nr) = callable(after)?;
    let mut found: Vec<(&'static str, String)> = Vec::new();
    let name = |p: &Param| if p.name.is_empty() { "a parameter".to_string() } else { format!("`{}`", p.name) };
    let in_old = |n: &str| !n.is_empty() && op.iter().any(|o| o.name == n);
    let in_new = |n: &str| !n.is_empty() && np.iter().any(|p| p.name == n);
    // the same parameter in both: by name, else renamed in place (neither name is in the other version)
    let compare = |o: &Param, n: &Param, found: &mut Vec<(&'static str, String)>| {
        // optional → required breaks the calls that left it out, whatever the type does
        // (`attempts = 3` → `attempts: number`)
        let now_required = o.optional && !n.optional && !n.rest;
        if now_required {
            found.push((BREAKING, format!("parameter {} is now required", name(n))));
        }
        if o.ty.is_empty() && !n.ty.is_empty() && o.rest == n.rest {
            found.push((REVIEW, format!("parameter {} type now written out (was inferred): likely the same", name(n))));
        } else if let Some(reason) = callback_arity_change(&o.ty, &n.ty) {
            found.push((BREAKING, format!("parameter {}: {reason}", name(n))));
        } else if unwrap_parens(&o.ty) != unwrap_parens(&n.ty) || o.rest != n.rest {
            found.push((REVIEW, format!("parameter {} type changed", name(n))));
        } else if !o.optional && n.optional {
            found.push((FEATURE, format!("parameter {} is now optional", name(n))));
        }
        for reason in default_changes(&o.name, &n.name) {
            found.push((REVIEW, reason));
        }
    };
    for (i, n) in np.iter().enumerate() {
        if let Some(o) = op.iter().find(|o| !n.name.is_empty() && o.name == n.name) {
            compare(o, n, &mut found);
        } else if let Some(o) = op.get(i).filter(|o| !in_new(&o.name)) {
            compare(o, n, &mut found);
        } else if let Some(o) = op.get(i) {
            // before a parameter that was already there: every call passing it now passes it here instead
            found.push((BREAKING, format!("{}parameter {} inserted before {}", if n.optional || n.rest { "" } else { "required " }, name(n), name(o))));
        } else if n.optional || n.rest {
            found.push((FEATURE, format!("optional parameter {} added", name(n))));
        } else {
            found.push((BREAKING, format!("required parameter {} added", name(n))));
        }
    }
    let rest_at_end = np.last().is_some_and(|p| p.rest);
    for (j, o) in op.iter().enumerate() {
        let renamed = np.get(j).is_some_and(|n| !in_old(&n.name)) && !in_new(&o.name);
        if in_new(&o.name) || renamed {
            continue;
        }
        if rest_at_end {
            found.push((REVIEW, format!("parameter {} folded into a rest parameter", name(o))));
        } else {
            found.push((BREAKING, format!("parameter {} removed", name(o))));
        }
    }
    let was_async = before.contains("async ");
    if or.is_empty() && !nr.is_empty() && !was_async && (nr.starts_with("Promise<") || after.contains("async ")) {
        // sync → async: the result is a Promise now (`f()` → `f(): Promise<T>`), so code using it must await it
        found.push((REVIEW, format!("now returns {}: was it async before? code using the result must await it", one_line(&nr))));
    } else if !was_async && after.contains("async ") && !nr.is_empty() && or == nr {
        found.push((REVIEW, "now async: code using the result must await it".into()));
    } else if or.is_empty() && !nr.is_empty() {
        found.push((REVIEW, "return type now written out (was inferred): likely the same".into()));
    } else if unwrap_parens(&or) != unwrap_parens(&nr) {
        found.push((REVIEW, "return type changed".into()));
    }
    if og != ng {
        let rust = one_line(before).split('(').next().is_some_and(|h| h.starts_with("fn ") || h.contains(" fn "));
        let types = |ps: &[Param]| ps.iter().map(|p| p.ty.clone()).collect::<Vec<_>>().join(",");
        found.extend(fn_generics_changes(&og, &ng, &types(&op), &types(&np), &nr, rust));
    }
    if found.is_empty() {
        return Some((COMPATIBLE, "parameter names only".into()));
    }
    let worst = found.iter().map(|(v, _)| verdict_rank(v)).max().unwrap_or(0);
    let reasons: Vec<String> = found.iter().filter(|(v, _)| verdict_rank(v) == worst).map(|(_, r)| r.clone()).collect();
    Some((found.iter().find(|(v, _)| verdict_rank(v) == worst).unwrap().0, reasons.join("; ")))
}

/// A function-typed parameter (a callback the caller passes) whose calls changed arity: in TypeScript, called with
/// fewer arguments than before rejects every callback using the ones gone (`(value, obj, type) => …` →
/// `(params) => …`); a Rust closure (`impl Fn(A, B)`, `Box<dyn FnMut(A)>`) must take exactly what it's called with,
/// so any change breaks them. None when it isn't a callback or the arity is the same.
fn callback_arity_change(old: &str, new: &str) -> Option<String> {
    let (o, n) = (unwrap_parens(old), unwrap_parens(new));
    let rust_fn = |t: &str| ["Fn(", "FnMut(", "FnOnce(", "fn("].iter().find_map(|k| t.find(k).map(|i| t[i..].to_string()));
    let (o_fn, n_fn, rust) = match (rust_fn(&o), rust_fn(&n)) {
        (Some(a), Some(b)) => (a, b, true),
        _ if o.starts_with('(') && n.starts_with('(') && o.contains("=>") && n.contains("=>") => (o.clone(), n.clone(), false),
        _ => return None,
    };
    let (_, op, _) = callable(&o_fn)?;
    let (_, np, _) = callable(&n_fn)?;
    let (was, now) = (op.len(), np.len());
    let plural = |k: usize| if k == 1 { "argument" } else { "arguments" };
    match () {
        _ if rust && was != now => Some(format!("the closure is now called with {now} {}, was {was}: closures written for it stop compiling", plural(now))),
        _ if !rust && now < was && !op.iter().any(|p| p.rest) => Some(format!("the callback is now called with {now} {}, was {was}: callbacks using the others stop compiling", plural(now))),
        _ => None,
    }
}

/// How a function's type parameters changed for its calls (`og`/`ng` as written, `<T: Bound>`). In Rust a call
/// either lets every type parameter be inferred or names them all (`f::<T>(…)`), so: one removed that the arguments
/// didn't determine was named by every call, and one added that neither the arguments nor the result determine must
/// be named by every call - both break them. In TypeScript a call naming the type arguments (`f<A>(…)`) may leave out
/// the ones with a default: one added with a default is a feature; the rest (an inferred one defaults to `unknown`) is
/// to review.
fn fn_generics_changes(og: &str, ng: &str, old_params: &str, new_params: &str, new_ret: &str, rust: bool) -> Vec<(&'static str, String)> {
    let params = |g: &str| type_generics(&format!("f{g}")).unwrap_or_default().into_iter().filter(|(n, _)| !n.starts_with('\'') && !n.is_empty()).collect::<Vec<_>>();
    let (old, new) = (params(og), params(ng));
    let named = |ps: &[(String, bool)], n: &str| ps.iter().any(|(p, _)| p == n);
    let uses = |s: &str, w: &str| replace_word(s, w, "\u{0}") != s;
    // how a call names the type arguments, in the function's language
    let call = if rust { "`f::<…>(…)`" } else { "`f<…>(…)`" };
    let mut out: Vec<(&'static str, String)> = Vec::new();
    if old.len() == new.len() {
        return vec![(REVIEW, "type parameters changed".into())];
    }
    for (o, _) in old.iter().filter(|(o, _)| !named(&new, o)) {
        if rust && !uses(old_params, o) {
            out.push((BREAKING, format!("type parameter `{o}` removed: the arguments didn't determine it, so every call named it ({call})")));
        } else {
            out.push((REVIEW, format!("type parameter `{o}` removed: calls naming the type arguments ({call}) stop compiling")));
        }
    }
    for (n, default) in new.iter().filter(|(n, _)| !named(&old, n)) {
        if rust && !uses(new_params, n) && !uses(new_ret, n) {
            out.push((BREAKING, format!("type parameter `{n}` added that the arguments don't determine: every call must name it ({call})")));
        } else if !rust && *default {
            out.push((FEATURE, format!("type parameter `{n}` added, with a default: calls naming the type arguments ({call}) still compile")));
        } else {
            out.push((REVIEW, format!("type parameter `{n}` added: calls naming the type arguments ({call}) must name it too")));
        }
    }
    if out.is_empty() {
        out.push((REVIEW, "type parameters changed".into()));
    }
    out
}

/// How an exhaustive enum variant's fields changed: `A { x: T }` / `A(T, U)` - fields added, removed or reordered (a
/// tuple variant's arity) break building and matching it; only a type changed is to review.
fn variant_verdict(before: &str, after: &str) -> (&'static str, Option<String>) {
    let fields = |sig: &str| -> Option<(bool, Vec<(String, String)>)> {
        let s = one_line(sig);
        let (open, close, named) = match (s.find('{'), s.find('(')) {
            (Some(b), p) if p.is_none_or(|p| b < p) => (b, s.rfind('}')?, true),
            (_, Some(p)) => (p, s.rfind(')')?, false),
            _ => return Some((true, Vec::new())),
        };
        let inner = &s[open + 1..close];
        let parts: Vec<(String, String)> = split_top(inner, ',')
            .into_iter()
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty())
            .enumerate()
            .map(|(i, f)| if named { let (n, t) = f.split_once(':').unwrap_or((&f, "")); (n.trim().trim_start_matches("pub ").to_string(), t.trim().to_string()) } else { (i.to_string(), f) })
            .collect();
        Some((named, parts))
    };
    let (Some((_, old)), Some((_, new))) = (fields(before), fields(after)) else { return (REVIEW, Some("variant's fields changed".into())) };
    let added: Vec<&str> = new.iter().filter(|(n, _)| !old.iter().any(|(o, _)| o == n)).map(|(n, _)| n.as_str()).collect();
    let removed: Vec<&str> = old.iter().filter(|(o, _)| !new.iter().any(|(n, _)| n == o)).map(|(o, _)| o.as_str()).collect();
    if !added.is_empty() || !removed.is_empty() {
        let mut parts = Vec::new();
        if !added.is_empty() {
            parts.push(format!("field{} {} added", if added.len() == 1 { "" } else { "s" }, added.iter().map(|f| format!("`{f}`")).collect::<Vec<_>>().join(", ")));
        }
        if !removed.is_empty() {
            parts.push(format!("field{} {} removed", if removed.len() == 1 { "" } else { "s" }, removed.iter().map(|f| format!("`{f}`")).collect::<Vec<_>>().join(", ")));
        }
        return (BREAKING, Some(format!("{}: building it or matching it without `..` elsewhere no longer compiles", parts.join(", "))));
    }
    (REVIEW, Some("variant's field types changed".into()))
}

/// The generic parameters of a type's declaration (`struct ZipFile<'a, R: Read>`, `interface Box<T = string>`):
/// (name, has a default), lifetimes as `'a`.
fn type_generics(sig: &str) -> Option<Vec<(String, bool)>> {
    let s = one_line(sig);
    // (a head this can't walk: the first `<` before a body, parameters or `=`, as it was read before)
    let open = match own_generics_open(&s) {
        Ok(open) => open?,
        Err(()) => {
            let head_end = s.find(['{', '(', '=']).unwrap_or(s.len());
            s[..head_end].find('<')?
        }
    };
    generics_at(&s, open)
}

/// Where a declaration's own `<…>` opens in `s` (one line): Ok(None) when it has none, Err when the head can't be
/// walked. The declaration's words (modifiers, the keyword, its name - a raw `r#name` too), attributes (`#[…]`, their
/// strings' brackets not counted), `pub(…)`, an ABI string (`extern "C"`) and a generator's `*` are walked; its `<…>`
/// is only right after a word: a `<` past `extends`/`implements`/`where`, a `:` (a Rust supertrait, a const's type) or
/// a `(`/`{`/`=` isn't its own (`interface ZodNumber extends _ZodNumber<core.$ZodNumberInternals<number>>` has none,
/// `core` isn't one).
fn own_generics_open(s: &str) -> Result<Option<usize>, ()> {
    // the bracket closing the one at `open`, past quoted strings (`#[doc = "a > b"]`); `<`/`>` aren't counted
    let close_quoted = |open: usize| -> Option<usize> {
        let (mut depth, mut quote, mut prev) = (0i32, None::<char>, ' ');
        for (i, c) in s[open..].char_indices() {
            if let Some(q) = quote {
                if c == q && prev != '\\' {
                    quote = None;
                }
                prev = if prev == '\\' && c == '\\' { ' ' } else { c };
                continue;
            }
            match c {
                // (a Rust `'` is a lifetime or a char: only `"` opens a string)
                '"' => quote = Some(c),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(open + i);
                    }
                }
                _ => {}
            }
            prev = c;
        }
        None
    };
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut i = 0;
    loop {
        i += s[i..].len() - s[i..].trim_start().len();
        let rest = &s[i..];
        if rest.is_empty() {
            return Ok(None);
        }
        if rest.starts_with("#[") {
            i = close_quoted(i + 1).ok_or(())? + 1;
            continue;
        }
        if rest.starts_with("pub(") {
            i = close_quoted(i + 3).ok_or(())? + 1;
            continue;
        }
        // an ABI (`extern "C" fn`), a generator's `*` (`function* gen<T>`)
        if rest.starts_with('"') {
            i += 1 + rest[1..].find('"').ok_or(())? + 1;
            continue;
        }
        if rest.starts_with('*') {
            i += 1;
            continue;
        }
        let mut start = i + usize::from(rest.starts_with('@'));
        // (a raw identifier: `r#type`)
        if s[start..].starts_with("r#") && s[start + 2..].starts_with(ident) {
            start += 2;
        }
        let word_len = s[start..].find(|c: char| !ident(c)).unwrap_or(s.len() - start);
        if word_len == 0 {
            return match rest.chars().next() {
                Some('(' | '{' | '=' | ':' | ';' | ',') => Ok(None),
                _ => Err(()),
            };
        }
        if matches!(&s[start..start + word_len], "extends" | "implements" | "where") {
            return Ok(None);
        }
        i = start + word_len;
        i += s[i..].len() - s[i..].trim_start().len();
        match s[i..].chars().next() {
            Some('<') => return Ok(Some(i)),
            Some(c) if ident(c) || c == '@' || c == '#' || c == '*' || c == '"' => continue,
            None | Some('(' | '{' | '=' | ':' | ';' | ',' | '[' | '?' | '!' | ')' | '.') => return Ok(None),
            _ => return Err(()),
        }
    }
}

/// The type parameters in the `<…>` opening at `open` in `s` (`type_generics`).
fn generics_at(s: &str, open: usize) -> Option<Vec<(String, bool)>> {
    let mut depth = 0;
    let mut close = None;
    let mut prev = ' ';
    for (i, c) in s[open..].char_indices() {
        match c {
            '<' => depth += 1,
            '>' if prev != '=' && prev != '-' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + i);
                    break;
                }
            }
            _ => {}
        }
        prev = c;
    }
    let inner = &s[open + 1..close?];
    Some(
        split_top(inner, ',')
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .map(|p| {
                // (a modifier isn't the name: `const T`, variance's `in T` / `out T`)
                let mut p = p.as_str();
                while let Some(rest) = ["const ", "in ", "out "].iter().find_map(|m| p.strip_prefix(m)) {
                    p = rest.trim_start();
                }
                let p = p.to_string();
                let name: String = p.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '\'').collect();
                (name, split_top(&p, '=').len() > 1)
            })
            .collect(),
    )
}

/// How many type parameters a type's declaration takes (`interface Box<T, U = string>` → 2; none written → 0). None
/// when its head can't be read: never a count lower than it may take.
pub fn type_param_count(sig: &str) -> Option<usize> {
    let s = one_line(sig);
    match own_generics_open(&s) {
        Ok(None) => Some(0),
        Ok(Some(open)) => generics_at(&s, open).map(|g| g.iter().filter(|(n, _)| !n.starts_with('\'')).count()),
        Err(()) => None,
    }
}

/// How a type's generic parameters changed for code naming it, matched by position (a parameter renamed - `T` to
/// `TInstance` - is the same one): a type or const parameter added without a default, one removed, or a default
/// taken away breaks it; one added with a default, or a default given, is compatible; lifetimes added or removed are
/// to review. None when they didn't change.
fn generics_verdict(before: &str, after: &str) -> Option<(&'static str, String)> {
    let old = type_generics(before).unwrap_or_default();
    let new = type_generics(after).unwrap_or_default();
    if old == new {
        return None;
    }
    let lifetime = |n: &String| n.starts_with('\'');
    let (old_lt, old_ty): (Vec<&(String, bool)>, Vec<&(String, bool)>) = old.iter().partition(|(n, _)| lifetime(n));
    let (new_lt, new_ty): (Vec<&(String, bool)>, Vec<&(String, bool)>) = new.iter().partition(|(n, _)| lifetime(n));
    let mut found: Vec<(&'static str, String)> = Vec::new();
    for (i, (n, default)) in new_ty.iter().enumerate() {
        match old_ty.get(i) {
            // the same position: renamed or not, the same parameter to its users
            Some((_, old_default)) => {
                if *old_default && !*default {
                    found.push((BREAKING, format!("type parameter `{n}` lost its default: every use naming the type must pass it")));
                } else if !*old_default && *default {
                    found.push((FEATURE, format!("type parameter `{n}` got a default")));
                }
            }
            None if *default => found.push((FEATURE, format!("type parameter `{n}` added, with a default"))),
            None => found.push((BREAKING, format!("type parameter `{n}` added without a default: every use naming the type must pass it"))),
        }
    }
    // (fewer of them: the one gone by name when the others kept theirs - `<V, K, D = any>` → `<V, D = any>` lost `K`)
    let gone: Vec<&String> = old_ty.iter().map(|(n, _)| n).filter(|n| !new_ty.iter().any(|(m, _)| m == *n)).collect();
    let by_name = old_ty.len() > new_ty.len() && gone.len() == old_ty.len() - new_ty.len();
    if by_name {
        found.retain(|(_, r)| !r.starts_with("type parameter `"));
        for (n, default) in &new_ty {
            match old_ty.iter().find(|(o, _)| o == n) {
                Some((_, true)) if !*default => found.push((BREAKING, format!("type parameter `{n}` lost its default: every use naming the type must pass it"))),
                Some((_, false)) if *default => found.push((FEATURE, format!("type parameter `{n}` got a default"))),
                _ => {}
            }
        }
        for o in gone {
            found.push((BREAKING, format!("type parameter `{o}` removed")));
        }
    } else {
        for (o, _) in old_ty.iter().skip(new_ty.len()) {
            found.push((BREAKING, format!("type parameter `{o}` removed")));
        }
    }
    if old_lt.len() != new_lt.len() {
        found.push((REVIEW, format!("lifetime parameters {}", if new_lt.len() > old_lt.len() { "added" } else { "removed" })));
    }
    if found.is_empty() {
        return Some((COMPATIBLE, "type parameters renamed".into()));
    }
    let worst = found.iter().map(|(v, _)| verdict_rank(v)).max().unwrap_or(0);
    let reasons: Vec<String> = found.iter().filter(|(v, _)| verdict_rank(v) == worst).map(|(_, r)| r.clone()).collect();
    Some((found.iter().find(|(v, _)| verdict_rank(v) == worst).unwrap().0, reasons.join("; ")))
}

/// A type without parentheses around all of it: `(A | B)` and `A | B` are one type (a function type's own
/// parameter list, `(a: A) => B`, isn't around all of it).
fn unwrap_parens(t: &str) -> String {
    let mut t = one_line(t).trim().to_string();
    while t.starts_with('(') && t.ends_with(')') {
        // the opening parenthesis must close at the very end
        let mut depth = 0;
        let mut closes_at_end = true;
        for (i, c) in t.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 && i != t.len() - 1 {
                        closes_at_end = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !closes_at_end {
            break;
        }
        t = t[1..t.len() - 1].trim().to_string();
    }
    t
}

/// Both sides' items with the newer side's in-crate type aliases followed: an alias item takes its target's kind and
/// members (its own line stays, so becoming an alias is still a change), and every signature on both sides has the
/// alias's name written as its target's (when the alias passes its parameters through as they are).
fn through_aliases(old: &[ApiItem], new: &[ApiItem]) -> (Vec<ApiItem>, Vec<ApiItem>) {
    // alias leaf name → target leaf name, for `type A<…> = B<…>` whose B is a struct, enum or trait of the crate
    let leaf = |n: &str| n.rsplit("::").next().unwrap_or(n).to_string();
    let rust_type = |k: &str| matches!(k, "struct" | "enum" | "trait" | "union");
    let mut aliases: Vec<(String, String, &ApiItem)> = Vec::new();
    for i in new.iter().filter(|i| i.kind == "type") {
        let line = one_line(&i.summary);
        let Some((head, target)) = line.split_once(" = ") else { continue };
        let target = target.trim().trim_end_matches(';');
        let (tname, targs) = target.split_once('<').map(|(n, a)| (n.trim(), Some(a.trim_end_matches('>')))).unwrap_or((target, None));
        let hargs = head.split_once('<').map(|(_, a)| a.trim_end_matches('>'));
        // (only an alias passing its parameters through as they are: `A<T> = B<T>`)
        let names = |a: Option<&str>| a.map(|a| split_top(a, ',').iter().map(|p| p.trim().split([':', '=']).next().unwrap_or("").trim().to_string()).collect::<Vec<_>>()).unwrap_or_default();
        if names(hargs) != names(targs) {
            continue;
        }
        let tleaf = leaf(tname);
        if let Some(t) = new.iter().find(|x| leaf(&x.name) == tleaf && rust_type(&x.kind)) {
            aliases.push((leaf(&i.name), tleaf, t));
        }
    }
    if aliases.is_empty() {
        return (old.to_vec(), new.to_vec());
    }
    let rewrite = |sig: &str| -> String {
        let mut out = sig.to_string();
        for (a, t, _) in &aliases {
            out = replace_word(&out, a, t);
        }
        out
    };
    let map = |items: &[ApiItem], follow: bool| -> Vec<ApiItem> {
        items
            .iter()
            .map(|i| {
                let mut i = i.clone();
                if follow && i.kind == "type" {
                    if let Some((_, _, t)) = aliases.iter().find(|(a, _, _)| *a == leaf(&i.name)) {
                        i.kind = t.kind.clone();
                        i.members = t.members.clone();
                        return i;
                    }
                }
                for m in i.members.iter_mut() {
                    m.signature = rewrite(&m.signature);
                    // (an impl's key names its trait's arguments: `impl Offset<<Located<I> as Stream>…>`)
                    m.name = rewrite(&m.name);
                }
                if i.kind != "type" {
                    i.signature = rewrite(&i.signature);
                }
                i
            })
            .collect()
    };
    (map(old, false), map(new, true))
}

/// `s` with the whole word `from` written as `to`.
fn replace_word(s: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(from) {
        let before_ok = !rest[..i].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_');
        let after_ok = !rest[i + from.len()..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_');
        out.push_str(&rest[..i]);
        out.push_str(if before_ok && after_ok { to } else { from });
        rest = &rest[i + from.len()..];
    }
    out.push_str(rest);
    out
}

/// A variable signature whose type is only what set it: `const x = make(…)`, `let y = new X(…)`, `const z = 1` - no
/// `: T` before the ` = `.
fn inferred_from_init(sig: &str) -> bool {
    let sig = one_line(sig);
    let Some((head, _)) = sig.split_once(" = ") else { return false };
    let name = head.trim().trim_start_matches("const ").trim_start_matches("let ").trim_start_matches("var ");
    !name.contains(':') && !name.contains('(')
}

/// A property signature's optional mark: `name?: T`, `readonly name?: T`.
fn property_optional(sig: &str) -> bool {
    split_top(&one_line(sig), ':').first().is_some_and(|n| n.trim_end().ends_with('?'))
}

/// What a change means for consumers. `parent` is the kind of the class or interface a member is in.
fn classify(c: &mut ApiChange, parent: Option<&str>) {
    let callable_kind = matches!(c.kind.as_str(), "function" | "method" | "constructor" | "variable" | "overload" | "required");
    let (verdict, reason): (&str, Option<String>) = match c.change.as_str() {
        // (Rust) an auto trait's impl (Send, Sync…) written out no more: the compiler implements it whenever the
        // fields allow, so it's to review, not a removal
        "removed" if c.kind == "impl" && ["impl Send", "impl Sync", "impl Unpin", "impl UnwindSafe", "impl RefUnwindSafe"].iter().any(|t| c.name.rsplit('.').next() == Some(*t)) => {
            (REVIEW, Some("auto trait: still implemented when the type's fields are (check they are)".into()))
        }
        "removed" => (BREAKING, Some(format!("{} removed", match (parent, c.kind.as_str()) {
            (_, "overload") => "overload",
            (None, _) => "export",
            (_, k @ ("getter" | "setter" | "method" | "property" | "constructor" | "field" | "variant")) => k,
            (_, "impl") => "trait implementation",
            (_, "required") => "trait item",
            _ => "member",
        }))),
        // Rust: what code elsewhere wrote against the old shape that no longer compiles
        "added" if c.kind == "field" => (BREAKING, Some("public field added: struct literals and patterns elsewhere must name it".into())),
        "added" if c.kind == "variant" => (BREAKING, Some("variant added: exhaustive matches elsewhere must handle it".into())),
        "added" if c.kind == "required" => (BREAKING, Some("required trait item added: implementors must add it".into())),
        "added" if matches!(parent, Some("interface") | Some("type")) && c.kind == "property" && !property_optional(c.after.as_deref().unwrap_or("")) => {
            (REVIEW, Some("required property added: code that creates this type must now set it".into()))
        }
        // a name a macro call is handed (Rust): what it generates can't be read, so it's never reported as added
        "added" if c.kind == "generated" => (COMPATIBLE, Some("generated by a macro: not compared".into())),
        "added" => (FEATURE, None),
        // the same declaration, its paths written differently (`std::io::Result<T>`, `io::Result<T>`)
        "changed" if crate::api_rust::short_paths(&one_line(c.before.as_deref().unwrap_or(""))) == crate::api_rust::short_paths(&one_line(c.after.as_deref().unwrap_or(""))) => {
            (COMPATIBLE, Some("same declaration, its paths written differently".into()))
        }
        // (Rust) a type that became an alias of another (`enum LocalResult<T>` → `type LocalResult<T> =
        // MappedLocalTime<T>`): what it had comes with the target, but an enum's variants can't be imported through an
        // alias - `use LocalResult::*` stops compiling
        "changed" if c.after.as_deref().is_some_and(|a| one_line(a).starts_with("type ") && a.contains(" = ")) && c.before.as_deref().is_some_and(|b| { let b = one_line(b); b.contains("enum ") || b.contains("struct ") }) => {
            let target = c.after.as_deref().and_then(|a| a.split_once(" = ")).map(|(_, t)| one_line(t).trim_end_matches(';').to_string()).unwrap_or_default();
            if one_line(c.before.as_deref().unwrap_or("")).contains("enum ") {
                (BREAKING, Some(format!("now an alias of `{target}`: its variants can't be imported through it (`use {}::*` stops compiling)", c.name.rsplit("::").next().unwrap_or(&c.name))))
            } else {
                (REVIEW, Some(format!("now an alias of `{target}`: what it had comes with it")))
            }
        }
        // (Rust) a trait item every implementor writes (no default) with another signature: each implementation must
        // change to match (async-graphql 7.0.2: `async fn check` → `fn check(…) -> impl Future…` broke every guard)
        "changed" if c.kind == "required" && c.before.is_some() && c.after.is_some() && !callable_verdict(c.before.as_deref().unwrap_or(""), c.after.as_deref().unwrap_or("")).is_some_and(|(v, _)| v == COMPATIBLE) => {
            (BREAKING, Some("required trait item's signature changed: every implementation must change to match".into()))
        }
        // a type now generated by a macro call (Rust): it's still there, its shape can't be read
        "changed" if c.after.as_deref().is_some_and(|a| a.contains("!(… ")) => {
            (REVIEW, Some(format!("now generated by the macro `{}`: not compared (its expansion can't be read here)", c.after.as_deref().unwrap_or("").split("!(").next().unwrap_or("").trim())))
        }
        // a const whose type was inferred from what set it (`const x = make(…)`, `= new X(…)`, `= 1`) now written out:
        // the call's `(…)` isn't a parameter list, so it isn't compared as one
        _ if c.kind == "variable" && inferred_from_init(c.before.as_deref().unwrap_or("")) && !inferred_from_init(c.after.as_deref().unwrap_or("")) => {
            (REVIEW, Some("type now written out (was inferred): likely the same".into()))
        }
        _ => {
            let (before, after) = (c.before.as_deref().unwrap_or(""), c.after.as_deref().unwrap_or(""));
            match callable_kind.then(|| callable_verdict(before, after)).flatten() {
                Some((v, r)) => (v, Some(r)),
                None if c.kind == "property" => {
                    let (o, n) = (property_optional(before), property_optional(after));
                    let inferred = !before.contains(':') && after.contains(':');
                    (REVIEW, Some(match (o, n) {
                        _ if inferred && o == n => "type now written out (was inferred): likely the same".into(),
                        (true, false) => "property is now required".into(),
                        (false, true) => "property is now optional: readers may get undefined".into(),
                        _ => "property type changed".into(),
                    }))
                }
                // (Rust) a struct whose fields were all public gets a private one: struct literals and full patterns
                // elsewhere no longer compile
                None if c.kind == "struct" && before.contains("struct ") && after.contains("struct ") && after.contains(" { .. }") && !before.contains(" { .. }") && !before.contains("#[non_exhaustive]") => {
                    (BREAKING, Some("private field added: code elsewhere can no longer build it with a struct literal or match all its fields".into()))
                }
                None if c.kind == "struct" && before.contains("struct ") && after.contains("struct ") && before.contains(" { .. }") && !after.contains(" { .. }") && generics_verdict(before, after).is_none() => {
                    (FEATURE, Some("every field now public: code elsewhere can build it with a struct literal".into()))
                }
                // a type's generic parameters: one added without a default breaks every use naming the type
                // (`ZipFile<'a>` → `ZipFile<'a, R: Read>`: `ZipFile<'a>` no longer compiles), one removed too
                None if matches!(c.kind.as_str(), "struct" | "enum" | "trait" | "union" | "class" | "interface" | "type") && generics_verdict(before, after).is_some() => {
                    let (v, r) = generics_verdict(before, after).unwrap();
                    (v, Some(r))
                }
                None if c.kind == "member" => (REVIEW, Some("value changed".into())),
                None if c.kind == "field" => (REVIEW, Some("field type changed".into())),
                // (Rust) an exhaustive enum's variant: a field added or removed breaks building it and matching it
                // without `..` elsewhere; a field's type changed is to review
                None if c.kind == "variant" => variant_verdict(before, after),
                // `const v = value` → `const v: string`
                None if c.kind == "variable" && before.contains(" = ") && !before.contains(": ") && after.contains(": ") => {
                    (REVIEW, Some("type now written out (was inferred): likely the same".into()))
                }
                None => (REVIEW, Some("signature changed".into())),
            }
        }
    };
    c.verdict = verdict.to_string();
    c.reason = reason;
}

/// An overload removed while the function keeps others: a call that used it may resolve to another, or may not -
/// review, not breaking. A method's or constructor's stays breaking, marked maybe still there for code elsewhere.
/// Run over a diff's changes after `classify`.
fn soften_overload_removals(out: &mut [ApiChange], new: &[ApiItem], overload_reduced: &HashSet<usize>) {
    for c in out.iter_mut().filter(|c| c.kind == "overload" && c.change == "removed") {
        if new.iter().any(|i| i.name == c.name && i.kind == "function") {
            c.verdict = REVIEW.to_string();
            c.reason = Some("overload removed: calls that used it may resolve to another overload".into());
        }
    }
    // a method's or constructor's overload (zod 4's `refine`: two signatures → one), the member - static or not -
    // keeping a public signature of its kind (`diff` marks them): the calls of the one removed break, so it stays
    // breaking for the bump; where code elsewhere calls it, it's reviewed - a call may resolve to the one kept
    for (i, c) in out.iter_mut().enumerate() {
        if overload_reduced.contains(&i) && c.change == "removed" && c.verdict == BREAKING {
            c.reason = Some(format!("{}{MAY_STILL_BE_THERE}calls that used this overload may resolve to another one", c.reason.clone().unwrap_or_else(|| "overload removed".into())));
        }
    }
}

/// What changed from `old` to `new`: exports added, removed or with another signature, and for classes and
/// interfaces, their public members (internal `_` members aren't API).
pub fn diff(old: &[ApiItem], new: &[ApiItem]) -> Vec<ApiChange> {
    let mut out = Vec::new();
    let change = |name: String, kind: &str, change: &str, before: Option<String>, after: Option<String>| ApiChange { name, kind: kind.to_string(), change: change.to_string(), before, after, verdict: String::new(), reason: None, probe: false };
    // the kind of the class or interface each member change is in
    let parents: HashMap<&str, &str> = old.iter().chain(new.iter()).map(|i| (i.name.as_str(), i.kind.as_str())).collect();
    // `@internal` (TSDoc, `stripInternal`): not consumer API - its changes are listed as internal, never breaking
    // (and, like a member's, an export whose name starts with `_` - `_INTERNAL_x`)
    let internal = |i: &ApiItem| i.release.as_deref() == Some("internal") || i.name.starts_with('_');
    // the exports internal wherever they are (an export now marked @internal is a change to public API)
    let internal_names: HashSet<&str> = {
        let public: HashSet<&str> = old.iter().chain(new.iter()).filter(|i| !internal(i)).map(|i| i.name.as_str()).collect();
        old.iter().chain(new.iter()).filter(|i| internal(i) && !public.contains(i.name.as_str())).map(|i| i.name.as_str()).collect()
    };
    // signatures written canonically, each once: an inherited member is in every class that extends its base
    let canon_cache: std::cell::RefCell<HashMap<String, std::rc::Rc<str>>> = Default::default();
    let canon = |sig: &str| -> std::rc::Rc<str> {
        if let Some(c) = canon_cache.borrow().get(sig) {
            return c.clone();
        }
        let c: std::rc::Rc<str> = canon_sig(sig).into();
        canon_cache.borrow_mut().insert(sig.to_string(), c.clone());
        c
    };
    let old_by_name: HashMap<&str, &ApiItem> = old.iter().rev().map(|o| (o.name.as_str(), o)).collect();
    // the changes to members internal by convention only (`Owner._def`): labelled internal at the end
    let mut conventional_internal: HashSet<String> = HashSet::new();
    // (by their place in `out`) a method's or constructor's signature removed while the same member - static or not
    // - keeps at least one public signature of its own kind: an overload reduction; and the removals of static members
    let mut overload_reduced: HashSet<usize> = HashSet::new();
    let mut static_removed: HashSet<usize> = HashSet::new();
    for n in new {
        match old_by_name.get(n.name.as_str()).copied() {
            _ if internal(n) && !internal_names.contains(n.name.as_str()) => {
                if let Some(o) = old.iter().find(|o| o.name == n.name && !internal(o)) {
                    out.push(change(n.name.clone(), &n.kind, "changed", Some(o.summary.clone()), Some(format!("@internal {}", n.summary))));
                }
            }
            None => out.push(change(n.name.clone(), &n.kind, "added", None, Some(n.summary.clone()))),
            // a const (or function) that gained an interface of its name: its value is compared as the interface's
            // const, below - the interface is a type the name didn't have, nothing to compare its members with
            Some(o) if matches!(o.kind.as_str(), "variable" | "function") && n.kind == "interface" && n.merged_const.as_deref().is_some_and(|c| c.kind == o.kind) => {}
            Some(o) if !n.members.is_empty() || !o.members.is_empty() => {
                // a class's or interface's own line (extends, type parameters) is API; an enum's or an overloaded
                // function's summary only lists its members
                let summary_is_members = n.kind == o.kind && ((n.kind == "enum" && n.summary.contains('{')) || n.kind == "function");
                if !summary_is_members && canon(&o.summary) != canon(&n.summary) {
                    out.push(change(n.name.clone(), &n.kind, "changed", Some(o.summary.clone()), Some(n.summary.clone())));
                }
                // (a function's overloads are its own, whatever name they were read under - its local one, the
                // name it's exported as: `export { create as createProxy }`)
                let key = |m: &ApiMember| if m.kind == "overload" { String::new() } else { format!("{}{}", if m.is_static { "static " } else { "" }, m.name) };
                let public = |ms: &[ApiMember]| ms.iter().filter(|m| !m.internal).cloned().collect::<Vec<_>>();
                // a function without overloads is one signature: going to two overloads adds one
                let overloads = |i: &ApiItem| if i.kind == "function" && i.members.is_empty() { vec![ApiMember { name: i.name.clone(), kind: "overload".into(), signature: one_line(&i.summary), is_static: false, internal: false, ..Default::default() }] } else { i.members.clone() };
                let (mut om, mut nm) = (public(&overloads(o)), public(&overloads(n)));
                // a base read on one side but not the other (an installed package found for the workspace, not for
                // a version extracted elsewhere): what it brings is unknown on the side that couldn't read it - its
                // inherited members are neither added nor removed, only own members and shared ones compared
                // (a base read on both sides brings members labelled with it to both: one whose label the other
                // side has no member from wasn't read there)
                let known = |m: &ApiMember, other: &[ApiMember]| other.iter().any(|x| key(x) == key(m) || (x.from.is_some() && x.from == m.from));
                let (om0, nm0) = (om.clone(), nm.clone());
                if !o.unresolved_bases.is_empty() {
                    nm.retain(|m| m.from.is_none() || known(m, &om0));
                }
                if !n.unresolved_bases.is_empty() {
                    om.retain(|m| m.from.is_none() || known(m, &nm0));
                }
                // a property internal by convention only (`_def`: not `@internal`), on both sides or removed: listed
                // as internal API - never breaking, never in the bump - so code reading it elsewhere can be told its
                // type changed (zod's `_def`)
                let conventional = |m: &ApiMember| m.internal && m.name.starts_with('_') && m.release.is_none() && matches!(m.kind.as_str(), "property" | "getter") && !m.is_static;
                let mut conventional_seen: HashSet<&str> = HashSet::new();
                for b in o.members.iter().filter(|m| conventional(m)) {
                    // (once a name: a member two bases bring is listed once)
                    if !conventional_seen.insert(b.name.as_str()) {
                        continue;
                    }
                    if n.unresolved_bases.is_empty() || b.from.is_none() {
                        let a = n.members.iter().find(|m| conventional(m) && m.name == b.name);
                        match a {
                            Some(a) if canon(&a.signature) != canon(&b.signature) => {
                                out.push(change(format!("{}.{}", n.name, a.name), &a.kind, "changed", Some(b.signature.clone()), Some(a.signature.clone())));
                                conventional_internal.insert(format!("{}.{}", n.name, a.name));
                            }
                            None if !n.members.iter().any(|m| m.name == b.name) && n.unresolved_bases.is_empty() => {
                                out.push(change(format!("{}.{}", n.name, b.name), &b.kind, "removed", Some(b.signature.clone()), None));
                                conventional_internal.insert(format!("{}.{}", n.name, b.name));
                            }
                            _ => {}
                        }
                    }
                }
                // members by name, new order first; a name can hold several signatures (overloads)
                let mut keys: Vec<String> = Vec::new();
                let (mut by_key_old, mut by_key_new): (HashMap<String, Vec<&ApiMember>>, HashMap<String, Vec<&ApiMember>>) = Default::default();
                for m in nm.iter() {
                    by_key_new.entry(key(m)).or_default().push(m);
                }
                for m in om.iter() {
                    by_key_old.entry(key(m)).or_default().push(m);
                }
                let mut seen = HashSet::new();
                for m in nm.iter().chain(om.iter()) {
                    if seen.insert(key(m)) {
                        keys.push(key(m));
                    }
                }
                for k in keys {
                    let mut before: Vec<&ApiMember> = by_key_old.remove(&k).unwrap_or_default();
                    let mut after: Vec<&ApiMember> = by_key_new.remove(&k).unwrap_or_default();
                    // (the signatures of each kind this key had, and has: an overload reduction keeps one)
                    let of_kind = |ms: &[&ApiMember], kind: &str| ms.iter().filter(|m| m.kind == kind).count();
                    let counts: Vec<(String, usize, usize)> = before.iter().map(|b| (b.kind.clone(), of_kind(&before, &b.kind), of_kind(&after, &b.kind))).collect();
                    // an overload's change names its function; a member's, `Export.member`
                    let name = |m: &ApiMember| if m.kind == "overload" { n.name.clone() } else { format!("{}.{}", n.name, m.name) };
                    // the same signature in both pairs off; the rest pair in order (a changed signature), and what's
                    // left over was added or removed
                    before.retain(|b| match after.iter().position(|a| canon(&a.signature) == canon(&b.signature)) {
                        Some(i) => {
                            after.remove(i);
                            false
                        }
                        None => true,
                    });
                    // callables pair with the one taking the same parameters (by name, then by count), then whatever is
                    // left on both sides pairs in order (one method whose parameters changed, a property turned accessors)
                    let params = |m: &ApiMember| callable(&m.signature).map(|(_, ps, _)| ps.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
                    let mut pairs: Vec<(&ApiMember, &ApiMember)> = Vec::new();
                    for pass in 0..3 {
                        let mut i = 0;
                        while i < before.len() {
                            let b = before[i];
                            let fits = |a: &ApiMember| match (params(b), params(a)) {
                                _ if pass == 2 => true,
                                (Some(x), Some(y)) => (pass == 0 && x == y) || (pass == 1 && x.len() == y.len()),
                                _ => false,
                            };
                            match after.iter().position(|a| fits(a)) {
                                Some(j) => {
                                    pairs.push((b, after.remove(j)));
                                    before.remove(i);
                                }
                                None => i += 1,
                            }
                        }
                    }
                    for (b, a) in pairs {
                        out.push(change(name(a), &a.kind, "changed", Some(b.signature.clone()), Some(a.signature.clone())));
                    }
                    for a in &after {
                        out.push(change(name(a), &a.kind, "added", None, Some(a.signature.clone())));
                    }
                    for b in &before {
                        if matches!(b.kind.as_str(), "method" | "constructor") && counts.iter().any(|(k, was, now)| *k == b.kind && *was >= 2 && *now >= 1) {
                            overload_reduced.insert(out.len());
                        }
                        if b.is_static {
                            static_removed.insert(out.len());
                        }
                        out.push(change(name(b), &b.kind, "removed", Some(b.signature.clone()), None));
                    }
                }
            }
            // an interface removed while the const of its name stays (no members on either side): the interface -
            // a type code names - is removed; the const is compared as itself, below
            Some(o) if o.kind == "interface" && matches!(n.kind.as_str(), "variable" | "function") && o.merged_const.as_deref().is_some_and(|c| c.kind == n.kind) => {
                out.push(change(n.name.clone(), &o.kind, "removed", Some(o.summary.clone()), None));
            }
            Some(o) => {
                if canon_sig(&o.signature) != canon_sig(&n.signature) || o.kind != n.kind {
                    out.push(change(n.name.clone(), &n.kind, "changed", Some(o.summary.clone()), Some(n.summary.clone())));
                }
            }
        }
    }
    // the const merged with an interface of its name (or the export itself, when it was or became only that const):
    // compared as an export of its own - its signature, its keys, the const removed while the interface stays. (A
    // class is its own value: a class on either side is compared through its members, `soften_value_side_removals`.)
    let mut const_changes: Vec<ApiChange> = Vec::new();
    // (the removals of an interface's const keys a class of its name has no static for: by their place in `out`,
    // marked maybe still there after `classify` when the class has a base that couldn't be read)
    let mut key_maybe_inherited: HashSet<usize> = HashSet::new();
    // (a function merged with an interface is its value too: `function X()` and `interface X`)
    let as_const = |i: &ApiItem| -> Option<ApiItem> { if matches!(i.kind.as_str(), "variable" | "function") { Some(i.clone()) } else { i.merged_const.as_deref().cloned() } };
    for n in new {
        let Some(o) = old_by_name.get(n.name.as_str()).copied() else { continue };
        // an interface and a const that became a class: the class is the value now - each key of the const's needs a
        // static of the class's (`Schema.create()` still compiles), else it's removed
        if o.kind == "interface" && n.kind == "class" && !internal(n) {
            for (key, kind, sig) in o.merged_const.as_deref().map(value_keys).unwrap_or_default() {
                if !n.members.iter().any(|m| m.is_static && m.name == key) {
                    static_removed.insert(out.len());
                    if !n.unresolved_bases.is_empty() {
                        key_maybe_inherited.insert(out.len());
                    }
                    out.push(change(format!("{}.{key}", n.name), &kind, "removed", Some(sig), None));
                }
            }
        }
        // (only where an interface is: a const merges with an interface - a const that became a function is the
        // export's own change)
        if o.kind == "class" || n.kind == "class" || !(o.kind == "interface" || n.kind == "interface") {
            continue;
        }
        let (oc, nc) = (as_const(o), as_const(n));
        // (the const's own internal-ness, not the interface's: a public const beside an `@internal` interface is
        // compared - and labelled internal by the comparison when it's internal itself)
        if internal(n) && oc.as_ref().is_none_or(internal) && nc.as_ref().is_none_or(internal) {
            continue;
        }
        // (a function only one side has, as the export itself - an interface that became a function, or the other
        // way: the export's own change, compared above)
        if (oc.is_none() && n.kind == "function") || (nc.is_none() && o.kind == "function") {
            continue;
        }
        if oc.is_some() || nc.is_some() {
            const_changes.extend(diff(&oc.into_iter().collect::<Vec<_>>(), &nc.into_iter().collect::<Vec<_>>()));
        }
    }
    let new_names: HashSet<&str> = new.iter().map(|n| n.name.as_str()).collect();
    for o in old.iter().filter(|o| !new_names.contains(o.name.as_str()) && (!internal(o) || internal_names.contains(o.name.as_str()))) {
        out.push(change(o.name.clone(), &o.kind, "removed", Some(o.summary.clone()), None));
    }
    for c in &mut out {
        // `Export.member`: the member of a class or interface (an export's own name has no dot)
        let parent = c.name.split_once('.').and_then(|(p, _)| parents.get(p).copied()).filter(|_| !parents.contains_key(c.name.as_str()));
        classify(c, parent);
    }
    for i in key_maybe_inherited {
        if let Some(c) = out.get_mut(i).filter(|c| c.verdict == BREAKING) {
            c.reason = Some(format!("{}{MAY_STILL_BE_THERE}the class extends a base that couldn't be read: a static of its name may come from it", c.reason.clone().unwrap_or_default()));
        }
    }
    soften_overload_removals(&mut out, new, &overload_reduced);
    settle_call_shapes(&mut out, new);
    soften_inherited_removals(&mut out, old, new, &static_removed);
    soften_value_side_removals(&mut out, old, new, &static_removed);
    soften_reexported_removals(&mut out, new);
    classify_heritage_changes(&mut out, old, new);
    classify_type_parameters(&mut out);
    classify_interface_additions(&mut out, new);
    label_releases(&mut out, old, new);
    for c in out.iter_mut().filter(|c| internal_names.contains(c.name.split_once('.').map(|(o, _)| o).unwrap_or(&c.name)) || conventional_internal.contains(&c.name)) {
        label_internal(c);
    }
    out.extend(const_changes);
    out
}

/// A change to internal API: listed as such, never breaking (`INTERNAL`), its reason kept after the label.
fn label_internal(c: &mut ApiChange) {
    c.verdict = INTERNAL.into();
    let why = c.reason.take().filter(|r| !r.is_empty()).unwrap_or_else(|| format!("{} {}", match c.kind.as_str() { "entry" => "entry point", _ => "export" }, c.change));
    c.reason = Some(if why.starts_with(INTERNAL_LABEL) { why } else { format!("{INTERNAL_LABEL}: {why}") });
}

/// The signatures a function (`f`) or a class's or interface's method (`X.m`) has in `items`: every overload.
fn signatures_of<'a>(items: &'a [ApiItem], name: &str) -> Vec<String> {
    match name.split_once('.') {
        None => match items.iter().find(|i| i.name == name && i.kind == "function") {
            Some(i) if i.members.is_empty() => vec![one_line(&i.summary)],
            Some(i) => i.members.iter().map(|m| m.signature.clone()).collect(),
            None => Vec::new(),
        },
        Some((owner, member)) => items.iter().find(|i| i.name == owner).map(|i| i.members.iter().filter(|m| m.name == member && matches!(m.kind.as_str(), "method" | "constructor")).map(|m| m.signature.clone()).collect()).unwrap_or_default(),
    }
}

/// Whether every call `old` accepted still compiles against one of `new`'s overloads: `Some(true)` when each
/// argument count it took is taken by an overload with the same (or a wider: a union holding it, `any`, `unknown`)
/// type for each argument and the same return type; `Some(false)` when some argument count is taken by none (those
/// calls break, whatever the types); `None` when the counts fit but the types differ (TypeScript's call).
fn call_shapes_accepted(old: &str, new: &[String]) -> Option<bool> {
    let (og, op, or) = callable(old)?;
    // (a Rust function's type parameters changed: whether calls still compile turns on them - `fn_generics_changes`)
    let rust = one_line(old).split('(').next().is_some_and(|h| h.starts_with("fn ") || h.contains(" fn "));
    if rust && new.iter().any(|n| callable(n).is_some_and(|(g, _, _)| g != og)) {
        return None;
    }
    let news: Vec<(Vec<Param>, String)> = new.iter().filter_map(|n| callable(n).map(|(_, p, r)| (p, r))).collect();
    if news.is_empty() {
        return Some(false);
    }
    let required = |ps: &[Param]| ps.iter().take_while(|p| !p.optional && !p.rest).count();
    let parts = |t: &str| -> Vec<String> { split_top(t, '|').into_iter().map(|p| p.trim().to_string()).collect() };
    let covers = |n: &str, o: &str| n == o || n.is_empty() || matches!(n, "any" | "unknown") || { let np = parts(n); parts(o).iter().all(|p| np.contains(p)) };
    let elem = |t: &str| t.strip_suffix("[]").map(|e| e.trim_start_matches('(').trim_end_matches(')').to_string()).or_else(|| t.strip_prefix("Array<").and_then(|e| e.strip_suffix('>')).map(String::from)).unwrap_or_default();
    let max = if op.last().is_some_and(|p| p.rest) { op.len() + 1 } else { op.len() };
    let mut unsure = false;
    for k in required(&op)..=max {
        // the argument types of a call passing k arguments (a rest parameter's element type for those beyond)
        let arg = |i: usize| -> String { match op.get(i) { Some(p) if p.rest => elem(&p.ty), Some(p) => p.ty.clone(), None => op.last().map(|p| elem(&p.ty)).unwrap_or_default() } };
        let takes = |ps: &[Param]| required(ps) <= k && (k <= ps.len() || ps.last().is_some_and(|p| p.rest));
        let candidates: Vec<&(Vec<Param>, String)> = news.iter().filter(|(ps, _)| takes(ps)).collect();
        if candidates.is_empty() {
            return Some(false);
        }
        let fits = candidates.iter().any(|(ps, r)| {
            (*r == or || r.is_empty() && or.is_empty()) && (0..k).all(|i| {
                let n = match ps.get(i) { Some(p) if p.rest => elem(&p.ty), Some(p) => p.ty.clone(), None => ps.last().map(|p| elem(&p.ty)).unwrap_or_default() };
                covers(&n, &arg(i))
            })
        });
        unsure |= !fits;
    }
    if unsure { None } else { Some(true) }
}

/// A const's call signatures, when its declared type is a function type (`const f: (a: A) => R`) or a type literal
/// of call signatures only - overloads, as Effect's `dual` APIs declare them (`const f: { (b: B): (self: A) => R;
/// (self: A, b: B): R }`): each one as `callable` reads it. None for any other const.
pub fn const_call_signatures(summary: &str) -> Option<Vec<String>> {
    let s = one_line(summary);
    let mut rest = s.as_str();
    for m in ["export ", "declare "] {
        rest = rest.strip_prefix(m).unwrap_or(rest);
    }
    let rest = ["const ", "let ", "var "].iter().find_map(|k| rest.strip_prefix(k))?;
    let name_end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))?;
    let ty = rest[name_end..].trim_start().strip_prefix(':')?.trim().trim_end_matches(';').trim();
    if ty.starts_with('{') {
        let end = closing(ty, 0)?;
        // (an initializer after the type isn't part of it)
        let after = ty[end + 1..].trim();
        if !(after.is_empty() || after.starts_with('=') && !after.starts_with("=>")) {
            return None;
        }
        let sigs: Vec<String> = split_top(&ty[1..end], ';').into_iter().map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).collect();
        // (call signatures only: a property, a `new (…)`, an index signature make it an object, not a function)
        return (!sigs.is_empty() && sigs.iter().all(|m| (m.starts_with('(') || m.starts_with('<')) && callable(m).is_some())).then_some(sigs);
    }
    // a function type: its parameter list followed by `=>` (not a parenthesized type: `(A | B)[]`)
    let open = if ty.starts_with('<') { closing(ty, 0).map(|g| g + 1)? } else { 0 };
    if !ty[open..].starts_with('(') {
        return None;
    }
    let close = closing(ty, open)?;
    ty[close + 1..].trim_start().starts_with("=>").then(|| vec![ty.to_string()])
}

/// The verdict on a callable whose overloads changed (`old` and `new`, each a signature as `callable` reads it, one
/// side at least with several): breaking only when some old signature's calls match no new one - an overload added
/// or the overloads reordered (a dual API's data-first and data-last forms) aren't. A pair whose types differ is left
/// to TypeScript (review), which compares each old signature with every new one.
fn overload_set_verdict(old: &[String], new: &[String]) -> (&'static str, String) {
    let norm = |s: &String| one_line(s).replace(' ', "");
    let (mut o, mut n): (Vec<String>, Vec<String>) = (old.iter().map(norm).collect(), new.iter().map(norm).collect());
    o.sort();
    n.sort();
    if o == n {
        return (COMPATIBLE, "the same overloads, in another order".into());
    }
    let mut unsure = false;
    for sig in old {
        match call_shapes_accepted(sig, new) {
            Some(true) => {}
            Some(false) => {
                let shown = one_line(sig);
                let shown = if shown.chars().count() > 60 { format!("{}…", shown.chars().take(59).collect::<String>()) } else { shown };
                return (BREAKING, format!("overload removed: calls matching `{shown}` match no remaining overload"));
            }
            None => unsure = true,
        }
    }
    let overloads = if new.len() > 1 { format!("by its {} overloads", new.len()) } else { "by the new signature".into() };
    // (every old call still accepted, and the signatures differ: calls the old ones didn't take are new)
    match () {
        _ if unsure => (REVIEW, "overloads changed: each old signature's calls are for TypeScript to match against the new ones".into()),
        _ if new.len() > old.len() => (FEATURE, format!("overload added: every call it took is still accepted ({overloads})")),
        _ => (FEATURE, format!("every call it took is still accepted ({overloads})")),
    }
}

/// A signature split into overloads, or overloads merged: a breaking change, or an overload removed, whose every
/// old call is still accepted by the new overloads is compatible; an overload removed whose argument count no
/// overload takes any more breaks those calls.
fn settle_call_shapes(out: &mut [ApiChange], new: &[ApiItem]) {
    for c in out.iter_mut() {
        // a const typed by its overloads (a dual API): compared as a set, not first signature against first
        if c.kind == "variable" && c.change == "changed" {
            let sigs = |s: &Option<String>| s.as_deref().and_then(const_call_signatures);
            if let (Some(b), Some(a)) = (sigs(&c.before), sigs(&c.after)) {
                if b.len() > 1 || a.len() > 1 {
                    let (v, r) = overload_set_verdict(&b, &a);
                    c.verdict = v.into();
                    c.reason = Some(r);
                }
            }
            continue;
        }
        let removed_overload = c.change == "removed" && c.kind == "overload";
        let broken_call = c.change == "changed" && c.verdict == BREAKING && matches!(c.kind.as_str(), "overload" | "function" | "method" | "constructor");
        if !removed_overload && !broken_call {
            continue;
        }
        let sigs = signatures_of(new, &c.name);
        if sigs.is_empty() {
            continue;
        }
        let Some(before) = c.before.clone() else { continue };
        match call_shapes_accepted(&before, &sigs) {
            Some(true) => {
                c.verdict = COMPATIBLE.into();
                c.reason = Some(format!("every call it took is still accepted ({})", if sigs.len() > 1 { format!("by its {} overloads", sigs.len()) } else { "by the new signature".into() }));
            }
            Some(false) if removed_overload => {
                c.verdict = BREAKING.into();
                c.reason = Some("overload removed: calls that used it match no remaining overload".into());
            }
            _ => {}
        }
    }
}

/// An export "removed" that the package may still export through another package's `export *`: re-exported from it
/// (the installed package's types say so) is review with where it went, for TypeScript to compare the types; a
/// package whose exports can't be read here (not installed) leaves it to review too.
fn soften_reexported_removals(out: &mut [ApiChange], new: &[ApiItem]) {
    // an `export *` of a module that couldn't be read, gone: what it exported is unknown here - review, not "an
    // export removed" (its exports, when they were read, are compared one by one)
    for c in out.iter_mut().filter(|c| c.change == "removed" && c.kind == "module" && c.name.starts_with("* from ")) {
        c.verdict = REVIEW.into();
        let from = c.name.trim_start_matches("* from ");
        c.reason = Some(if c.before.as_deref().is_some_and(|b| b.starts_with("pub use")) {
            format!("a glob re-export of another crate (`pub use {from}::*`) is gone: what it brought in may be gone too")
        } else {
            format!("an `export *` whose module couldn't be read is gone: `{from}` - what it exported may be gone too")
        });
    }
    let stars: Vec<&ApiItem> = new.iter().filter(|i| i.kind == "module" && i.name.starts_with("* from ")).collect();
    for c in out.iter_mut().filter(|c| c.change == "removed" && c.verdict == BREAKING && !c.name.contains('.') && !c.name.contains(':')) {
        if let Some(star) = stars.iter().find(|s| s.members.iter().any(|m| m.name == c.name)) {
            c.verdict = REVIEW.into();
            c.reason = Some(format!("now re-exported from `{}` (export *): the same export if its type is", star.name.trim_start_matches("* from ")));
        } else if let Some(star) = stars.iter().find(|s| s.members.is_empty()) {
            c.verdict = REVIEW.into();
            let from = star.name.trim_start_matches("* from ");
            c.reason = Some(if star.signature.starts_with("pub use") {
                format!("may be re-exported through `pub use {from}::*`, another crate's (not read here)")
            } else {
                format!("may be re-exported through `export * from '{from}'`, whose exports aren't installed here")
            });
        }
    }
}

/// A class, interface or type alias that now requires more type arguments (`class S` → `class S<A, B>`, no defaults):
/// every reference written without them (`extends S`, `: S`) stops compiling. (A function's type parameters are
/// inferred at calls: not this.)
fn classify_type_parameters(out: &mut [ApiChange]) {
    // the required (default-less) type parameters of a declaration line: `class X<A, B = C> extends …` → 1
    let required = |s: &str| -> usize {
        let s = one_line(s);
        let mut rest = s.as_str();
        for kw in ["export ", "default ", "declare ", "abstract ", "#[non_exhaustive] ", "pub ", "class ", "interface ", "type ", "struct ", "enum ", "union ", "trait "] {
            rest = rest.strip_prefix(kw).unwrap_or(rest);
        }
        let name_len = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(rest.len());
        let rest = &rest[name_len..];
        if !rest.starts_with('<') {
            return 0;
        }
        let Some(close) = closing(rest, 0) else { return 0 };
        split_top(&rest[1..close], ',').iter().filter(|p| !p.trim().is_empty() && top_level_assign(p.trim()).is_none()).count()
    };
    for c in out.iter_mut().filter(|c| c.change == "changed" && matches!(c.kind.as_str(), "class" | "interface" | "type") && !c.name.contains('.')) {
        let (before, after) = (required(c.before.as_deref().unwrap_or("")), required(c.after.as_deref().unwrap_or("")));
        if after > before {
            c.verdict = BREAKING.into();
            c.reason = Some(format!("required type parameter{} added: references to `{}` without type arguments stop compiling", if after - before > 1 { "s" } else { "" }, c.name.rsplit(':').next().unwrap_or(&c.name)));
        }
    }
}

/// A class that now extends a base (`class X` → `class X extends Base`), its other declaration the same: what it
/// inherits is compared as its own members, so the line itself changes nothing for its users.
fn classify_heritage_changes(out: &mut [ApiChange], old: &[ApiItem], new: &[ApiItem]) {
    for c in out.iter_mut().filter(|c| c.change == "changed" && c.kind == "class" && !c.name.contains('.')) {
        let (Some(o), Some(n)) = (old.iter().find(|i| i.name == c.name), new.iter().find(|i| i.name == c.name)) else { continue };
        let without_extends = |s: &str| {
            let s = one_line(s);
            match (top_level(&s, " extends "), top_level(&s, " implements ")) {
                (Some(e), imp) => format!("{}{}", &s[..e], imp.map(|i| &s[i..]).unwrap_or("")),
                (None, _) => s,
            }
        };
        if extends_of(&o.summary).is_empty() && !extends_of(&n.summary).is_empty() && without_extends(&o.summary) == without_extends(&n.summary) {
            c.verdict = COMPATIBLE.into();
            c.reason = Some(format!("now extends {}: its members are compared with what it inherits", extends_of(&n.summary).join(", ")));
        }
    }
}

/// Who implements an interface (or object type) decides what a required member added to it means: only the package
/// (`implements` in its own code, never taken in from consumers) - compatible, code outside only reads it;
/// consumers (`consumer_implemented`: a plugin, callback object, adapter or options object they hand in) -
/// breaking, their implementations must add it; can't tell - review, labelled. And for an interface consumers
/// implement, a member whose callable signature changed only in what it receives still fits their
/// implementations - compatible; one whose return type changed is left for TypeScript to judge from their side.
fn classify_interface_additions(out: &mut [ApiChange], new: &[ApiItem]) {
    for c in out.iter_mut() {
        let Some((owner, member)) = c.name.split_once('.') else { continue };
        let Some(n) = new.iter().find(|i| i.name == owner && (i.kind == "interface" || (i.kind == "type" && !i.members.is_empty()))) else { continue };
        if c.change == "changed" && n.consumer_implemented && matches!(c.kind.as_str(), "method" | "property") && c.verdict != BREAKING {
            let (before, after) = (c.before.as_deref().unwrap_or(""), c.after.as_deref().unwrap_or(""));
            if let (Some((_, op, or)), Some((_, np, nr))) = (callable(before), callable(after)) {
                // what they return, as union members: all the old ones still there - their values still fit; some
                // gone and none added - they must return less
                let members = |t: &str| split_top(&canon_type(t), '|').into_iter().map(|m| m.trim().to_string()).collect::<HashSet<String>>();
                let (o, n) = (members(&or), members(&nr));
                // What they receive. A method (`run(x: X): R`) is compared both ways, as `implements` and an object
                // literal are: each parameter the same type, or one with fewer or more union members (or object
                // members, `?` aside: `{a: string}` and `{a?: string; b?: number}` relate), `y: X` and `...y: X[]`,
                // a parameter added - an implementation's parameter still relates to it. A function-typed property
                // (`run: (x: X) => R`) is compared strictly, as TypeScript does under `strictFunctionTypes`: what it
                // now receives must fit what an implementation takes - fewer union members, more object members,
                // a parameter no newly optional. A parameter of an unrelated type (`{a: string}` → `{b: number}`), or
                // a required one no longer passed: left for TypeScript to judge.
                let fields = |t: &str, plain: bool| {
                    let t = t.trim();
                    (t.starts_with('{') && t.ends_with('}')).then(|| {
                        split_top(&t[1..t.len() - 1], ';')
                            .into_iter()
                            .flat_map(|f| split_top(&f, ','))
                            .map(|f| f.trim().to_string())
                            .filter(|f| !f.is_empty())
                            .map(|f| if plain { f.replacen("?:", ":", 1) } else { f })
                            .collect::<HashSet<String>>()
                    })
                };
                let strict = c.kind == "property";
                let rest_of = |rest: &Param, one: &Param| rest.rest && !one.rest && (rest.ty == format!("{}[]", one.ty) || rest.ty == format!("Array<{}>", one.ty) || rest.ty == format!("({})[]", one.ty));
                let related = (0..op.len().max(np.len())).all(|i| match (op.get(i), np.get(i)) {
                    (Some(a), Some(b)) if strict => {
                        a.rest == b.rest && !(b.optional && !a.optional) && (a.ty == b.ty || {
                            let (x, y) = (members(&a.ty), members(&b.ty));
                            y.is_subset(&x) || matches!((fields(&a.ty, false), fields(&b.ty, false)), (Some(x), Some(y)) if x.is_subset(&y))
                        })
                    }
                    (Some(a), Some(b)) => {
                        rest_of(a, b) || rest_of(b, a) || a.rest == b.rest && {
                            let (x, y) = (members(&a.ty), members(&b.ty));
                            x.is_subset(&y) || y.is_subset(&x) || matches!((fields(&a.ty, true), fields(&b.ty, true)), (Some(x), Some(y)) if x.is_subset(&y) || y.is_subset(&x))
                        }
                    }
                    (Some(a), None) => a.optional || a.rest,
                    _ => true,
                });
                if o == n && op != np && related {
                    c.verdict = COMPATIBLE.into();
                    c.reason = Some(format!("what implementations of `{owner}` receive changed: they still compile"));
                } else if o != n && o.is_subset(&n) && related {
                    c.verdict = COMPATIBLE.into();
                    c.reason = Some(format!("what implementations of `{owner}` return still fits: the return type only got wider"));
                } else if o != n && n.is_subset(&o) {
                    c.verdict = BREAKING.into();
                    c.reason = Some(format!("breaks code that implements `{owner}`: what it returns must now be narrower"));
                }
            }
            continue;
        }
        if c.change != "added" {
            continue;
        }
        let sig = one_line(c.after.as_deref().unwrap_or(""));
        let required = match c.kind.as_str() {
            "property" => !property_optional(&sig),
            // `m?(…)`: optional
            "method" => !sig.trim_start_matches("readonly ").starts_with(&format!("{member}?")),
            _ => false,
        };
        if !required {
            continue;
        }
        let what = if c.kind == "method" { "required method" } else { "required property" };
        if n.consumer_implemented {
            c.verdict = BREAKING.into();
            c.reason = Some(format!("{what} added: breaks code that implements `{owner}` (consumers hand it to the package), which must add it"));
        } else if n.implemented {
            c.verdict = COMPATIBLE.into();
            c.reason = Some(format!("{what} added: only this package implements `{owner}` - code outside reads it"));
        } else {
            c.verdict = REVIEW.into();
            c.reason = Some(format!("{what} added: breaks code that implements `{owner}`"));
        }
    }
}

/// Changes to API marked `@beta`, `@alpha` or `@experimental` (TSDoc): reported, labelled so, at review level - such
/// API is published as subject to change, so a change to it isn't breaking for consumers.
fn label_releases(out: &mut [ApiChange], old: &[ApiItem], new: &[ApiItem]) {
    let unstable = |r: &Option<String>| matches!(r.as_deref(), Some("beta" | "alpha" | "experimental"));
    let release_of = |items: &[ApiItem], name: &str| -> Option<String> {
        let (owner, member) = name.split_once('.').map(|(o, m)| (o, Some(m))).unwrap_or((name, None));
        let i = items.iter().find(|i| i.name == owner)?;
        member.and_then(|m| i.members.iter().find(|x| x.name == m).and_then(|x| x.release.clone())).or_else(|| i.release.clone())
    };
    for c in out.iter_mut() {
        if c.after.as_deref().is_some_and(|a| a.starts_with("@internal ")) {
            c.verdict = REVIEW.into();
            c.reason = Some("now marked @internal: no longer public API".into());
            continue;
        }
        let release = release_of(old, &c.name).filter(|_| c.change != "added").or_else(|| release_of(new, &c.name));
        if unstable(&release) && c.verdict == BREAKING {
            c.verdict = REVIEW.into();
            c.reason = Some(format!("@{} API: {}", release.unwrap_or_default(), c.reason.clone().unwrap_or_default()));
        }
    }
}

/// A class's or an interface's `extends` list from its summary: `interface X<T extends Y> extends A, B<C>` → [`A`,
/// `B<C>`], `class X extends Mixin(Base) implements I` → [`Mixin(Base)`] (not a type parameter's constraint).
fn extends_of(summary: &str) -> Vec<String> {
    let at = |s: &str, word: &str| -> Option<usize> {
        let (mut depth, mut prev) = (0i32, ' ');
        for (i, c) in s.char_indices() {
            match c {
                '(' | '[' | '{' | '<' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                '>' if prev != '=' => depth -= 1,
                _ => {}
            }
            if depth == 0 && s[i..].starts_with(word) {
                return Some(i);
            }
            prev = c;
        }
        None
    };
    let Some(i) = at(summary, " extends ") else { return Vec::new() };
    let rest = &summary[i + " extends ".len()..];
    let rest = &rest[..at(rest, " implements ").unwrap_or(rest.len())];
    split_top(rest, ',').into_iter().map(|e| e.trim().to_string()).filter(|e| !e.is_empty()).collect()
}

/// Members "removed" that may well still be there, where syntax can't see them: an interface that now extends a
/// type it didn't (`extends Intl.RelativeTimeFormatOptions` brings `localeMatcher`), or one that became a type alias
/// (`type NormalizedInterval = Interval<D, D>`). Review, not breaking - the workspace's TypeScript, when it runs,
/// looks them up through the alias and the parents and settles it.
fn soften_inherited_removals(out: &mut [ApiChange], old: &[ApiItem], new: &[ApiItem], static_removed: &HashSet<usize>) {
    for (i, c) in out.iter_mut().enumerate().filter(|(_, c)| c.change == "removed" && c.verdict == BREAKING) {
        let Some((owner, member)) = c.name.split_once('.') else { continue };
        let (Some(o), Some(n)) = (old.iter().find(|i| i.name == owner), new.iter().find(|i| i.name == owner)) else { continue };
        let reason = if (o.kind == "interface" || o.kind == "type") && n.kind == "type" && n.members.is_empty() {
            Some(format!("`{owner}` is now an alias of another type: `{member}` may come with what it aliases"))
        } else if o.kind != n.kind && n.members.iter().all(|m| m.from.is_some() || m.name != member) && !matches!(n.kind.as_str(), "class" | "interface") {
            // a class exported now as a constructor-typed const (its members are its type's), or turned into a
            // function (a class component made a function component: state and lifecycle gone, JSX unaffected) -
            // TypeScript, when it runs, tells which
            Some(format!("`{owner}` is no longer declared as a{} {} (now a {}): `{member}` can't be read here", if o.kind.starts_with(['a', 'e', 'i', 'o', 'u']) { "n" } else { "" }, o.kind, n.kind))
        } else if n.extends_global_error && n.unresolved_bases.iter().any(|b| b == "Error") && ["message", "name", "stack", "cause"].contains(&member) && !static_removed.contains(&i) {
            // (an instance member only: `Error` has no static `message` - a static's signature reads like one)
            // (a global's members aren't read, but `Error`'s are known - lib.d.ts: `name: string`, `message: string`,
            // `stack?: string`, `cause?: unknown`. zod 4's `ZodError` declares no `message`: it extends `$ZodError
            // extends Error`.) Compatible only when what it declared is exactly that; else still breaking for the
            // bump (a getter's inferred type may not be `string`), its uses reviewed
            let lib = match member {
                "message" => "message: string",
                "name" => "name: string",
                "stack" => "stack?: string",
                _ => "cause?: unknown",
            };
            let declared = one_line(c.before.as_deref().unwrap_or("")).trim_start_matches("readonly ").trim_end_matches(';').replace(" ;", "");
            // (`cause` only from lib es2022 on - the target may not have it: never compatible, only marked)
            if member != "cause" && (declared == lib || (declared == format!("get {}(): {}", member, lib.split(": ").nth(1).unwrap_or("")) && !lib.contains('?'))) {
                c.verdict = COMPATIBLE.to_string();
                c.reason = Some(format!("`{owner}` extends `Error`: `{member}` comes from it, the same type"));
            } else {
                c.reason = Some(format!("{}{MAY_STILL_BE_THERE}`{owner}` extends `Error`, which has `{member}` (`{lib}`)", c.reason.clone().unwrap_or_default()));
            }
            continue;
        } else if o.kind == n.kind && matches!(n.kind.as_str(), "interface" | "class") {
            // a base it extends now whose members couldn't be read here (a mixin, another package's class that
            // isn't installed): the member may be inherited from it - TypeScript, when it runs, looks it up there
            let added: Vec<String> = n.unresolved_bases.iter().filter(|e| !o.unresolved_bases.contains(e)).cloned().collect();
            (!added.is_empty()).then(|| format!("`{owner}` now extends {}: `{member}` may come from it", added.join(", ")))
        } else {
            None
        };
        if let Some(r) = reason {
            c.verdict = REVIEW.to_string();
            c.reason = Some(r);
        }
    }
}

/// The mark in a breaking removal's reason that what was removed may still be there where syntax can't read it (a
/// const's type, a global base): breaking for the bump - it can't be shown not to break - and reviewed, not counted a
/// break, where code elsewhere uses it (`impact --repo`)
pub const MAY_STILL_BE_THERE: &str = " - may still be there: ";

/// A class that became an interface and a const of the same name (zod 4: `interface ZodType` and `const ZodType:
/// core.$constructor<ZodType>`): its constructor and static members are the const's now, and what the const's type
/// gives isn't read here. Still breaking for the bump; the reason says it may still be there (`new ZodType(…)` may
/// well compile) - unless the const's type is written out as an object type that visibly lacks it.
fn soften_value_side_removals(out: &mut [ApiChange], old: &[ApiItem], new: &[ApiItem], static_removed: &HashSet<usize>) {
    for (i, c) in out.iter_mut().enumerate().filter(|(_, c)| c.change == "removed" && c.verdict == BREAKING) {
        let Some((owner, member)) = c.name.split_once('.') else { continue };
        let (Some(o), Some(n)) = (old.iter().find(|i| i.name == owner), new.iter().find(|i| i.name == owner)) else { continue };
        let Some(value) = n.merged_const.as_deref().filter(|_| o.kind == "class" && n.kind == "interface") else { continue };
        if c.kind != "constructor" && !static_removed.contains(&i) {
            continue;
        }
        // (`const X: { new (…): X; create(): X }`: what it has is written - one it lacks is gone)
        let sig = one_line(&value.signature);
        let written = sig.split_once(':').map(|(_, t)| t.trim()).filter(|t| value.kind == "variable" && t.starts_with('{'));
        // (a function declaration isn't constructed with `new`)
        let lacks = (value.kind == "function" && c.kind == "constructor") || written.is_some_and(|t| if c.kind == "constructor" { !t.contains("new (") && !t.contains("new(") && !t.contains("new <") } else { replace_word(t, member, "\u{0}") == t }) || (!value.members.is_empty() && c.kind != "constructor" && !value.members.iter().any(|m| m.name == member));
        if lacks {
            continue;
        }
        let what = if c.kind == "constructor" { "constructor is".to_string() } else { format!("static `{member}` is") };
        c.reason = Some(format!("{}{MAY_STILL_BE_THERE}`{owner}` is now an interface and a const (`{}`): its {what} the const's type's - not read here", c.reason.clone().unwrap_or_default(), sig.trim_end_matches(';')));
    }
}

/// What changed between two versions of a package's API: the main entry's changes (as `diff`), then each other entry
/// point's - named `<subpath>:<export>` (`./v4:record`) - and entry points removed or added (`./esm`).
/// A signature whose type the source leaves to inference: a function or method without a return type
/// (`sum(a: number)`, `get v()`), a variable without one (`const LIMIT = helper(…)`) or with part of it elided
/// (`const total: () => …`). What changes behind it doesn't show in the source.
fn inferred(kind: &str, sig: &str) -> bool {
    match kind {
        "function" | "method" | "getter" => callable(sig).is_some_and(|(_, _, ret)| ret.is_empty()),
        "variable" | "property" => {
            if sig.contains('…') {
                return true;
            }
            // `const NAME: Type` is written out; `const NAME = …` isn't
            let rest = ["export ", "declare "].iter().fold(sig.trim(), |s, p| s.strip_prefix(p).unwrap_or(s));
            let rest = ["const ", "let ", "var ", "readonly ", "static "].iter().fold(rest, |s, p| s.strip_prefix(p).unwrap_or(s));
            let after_name = rest.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_' || c == '$' || c == '?' || c == '!');
            !after_name.trim_start().starts_with(':')
        }
        _ => false,
    }
}

/// The exports (and class members) of `now` whose types are left to inference and read the same as in `before`:
/// syntax can't see a change behind them, so each goes to TypeScript as a change to review (`probe`).
pub fn inferred_probes(before: &PackageApi, now: &PackageApi) -> Vec<ApiChange> {
    let mut out = Vec::new();
    if !typescript_api(now) {
        return out;
    }
    let mut entry = |prefix: &str, old: &[ApiItem], new: &[ApiItem]| {
        for n in new {
            let Some(o) = old.iter().find(|o| o.name == n.name && o.kind == n.kind) else { continue };
            // (internal API's probes are marked: what TypeScript finds there is listed as internal)
            let why = if internal_entry(prefix.trim_end_matches(':')) || n.release.as_deref() == Some("internal") || n.name.starts_with('_') { INTERNAL_PROBE_REASON } else { PROBE_REASON };
            let probe = |name: String, kind: &str, sig: &str| ApiChange { name, kind: kind.to_string(), change: "changed".into(), before: Some(sig.to_string()), after: Some(sig.to_string()), verdict: REVIEW.into(), reason: Some(why.into()), probe: true };
            if o.signature == n.signature && inferred(&n.kind, &n.signature) {
                out.push(probe(format!("{prefix}{}", n.name), &n.kind, &n.signature));
            }
            // the value merged with an interface of its name (`export const X = makeX()` and `export interface X`):
            // probed as its own kind under the shared name - TypeScript reads the value side, and its verdict comes
            // back by name and kind
            if let (Some(oc), Some(nc)) = (o.merged_const.as_deref(), n.merged_const.as_deref()) {
                if oc.kind == nc.kind && oc.signature == nc.signature && inferred(&nc.kind, &nc.signature) {
                    out.push(probe(format!("{prefix}{}", n.name), &nc.kind, &nc.signature));
                }
            }
            // (a namespace's re-exported members are probed as the exports they are, in their own module)
            for m in n.members.iter().filter(|m| !m.internal && m.kind != "constructor" && n.kind != "module" && n.kind != "namespace") {
                if o.members.iter().any(|om| om.name == m.name && om.kind == m.kind && om.signature == m.signature) && inferred(&m.kind, &m.signature) {
                    out.push(probe(format!("{prefix}{}.{}", n.name, m.name), &m.kind, &m.signature));
                }
            }
        }
    };
    entry("", &before.items, &now.items);
    for n in &now.entries {
        if let Some(b) = before.entries.iter().find(|b| b.subpath == n.subpath) {
            entry(&format!("{}:", n.subpath), &b.items, &n.items);
        }
    }
    out
}

/// The exports (and members) of `now` that read the same as in `before` but whose types name a declaration that
/// changed - directly or through another such export (`type ButtonProps = WithIcons | WithoutIcon` and
/// `Button(props: ButtonProps)` when `WithoutIcon` lost a member): their text didn't change, their type did. Each
/// goes to TypeScript as a change to review (`probe`), which compares the resolved types in the position they're
/// used in; one it finds unchanged goes (`settle_probes`).
pub fn dependent_probes(before: &PackageApi, now: &PackageApi, changes: &[ApiChange]) -> Vec<ApiChange> {
    let mut out = Vec::new();
    let mut entry = |prefix: &str, old: &[ApiItem], new: &[ApiItem]| {
        // (a change's name in this entry, else None)
        let local = |name: &str| -> Option<String> {
            if prefix.is_empty() {
                (!name.starts_with("./")).then(|| name.to_string())
            } else {
                name.strip_prefix(prefix).map(String::from)
            }
        };
        // what's listed in this entry - the changes to members internal by convention only aside (`Owner._def`): they
        // neither make their owner a change of its own nor lead anywhere - each (its local name, the side of the name
        // it's to: `change_side`)
        let listed: Vec<(String, Option<bool>)> = changes
            .iter()
            .filter(|c| !conventional_internal_change(c, old, new))
            .filter_map(|c| {
                let name = local(&c.name)?;
                let side = change_side(c, &name, old, new);
                Some((name, side))
            })
            .collect();
        // (a member's change is its owner's; an export added isn't one another export's type can name yet)
        let mut changed: Vec<String> = changes
            .iter()
            .filter(|c| !c.probe && c.kind != "entry" && (c.change != "added" || c.name.contains('.')) && !conventional_internal_change(c, old, new))
            .filter_map(|c| local(&c.name).map(|n| n.split_once('.').map(|(o, _)| o).unwrap_or(&n).to_string()))
            .collect();
        changed.sort();
        changed.dedup();
        if changed.is_empty() {
            return;
        }
        // the exports whose own declaration changed - the type side and the value side of a name apart: an interface
        // whose const changed still reads the same, and the other way round
        let kinded = |c: &ApiChange| c.kind != "entry" && (c.change != "added" || c.name.contains('.'));
        let changed_side = |value: bool| -> HashSet<String> { changes.iter().filter(|c| !c.probe && kinded(c) && !conventional_internal_change(c, old, new)).filter_map(|c| local(&c.name).filter(|n| change_side(c, n, old, new) == Some(value)).map(|n| n.split_once('.').map(|(o, _)| o).unwrap_or(&n).to_string())).collect() };
        let (changed_type, changed_value) = (changed_side(false), changed_side(true));
        // (a change either side may have is listed for both: neither probes it again)
        let touched_type: HashSet<String> = listed.iter().filter(|(_, v)| *v != Some(true)).map(|(n, _)| n.clone()).collect();
        let touched_value: HashSet<String> = listed.iter().filter(|(_, v)| *v != Some(false)).map(|(n, _)| n.clone()).collect();
        let mentions = |text: &str, names: &[(String, String)]| names.iter().find(|(n, _)| replace_word(text, n, "\u{0}") != text).map(|(n, via)| (n.clone(), via.clone()));
        // (name, the changed declaration it leads back to), grown until no other export names one of them
        let mut reached: Vec<(String, String)> = changed.iter().map(|n| (n.clone(), n.clone())).collect();
        // (each side of a name probed once: the declaration, and the value merged with it)
        let mut probed: HashSet<(String, bool)> = HashSet::new();
        let probe = |name: String, kind: &str, sig: &str, via: &str| ApiChange { name, kind: kind.to_string(), change: "changed".into(), before: Some(sig.to_string()), after: Some(sig.to_string()), verdict: REVIEW.into(), reason: Some(format!("{DEPENDENT_PROBE_PREFIX}{via}`")), probe: true };
        loop {
            let mut grew = false;
            for n in new {
                let internal = n.release.as_deref() == Some("internal") || n.name.starts_with('_');
                if internal || n.kind == "module" || n.kind == "namespace" {
                    continue;
                }
                let others: Vec<(String, String)> = reached.iter().filter(|(r, _)| *r != n.name).cloned().collect();
                // each side: the declaration itself, then the value merged with an interface of its name (`const X:
                // XConstructor` beside `interface X`), probed as its own kind under the name - as before the two were
                // read together, when the const was the export read
                let old_value = |o: &ApiItem| -> Option<ApiItem> { if matches!(o.kind.as_str(), "variable" | "function") { Some(o.clone()) } else { o.merged_const.as_deref().cloned() } };
                let sides: Vec<(bool, ApiItem, ApiItem)> = {
                    let mut v = Vec::new();
                    if let Some(o) = old.iter().find(|o| o.name == n.name && o.kind == n.kind) {
                        v.push((false, o.clone(), n.clone()));
                    }
                    if let Some(nc) = n.merged_const.as_deref() {
                        if let Some(oc) = old.iter().filter(|o| o.name == n.name).find_map(old_value).filter(|oc| oc.kind == nc.kind) {
                            v.push((true, oc, nc.clone()));
                        }
                    }
                    v
                };
                for (value, o, it) in sides {
                    let (changed_here, touched) = if value { (&changed_value, &touched_value) } else { (&changed_type, &touched_type) };
                    if probed.contains(&(n.name.clone(), value)) || changed_here.contains(&n.name) {
                        continue;
                    }
                    // (only an export that reads the same: one whose text changed is a change of its own)
                    if o.signature != it.signature {
                        continue;
                    }
                    let own_text = format!("{}\n{}", it.signature, it.summary);
                    if let Some((_, via)) = mentions(&own_text, &others) {
                        if !touched.contains(&n.name) {
                            out.push(probe(format!("{prefix}{}", n.name), &it.kind, &it.signature, &via));
                        }
                        probed.insert((n.name.clone(), value));
                        reached.push((n.name.clone(), via));
                        grew = true;
                        continue;
                    }
                    // a class's constructor naming one (`constructor(o: _Opts)`): the class compared - its constructor
                    // with its members (a constructor isn't a member TypeScript looks up by name)
                    if it.kind == "class" && !touched.contains(&n.name) {
                        let ctor = it.members.iter().filter(|m| m.kind == "constructor").find(|m| o.members.iter().any(|om| om.kind == m.kind && om.signature == m.signature) && mentions(&m.signature, &others).is_some());
                        if let Some(m) = ctor {
                            let (_, via) = mentions(&m.signature, &others).unwrap_or_default();
                            out.push(probe(format!("{prefix}{}", n.name), &it.kind, &it.signature, &via));
                            probed.insert((n.name.clone(), value));
                            reached.push((n.name.clone(), via));
                            grew = true;
                            continue;
                        }
                    }
                    // a class's or interface's own members naming one (a method taking it): each member compared
                    for m in it.members.iter().filter(|m| !m.internal && m.kind != "constructor") {
                        let full = format!("{}.{}", n.name, m.name);
                        if touched.contains(&full) || !o.members.iter().any(|om| om.name == m.name && om.kind == m.kind && om.signature == m.signature) {
                            continue;
                        }
                        if let Some((_, via)) = mentions(&m.signature, &others) {
                            out.push(probe(format!("{prefix}{full}"), &m.kind, &m.signature, &via));
                            if probed.insert((n.name.clone(), value)) {
                                reached.push((n.name.clone(), via));
                                grew = true;
                            }
                        }
                    }
                }
            }
            if !grew {
                break;
            }
        }
    };
    entry("", &before.items, &now.items);
    for n in &now.entries {
        if let Some(b) = before.entries.iter().find(|b| b.subpath == n.subpath) {
            entry(&format!("{}:", n.subpath), &b.items, &n.items);
        }
    }
    out
}

/// Whether `c` is a change to a member internal by convention only (`Owner._def`, `diff`'s internal label) of an
/// export that isn't itself internal: listed for code reading it, but no change to its owner's API.
fn conventional_internal_change(c: &ApiChange, old: &[ApiItem], new: &[ApiItem]) -> bool {
    if c.verdict != INTERNAL {
        return false;
    }
    let name = c.name.rsplit_once(':').filter(|(p, _)| p.starts_with("./")).map(|(_, n)| n).unwrap_or(&c.name);
    let Some((owner, member)) = name.split_once('.') else { return false };
    let internal = |i: &ApiItem| i.release.as_deref() == Some("internal") || i.name.starts_with('_');
    member.starts_with('_') && new.iter().chain(old.iter()).any(|i| i.name == owner) && !new.iter().chain(old.iter()).any(|i| i.name == owner && internal(i))
}

/// Which side of a name `c` (its local name `name`) is to, where an interface and the value merged with it share the
/// name (`const X` beside `interface X`, `diff`'s const changes): `Some(true)` the value - the const itself, or a key
/// of it the interface doesn't have; `Some(false)` the declaration; `None` either - a member both have (`m` on the
/// interface and a key `m` of the const) whose change can't be told apart by its text. Such a change is neither
/// side's own: both sides still lead to what they name.
fn change_side(c: &ApiChange, name: &str, old: &[ApiItem], new: &[ApiItem]) -> Option<bool> {
    let (owner, member) = match name.split_once('.') {
        Some((o, m)) => (o, Some(m)),
        None => (name, None),
    };
    fn merged<'a>(items: &'a [ApiItem], owner: &str) -> Vec<(&'a ApiItem, &'a ApiItem)> {
        items.iter().filter(|i| i.name == owner && i.kind == "interface").filter_map(|i| i.merged_const.as_deref().map(|v| (i, v))).collect()
    }
    let (old_merged, new_merged) = (merged(old, owner), merged(new, owner));
    let Some(m) = member else {
        return Some(old_merged.iter().chain(new_merged.iter()).next().is_some() && matches!(c.kind.as_str(), "variable" | "function"));
    };
    let both = || old_merged.iter().chain(new_merged.iter());
    let value_has = both().any(|(_, v)| v.members.iter().any(|vm| vm.name == m));
    if !value_has {
        return Some(false);
    }
    if !both().any(|(i, _)| i.members.iter().any(|im| im.name == m)) {
        return Some(true);
    }
    // a member both sides have: the side whose own member reads as the change's before and after (a key `m: 1` →
    // `m: 2` of the const, the interface's `m: number` the same); else - both, neither - it can't be told
    let sig_in = |members: &[ApiMember], sig: &str| members.iter().any(|x| x.name == m && x.signature == sig);
    let lacks = |members: &[ApiMember]| !members.iter().any(|x| x.name == m);
    let fits = |value: bool| -> bool {
        let olds: Vec<&[ApiMember]> = old_merged.iter().map(|(i, v)| if value { v.members.as_slice() } else { i.members.as_slice() }).collect();
        let news: Vec<&[ApiMember]> = new_merged.iter().map(|(i, v)| if value { v.members.as_slice() } else { i.members.as_slice() }).collect();
        if olds.is_empty() || news.is_empty() {
            return false;
        }
        let was = |sig: &str| olds.iter().any(|ms| sig_in(ms, sig));
        let is = |sig: &str| news.iter().any(|ms| sig_in(ms, sig));
        match (c.change.as_str(), c.before.as_deref(), c.after.as_deref()) {
            ("changed", Some(b), Some(a)) => b != a && was(b) && is(a),
            ("removed", Some(b), _) => was(b) && news.iter().all(|ms| lacks(ms)),
            ("added", _, Some(a)) => is(a) && olds.iter().all(|ms| lacks(ms)),
            _ => false,
        }
    };
    match (fits(true), fits(false)) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

/// What `modified_imports` found, kept for the run: each package's version and whether its files differ from it,
/// and the workspace packages each directory's code imports.
#[derive(Default)]
struct ImportsMemo {
    versions: HashMap<String, Option<(crate::models::Version, bool)>>,
    imports: HashMap<PathBuf, Vec<String>>,
    /// of those, the ones each directory's code reads as a whole module (`namespace_imports`)
    namespaced: HashMap<PathBuf, Vec<String>>,
}

/// The packages of `names` that `text` reads as a whole module - `import * as x from`, `export * as x from`,
/// `import('…')` (a type query too), `require('…')`: the module object's type, which an export added to the package
/// grows (a named import's type doesn't change). The specifier is the first string literal after each of those.
fn namespace_imports(text: &str, names: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for marker in ["* as ", "import(", "require("] {
        let mut from = 0;
        while let Some(i) = text[from..].find(marker) {
            let start = from + i + marker.len();
            from = start;
            // (the specifier is close by: a quote further away is another statement's)
            let rest = &text[start..];
            let Some((at, open)) = rest.char_indices().take_while(|(i, _)| *i < 200).find(|(_, c)| matches!(c, '\'' | '"' | '`')) else { continue };
            let inner = &rest[at + 1..];
            let Some(close) = inner.find(open) else { continue };
            let spec = &inner[..close];
            if let Some(n) = names.iter().find(|n| spec == **n || spec.strip_prefix(**n).is_some_and(|s| s.starts_with('/'))) {
                if !out.iter().any(|o| o == n) {
                    out.push(n.to_string());
                }
            }
        }
    }
    out
}

/// The workspace packages the code in `dir` imports (its own package aside), and those of them it reads as a whole
/// module (`namespace_imports`).
fn imported_packages(packages: &WorkspacePackages, dir: &Path) -> (Vec<String>, Vec<String>) {
    // the component's own source, once
    let mut text = String::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if !matches!(name.as_str(), "node_modules" | "dist" | ".git") {
                    stack.push(p);
                }
            } else if is_code(&p) {
                text.push_str(&std::fs::read_to_string(&p).unwrap_or_default());
                text.push('\n');
            }
        }
    }
    let imports: Vec<String> = packages
        .dirs
        .iter()
        .filter(|(name, pdir)| pdir != dir && [format!("'{name}'"), format!("\"{name}\""), format!("'{name}/"), format!("\"{name}/")].iter().any(|q| text.contains(q.as_str())))
        .map(|(name, _)| name.clone())
        .collect();
    let namespaced = if imports.is_empty() { Vec::new() } else { namespace_imports(&text, &imports.iter().map(String::as_str).collect::<Vec<_>>()) };
    (imports, namespaced)
}

/// A workspace package's current version, and whether its files differ from it (one of the version's files reads
/// otherwise now, or is gone). None: not a component with a version.
fn package_version(repo: &crate::repo::Repository, bitmap: &crate::workspace::BitMap, packages: &WorkspacePackages, name: &str) -> Option<(crate::models::Version, bool)> {
    let pdir = packages.dirs.iter().find(|(n, _)| n == name).map(|(_, d)| d.clone())?;
    let e = bitmap.entries.iter().find(|e| pdir.ends_with(e.root_dir()) && !e.version().is_empty())?;
    let v = crate::models::ModelComponent::load(repo, &e.id()).ok().flatten().and_then(|m| m.resolve(e.version())).and_then(|h| crate::models::Version::load(repo, &h).ok().flatten())?;
    let differs = v.value["files"].as_array().into_iter().flatten().any(|f| {
        let (Some(rel), Some(hash)) = (f["relativePath"].as_str(), f["file"].as_str()) else { return false };
        let Ok(Some(obj)) = repo.load(hash) else { return true };
        std::fs::read(pdir.join(rel)).map(|b| b != obj.body).unwrap_or(true)
    });
    Some((v, differs))
}

/// `modified_imports`' answers for the packages the code in `dirs` reaches through imports, worked out ahead - in
/// parallel, a level of imports at a time - into `memo`: each package's imports and its version (what reading the
/// components' files and their versions' objects one by one took, on a large change).
fn prefetch_imports(repo: &crate::repo::Repository, bitmap: &crate::workspace::BitMap, packages: &WorkspacePackages, dirs: Vec<PathBuf>, memo: &mut ImportsMemo) {
    use rayon::prelude::*;
    let mut frontier: Vec<PathBuf> = dirs.into_iter().filter(|d| !memo.imports.contains_key(d)).collect();
    frontier.sort();
    frontier.dedup();
    while !frontier.is_empty() {
        let found: Vec<(PathBuf, (Vec<String>, Vec<String>))> = frontier.par_iter().map(|d| (d.clone(), imported_packages(packages, d))).collect();
        let mut names: Vec<String> = found.iter().flat_map(|(_, (i, _))| i.iter().cloned()).filter(|n| !memo.versions.contains_key(n)).collect();
        names.sort();
        names.dedup();
        let versions: Vec<(String, Option<(crate::models::Version, bool)>)> = names.par_iter().map(|n| (n.clone(), package_version(repo, bitmap, packages, n))).collect();
        for (d, (i, ns)) in found {
            memo.namespaced.insert(d.clone(), ns);
            memo.imports.insert(d, i);
        }
        let mut next: Vec<PathBuf> = Vec::new();
        for (n, v) in versions {
            // (one without a version isn't followed further: `modified_imports` doesn't look past it)
            if v.is_some() {
                if let Some((_, d)) = packages.dirs.iter().find(|(pn, _)| *pn == n) {
                    if !memo.imports.contains_key(d) {
                        next.push(d.clone());
                    }
                }
            }
            memo.versions.insert(n, v);
        }
        next.sort();
        next.dedup();
        frontier = next;
    }
}

/// The workspace components whose packages the code in `dir` imports and whose files differ from their current
/// versions - directly, or through the workspace packages it imports that import them (those come along, at their
/// versions: an old tree's copy of one resolves its imports to the old versions next to it, not to the edited
/// files) - as (package name, version). `memo` keeps each package's answer for the run.
fn modified_imports(repo: &crate::repo::Repository, bitmap: &crate::workspace::BitMap, packages: &WorkspacePackages, dir: &Path, memo: &mut ImportsMemo) -> Vec<(String, crate::models::Version)> {
    fn version_of(repo: &crate::repo::Repository, bitmap: &crate::workspace::BitMap, packages: &WorkspacePackages, name: &str, memo: &mut ImportsMemo) -> Option<(crate::models::Version, bool)> {
        memo.versions
            .entry(name.to_string())
            .or_insert_with(|| package_version(repo, bitmap, packages, name))
            .as_ref()
            .map(|(v, d)| (crate::models::Version { hash: v.hash.clone(), value: v.value.clone() }, *d))
    }
    // every workspace package reachable through imports, and whether a modified one is reachable from each
    let mut reaches: HashMap<String, bool> = HashMap::new();
    fn visit(repo: &crate::repo::Repository, bitmap: &crate::workspace::BitMap, packages: &WorkspacePackages, name: &str, memo: &mut ImportsMemo, reaches: &mut HashMap<String, bool>) -> bool {
        if let Some(r) = reaches.get(name) {
            return *r;
        }
        // (a cycle: not reaching through itself)
        reaches.insert(name.to_string(), false);
        let Some((_, differs)) = version_of(repo, bitmap, packages, name, memo) else { return false };
        let mut r = differs;
        if let Some(pdir) = packages.dirs.iter().find(|(n, _)| n == name).map(|(_, d)| d.clone()) {
            for dep in imports_of(packages, &pdir, memo) {
                r |= visit(repo, bitmap, packages, &dep, memo, reaches);
            }
        }
        reaches.insert(name.to_string(), r);
        r
    }
    let direct = imports_of(packages, dir, memo);
    for name in &direct {
        visit(repo, bitmap, packages, name, memo, &mut reaches);
    }
    let mut names: Vec<&String> = reaches.iter().filter(|(_, r)| **r).map(|(n, _)| n).collect();
    names.sort();
    names.into_iter().filter_map(|n| version_of(repo, bitmap, packages, n, memo).map(|(v, _)| (n.clone(), v))).collect()
}

/// The workspace packages the code in `dir` imports, memoized for the run.
fn imports_of(packages: &WorkspacePackages, dir: &Path, memo: &mut ImportsMemo) -> Vec<String> {
    if let Some(i) = memo.imports.get(dir) {
        return i.clone();
    }
    let (i, ns) = imported_packages(packages, dir);
    memo.imports.insert(dir.to_path_buf(), i.clone());
    memo.namespaced.insert(dir.to_path_buf(), ns);
    i
}

/// Whether the code in `dir`, or in a workspace package it reaches through imports, reads a workspace package as a
/// whole module (`namespace_imports`): a type there can be the module object's, which an export added grows.
fn reads_a_module_whole(packages: &WorkspacePackages, dir: &Path, memo: &mut ImportsMemo) -> bool {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if !seen.insert(d.clone()) {
            continue;
        }
        let imports = imports_of(packages, &d, memo);
        if memo.namespaced.get(&d).is_some_and(|ns| !ns.is_empty()) {
            return true;
        }
        stack.extend(imports.iter().filter_map(|n| packages.dirs.iter().find(|(pn, _)| pn == n).map(|(_, pd)| pd.clone())));
    }
    false
}

/// Whether a component's API changes are only exports added - each a name its last version didn't export at all (an
/// export, or an entry point) - none breaking or to review: no type of the version's dependents can name what was
/// added, so none changed through it (`dependent_changes` doesn't compare a dependent through it).
pub fn additions_only(changes: &[ApiChange]) -> bool {
    !changes.is_empty()
        && changes.iter().all(|c| {
            // (in its entry point: `./sub:X` is the subpath's `X`)
            let local = c.name.split_once(':').filter(|(p, _)| p.starts_with("./")).map(|(_, n)| n).unwrap_or(&c.name);
            c.change == "added" && !c.probe && (c.kind == "entry" || !local.contains('.')) && c.verdict != BREAKING && c.verdict != REVIEW
        })
}

/// `to` as a node_modules of links to what's in `from` (scoped packages one by one), `overrides` (package name →
/// directory) linked instead of theirs.
pub(crate) fn mirror_node_modules(from: &Path, to: &Path, overrides: &HashMap<String, PathBuf>) {
    #[cfg(unix)]
    fn link(target: &Path, at: &Path) {
        let _ = std::os::unix::fs::symlink(target, at);
    }
    #[cfg(windows)]
    fn link(target: &Path, at: &Path) {
        let _ = std::os::windows::fs::symlink_dir(target, at);
    }
    if !from.is_dir() && overrides.is_empty() {
        return;
    }
    let _ = std::fs::create_dir_all(to);
    let mut done: HashSet<String> = HashSet::new();
    for e in std::fs::read_dir(from).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name == ".cache" || name == ".bin" {
            continue;
        }
        if name.starts_with('@') && e.path().is_dir() {
            let _ = std::fs::create_dir_all(to.join(&name));
            for s in std::fs::read_dir(e.path()).into_iter().flatten().flatten() {
                let full = format!("{name}/{}", s.file_name().to_string_lossy());
                link(overrides.get(&full).map(|p| p.as_path()).unwrap_or(&s.path()), &to.join(&full));
                done.insert(full);
            }
        } else {
            link(overrides.get(&name).map(|p| p.as_path()).unwrap_or(&e.path()), &to.join(&name));
            done.insert(name);
        }
    }
    for (name, dir) in overrides.iter().filter(|(n, _)| !done.contains(*n)) {
        if let Some(parent) = to.join(name).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        link(dir, &to.join(name));
    }
}

/// A component's old version written as a package (`<tree>/node_modules/<name>`) for the old tree to import: its
/// package.json pointing at its source, and a version of its own - TypeScript reads two copies of one name@version
/// as one package, the workspace's.
pub fn before_package_json(dir: &Path, name: &str, main: &str) {
    let file = dir.join("package.json");
    let mut pj: Value = std::fs::read_to_string(&file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| serde_json::json!({}));
    let Some(o) = pj.as_object_mut() else { return };
    let version = o.get("version").and_then(|v| v.as_str()).unwrap_or("0.0.0").to_string();
    o.insert("name".into(), name.into());
    o.insert("version".into(), format!("{version}-bitx-before").into());
    o.insert("types".into(), main.into());
    o.insert("main".into(), main.into());
    o.remove("exports");
    o.remove("typings");
    let _ = std::fs::write(&file, serde_json::to_vec_pretty(&pj).unwrap_or_default());
}

/// Every export of `now` that reads as it did in `before` (and isn't `taken`: (name, kind) of the changes already
/// listed), as a change for TypeScript to compare: what a component it imports (`via`) changed may have changed its
/// types. The value merged with an interface of its name (`const X: XConstructor` beside `interface X`) is probed as
/// its own kind under the name, as when the const was the export read.
pub fn import_probes(before: &PackageApi, now: &PackageApi, taken: &HashSet<(String, String)>, via: &str) -> Vec<ApiChange> {
    let mut out = Vec::new();
    let mut entry = |prefix: &str, old: &[ApiItem], new: &[ApiItem]| {
        let probe = |name: String, kind: &str, sig: &str| ApiChange { name, kind: kind.to_string(), change: "changed".into(), before: Some(sig.to_string()), after: Some(sig.to_string()), verdict: REVIEW.into(), reason: Some(format!("{DEPENDENT_PROBE_PREFIX}{via}`")), probe: true };
        for n in new {
            let internal = n.release.as_deref() == Some("internal") || n.name.starts_with('_');
            let name = format!("{prefix}{}", n.name);
            if internal || n.kind == "module" || n.kind == "namespace" {
                continue;
            }
            // (the declaration: taken by a change of its name - not one to the value merged with it)
            let value_kind = |k: &str| n.kind == "interface" && n.merged_const.is_some() && matches!(k, "variable" | "function");
            let declaration_taken = taken.iter().any(|(t, k)| *t == name && !value_kind(k));
            if !declaration_taken && old.iter().any(|o| o.name == n.name && o.kind == n.kind && o.signature == n.signature) {
                out.push(probe(name.clone(), &n.kind, &n.signature));
            }
            if let Some(nc) = n.merged_const.as_deref() {
                let old_value = old.iter().filter(|o| o.name == n.name).find_map(|o| if matches!(o.kind.as_str(), "variable" | "function") { Some(o) } else { o.merged_const.as_deref() });
                if !taken.contains(&(name.clone(), nc.kind.clone())) && old_value.is_some_and(|oc| oc.kind == nc.kind && oc.signature == nc.signature) {
                    out.push(probe(name, &nc.kind, &nc.signature));
                }
            }
        }
    };
    entry("", &before.items, &now.items);
    for n in &now.entries {
        if let Some(b) = before.entries.iter().find(|b| b.subpath == n.subpath) {
            entry(&format!("{}:", n.subpath), &b.items, &n.items);
        }
    }
    out
}

/// The changes TypeScript is asked about besides `changes` (syntax's): the exports whose types name a changed
/// declaration (`dependent_probes`), and with `inferred`, those left to inference (`inferred_probes`) - each once.
pub fn typescript_probes(before: &PackageApi, now: &PackageApi, changes: &[ApiChange], inferred: bool) -> Vec<ApiChange> {
    let mut out = dependent_probes(before, now, changes);
    if inferred {
        let taken: HashSet<(String, String)> = changes.iter().chain(out.iter()).map(|c| (c.name.clone(), c.kind.clone())).collect();
        let taken_names: HashSet<&str> = taken.iter().map(|(n, _)| n.as_str()).collect();
        // (the value merged with an interface goes by name and kind: the interface's change doesn't stand for it)
        // (in its entry point: `./sub:X` is the subpath's `X`)
        let merged_value = |c: &ApiChange| {
            let in_items = |items: &[ApiItem], name: &str| items.iter().any(|i| i.name == name && i.kind == "interface" && i.merged_const.is_some());
            c.kind != "interface"
                && match c.name.split_once(':').filter(|(p, _)| p.starts_with("./")) {
                    Some((sub, name)) => now.entries.iter().any(|e| e.subpath == sub && in_items(&e.items, name)),
                    None => in_items(&now.items, &c.name),
                }
        };
        let probes: Vec<ApiChange> = inferred_probes(before, now).into_iter().filter(|c| !taken.contains(&(c.name.clone(), c.kind.clone())) && (merged_value(c) || !taken_names.contains(c.name.as_str()))).collect();
        out.extend(probes);
    }
    out
}

/// A dependent probe's reason: `references \`X\``, X the changed declaration its type leads back to
const DEPENDENT_PROBE_PREFIX: &str = "references `";
/// What a dependent probe TypeScript found changed says, before TypeScript's reason: `through \`X\`: …`
const DEPENDENT_LABEL: &str = "through `";
/// What the TypeScript worker says of a comparison that crossed types it compares by identity (api_types.js)
const IDENTITY_REASON: &str = "TypeScript compares the types it names by identity across the two versions";

/// The names of `api`'s exports whose types are left to inference (what can't be compared without TypeScript)
pub fn inferred_names(api: &PackageApi) -> Vec<String> {
    if !typescript_api(api) {
        return Vec::new();
    }
    api.items
        .iter()
        .filter(|i| inferred(&i.kind, &i.signature) || i.members.iter().any(|m| !m.internal && inferred(&m.kind, &m.signature)) || i.merged_const.as_deref().is_some_and(|c| inferred(&c.kind, &c.signature)))
        .map(|i| i.name.clone())
        .collect()
}

/// A JavaScript or TypeScript package's API (no core env reads it): only there does TypeScript compare what the
/// source leaves to inference. A crate's, a Python project's or a Java/Kotlin module's missing return type is
/// unit/void, or not comparable by anything.
fn typescript_api(api: &PackageApi) -> bool {
    !crate::core_envs::all().iter().any(|e| e.reads_api_of(&api.main_file))
}

const PROBE_REASON: &str = "type left to inference";
/// A probe of internal API's inferred type
const INTERNAL_PROBE_REASON: &str = "type left to inference (internal API)";

/// An export changed only "through `X`" (a declaration it names) is no more than `X`'s own change: where `X`'s changes
/// are listed and each is equivalent (a widening of a generic method's parameter TypeScript found the same), the
/// export is unchanged - what TypeScript saw was the two versions' `X` compared by identity, deep inside it; where
/// each is at most a review (a change no check confirmed), so is the export. (A field test's `hydrate` and
/// `HydrateOptions` read as "breaking through `QueryClient`" for a widened `setQueryData`, yet every wrapper compiled.)
fn cap_dependents(changes: &mut std::collections::BTreeMap<String, Vec<ApiChange>>) {
    // (`./sub:Owner.member` → `Owner`)
    let owner = |name: &str| -> String {
        let local = name.rsplit_once(':').map(|(_, n)| n).unwrap_or(name);
        local.split_once('.').map(|(o, _)| o).unwrap_or(local).to_string()
    };
    // (internal API's verdicts aren't consumers': `_Config` narrowed is reviewed, yet breaks a public `f(c: _Config)`)
    let internal_change = |c: &ApiChange| owner(&c.name).starts_with('_') || c.reason.as_deref().is_some_and(|r| r.starts_with(INTERNAL_LABEL));
    // (a widening - a feature - does reach as breaking where it's an output: `track(): OrderStatus` with a status added;
    // only a change no check confirmed - a review, or none - is capped)
    // each root's rank: 0 equivalent, 1 a review, 2 anything else
    let roots: Vec<(String, u8)> = changes
        .values()
        .flatten()
        .filter(|c| !c.probe)
        .map(|c| (owner(&c.name), if internal_change(c) { 2 } else if c.verdict == COMPATIBLE { 0 } else if c.verdict == REVIEW { 1 } else { 2 }))
        .collect();
    // the worst rank among a declaration's listed changes (None: not listed - another package's, not known)
    let rank = |via: &str| roots.iter().filter(|(o, _)| o == via).map(|(_, r)| *r).max();
    let internal = format!("{INTERNAL_LABEL}: ");
    for c in changes.values_mut().flatten().filter(|c| c.probe && (c.verdict == BREAKING || c.verdict == REVIEW)) {
        let Some(reason) = c.reason.clone() else { continue };
        let (prefix, rest) = match reason.strip_prefix(&internal) {
            Some(r) => (internal.as_str(), r),
            None => ("", reason.as_str()),
        };
        let Some((via, why)) = rest.strip_prefix(DEPENDENT_LABEL).and_then(|r| r.split_once("`: ")) else { continue };
        let worst = via.split("`, `").map(rank).try_fold(0u8, |acc, r| r.map(|r| acc.max(r)));
        match worst {
            // (settled as the same type: dropped)
            Some(0) => c.verdict = COMPATIBLE.into(),
            Some(1) if c.verdict == BREAKING => {
                c.verdict = REVIEW.into();
                c.reason = Some(format!("{prefix}{DEPENDENT_LABEL}{via}`: not confirmed, `{via}`'s own change isn't: {why}"));
            }
            _ => {}
        }
    }
}

/// After the TypeScript pass: a probe it found the same goes, one it judged different becomes a change, and one it
/// couldn't judge goes too - into `pass.uncompared`, so it's said that it wasn't compared.
pub fn settle_probes(changes: &mut std::collections::BTreeMap<String, Vec<ApiChange>>, pass: &mut TypesPass) {
    cap_dependents(changes);
    for (id, list) in changes.iter_mut() {
        let mut uncompared = Vec::new();
        list.retain_mut(|c| {
            if !c.probe {
                return true;
            }
            match c.verdict.as_str() {
                // the same type: nothing changed, and not a verdict worth counting
                COMPATIBLE => {
                    pass.refined = pass.refined.saturating_sub(1);
                    false
                }
                REVIEW if c.reason.as_deref() == Some(PROBE_REASON) => {
                    uncompared.push(c.name.clone());
                    false
                }
                // (internal API left uncompared: not said - it isn't consumer API)
                REVIEW if c.reason.as_deref() == Some(INTERNAL_PROBE_REASON) => false,
                // an export naming a changed declaration that TypeScript didn't compare: the change itself is listed
                REVIEW if c.reason.as_deref().is_some_and(|r| r.starts_with(DEPENDENT_PROBE_PREFIX)) => false,
                // (nor one it couldn't compare because that declaration is a class - compared by identity across the two
                // versions: what changed is the declaration, listed with its own verdict)
                REVIEW if c.reason.as_deref().is_some_and(|r| r.starts_with(DEPENDENT_LABEL) && r.contains(IDENTITY_REASON)) => false,
                // one it found changed through that declaration: a change of its own, its reason saying through what
                _ if c.reason.as_deref().is_some_and(|r| r.starts_with(DEPENDENT_LABEL) || r.strip_prefix(&format!("{INTERNAL_LABEL}: ")).is_some_and(|r| r.starts_with(DEPENDENT_LABEL))) => {
                    c.probe = false;
                    true
                }
                _ => {
                    c.probe = false;
                    // (the types are in before/after: the reason without them)
                    let why = c.reason.clone().unwrap_or_default();
                    let why = why.split(" (TypeScript)").next().unwrap_or(&why).to_string();
                    c.reason = Some(match why.strip_prefix(&format!("{INTERNAL_LABEL}: ")) {
                        Some(w) => format!("{INTERNAL_LABEL}: inferred type: {w}"),
                        None => format!("inferred type: {why}"),
                    });
                    true
                }
            }
        });
        if !uncompared.is_empty() {
            pass.uncompared.entry(id.clone()).or_default().extend(uncompared);
        }
    }
    changes.retain(|_, l| !l.is_empty());
}

pub fn package_diff(before: &PackageApi, now: &PackageApi) -> Vec<ApiChange> {
    // (Rust) a type alias of another type of the crate (`type Located<I> = LocatingSlice<I>`, chrono's
    // `type LocalResult<T> = MappedLocalTime<T>`) is that type: compared through it, and a signature written with the
    // alias or its target is the same signature
    let (before_items, now_items) = through_aliases(&before.items, &now.items);
    let mut out = diff(&before_items, &now_items);
    // a declaration the exports name that isn't exported itself: its changes are theirs
    let taken: HashSet<String> = out.iter().map(|c| c.name.clone()).collect();
    out.extend(local_changes(before, now, "", &before.items, &now.items).into_iter().filter(|c| !taken.contains(&c.name)));
    // (Rust) what a macro call generates can't be read: its own line says so once - no line per member it had, no
    // line for each name a call is handed
    let mut generated: std::collections::HashSet<&str> = now.items.iter().filter(|i| i.kind == "generated").map(|i| i.name.as_str()).collect();
    // (and an alias of one: `pub type i256 = I256;`)
    let aliases: Vec<&str> = now
        .items
        .iter()
        .filter(|i| i.kind == "type" && i.signature.split_once(" = ").is_some_and(|(_, t)| generated.contains(t.trim().trim_end_matches(';'))))
        .map(|i| i.name.as_str())
        .collect();
    generated.extend(aliases.iter().copied());
    if !generated.is_empty() {
        out.retain(|c| !(c.change == "added" && c.kind == "generated") && !c.name.split_once('.').is_some_and(|(owner, _)| generated.contains(owner)));
        for c in out.iter_mut().filter(|c| c.change == "changed" && aliases.contains(&c.name.as_str())) {
            c.verdict = REVIEW.into();
            c.reason = Some(format!("now an alias of `{}`, which a macro generates: not compared", c.after.as_deref().and_then(|a| a.split_once(" = ")).map(|(_, t)| t.trim().trim_end_matches(';')).unwrap_or("")));
        }
    }
    // an entry point consumers import: removing it breaks every import of it, adding one adds API
    let entry = |name: &str, change: &str| ApiChange { name: name.to_string(), kind: "entry".into(), change: change.into(), before: None, after: None, verdict: if change == "removed" { BREAKING.into() } else { FEATURE.into() }, reason: Some(format!("entry point {change}")), probe: false };
    // an entry point named internal (`./internal`, `./utilities/internal`): not consumer API
    let internal = internal_entry;
    // (its changes are listed as internal API, never breaking)
    let mark = |mut c: ApiChange, sub: &str| {
        if internal(sub) {
            label_internal(&mut c);
        }
        c
    };
    // (a subpath served as another's alias through a wildcard is that entry: compared with it, never added or removed
    // while it's served)
    let served = |entries: &[EntryApi], sub: &str| entries.iter().any(|e| e.subpath == sub || e.aliases.iter().any(|a| a == sub));
    for n in &now.entries {
        match before.entries.iter().find(|b| b.subpath == n.subpath).or_else(|| before.entries.iter().find(|b| b.aliases.contains(&n.subpath))) {
            Some(b) => {
                let mut changes = diff(&b.items, &n.items);
                let taken: HashSet<String> = changes.iter().map(|c| c.name.clone()).collect();
                changes.extend(local_changes(before, now, "", &b.items, &n.items).into_iter().filter(|c| !taken.contains(&c.name)));
                out.extend(changes.into_iter().map(|c| mark(ApiChange { name: format!("{}:{}", n.subpath, c.name), ..c }, &n.subpath)))
            }
            // (a package that had a single entry gains its first subpaths: added, not a change to the main one)
            None => out.push(mark(entry(&n.subpath, "added"), &n.subpath)),
        }
    }
    for b in before.entries.iter().filter(|b| !served(&now.entries, &b.subpath)) {
        out.push(mark(entry(&b.subpath, "removed"), &b.subpath));
    }
    // `readonly` added to an export's member, or removed (syntax's verdict: TypeScript's assignability ignores it)
    let received = received_types(now);
    let passed = passed_types(now);
    for c in out.iter_mut().filter(|c| c.change == "added" && c.kind == "index") {
        let name = c.name.rsplit_once(':').map(|(_, n)| n).unwrap_or(&c.name).to_string();
        let Some((owner, _)) = name.split_once('.') else { continue };
        let kind = all_declarations(before, now).find(|i| i.name == owner).map(|i| i.kind.clone()).unwrap_or_default();
        if let Some((v, r)) = index_added_verdict(owner, &kind, &received, &passed) {
            c.verdict = v.into();
            c.reason = Some(r);
        }
    }
    for c in out.iter_mut().filter(|c| c.change == "changed" && c.kind != "entry") {
        let name = c.name.rsplit_once(':').map(|(_, n)| n).unwrap_or(&c.name).to_string();
        let Some((owner, _)) = name.split_once('.') else { continue };
        let kind = all_declarations(before, now).find(|i| i.name == owner).map(|i| i.kind.clone()).unwrap_or_default();
        if let Some((v, r)) = readonly_verdict(owner, &kind, c.before.as_deref(), c.after.as_deref(), &received) {
            c.verdict = v.into();
            c.reason = Some(r);
        }
    }
    // a private package (never published): its API has no consumers outside the repository - its changes are
    // reported, not breaking
    if now.private {
        for c in out.iter_mut().filter(|c| c.verdict == BREAKING) {
            c.verdict = REVIEW.into();
            c.reason = Some(format!("{PRIVATE_LABEL}: {}", c.reason.clone().unwrap_or_default()));
        }
    }
    out
}

const PRIVATE_LABEL: &str = "private package (not published)";

/// The changes of the declarations the exports name that aren't exported (`PackageApi::locals`), as changes of the
/// exports that reach them and read the same (`StackProps.wrap` removed when `StackProps = BaseStackOwnProps & …`
/// and `BaseStackOwnProps` lost `wrap`): a member's under the export's name when it's a shape, else the export changed.
fn local_changes(before: &PackageApi, now: &PackageApi, prefix: &str, old: &[ApiItem], new: &[ApiItem]) -> Vec<ApiChange> {
    if before.locals.is_empty() && now.locals.is_empty() {
        return Vec::new();
    }
    // (one the package exports now isn't a local anymore, but still there: compared with its export)
    let mut now_locals = now.locals.clone();
    for l in before.locals.iter().filter(|l| !now.locals.iter().any(|n| n.name == l.name)) {
        let exported = || now.items.iter().chain(now.entries.iter().flat_map(|e| e.items.iter())).filter(|i| i.name == l.name);
        now_locals.extend(exported().find(|i| i.file == l.file).or_else(|| exported().next()).cloned());
    }
    // (a declaration added changes nothing until an export names it - and then that export's text changed)
    // (compared by a name no convention reads: `_` marks an export as internal API, while a declaration that isn't
    // exported is no API of its own whatever its name - `type _Mode` narrowed narrows the export naming it)
    const LOCAL: &str = "local ";
    let unmarked = |l: &[ApiItem]| -> Vec<ApiItem> { l.iter().map(|i| ApiItem { name: format!("{LOCAL}{}", i.name), ..i.clone() }).collect() };
    let changes: Vec<ApiChange> = diff(&unmarked(&before.locals), &unmarked(&now_locals))
        .into_iter()
        .map(|c| ApiChange { name: c.name.strip_prefix(LOCAL).unwrap_or(&c.name).to_string(), ..c })
        .filter(|c| c.change != "added" || c.name.contains('.'))
        .collect();
    if changes.is_empty() {
        return Vec::new();
    }
    let words = |i: &ApiItem| -> HashSet<String> {
        let mut t = i.signature.clone();
        for m in &i.members {
            t.push('\n');
            t.push_str(&m.signature);
        }
        for r in &i.refs {
            t.push('\n');
            t.push_str(r);
        }
        t.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).filter(|w| !w.is_empty()).map(String::from).collect()
    };
    let local_words: HashMap<&str, HashSet<String>> = now.locals.iter().chain(before.locals.iter()).map(|l| (l.name.as_str(), words(l))).collect();
    // (the words of its types alone: no default value's references)
    let typed_words = |i: &ApiItem| -> HashSet<String> { words(&ApiItem { refs: Vec::new(), ..i.clone() }) };
    let local_typed_words: HashMap<&str, HashSet<String>> = now.locals.iter().chain(before.locals.iter()).map(|l| (l.name.as_str(), typed_words(l))).collect();
    let sealed = sealed_local_classes(before, now);
    let received = received_types(now);
    let passed = passed_types(now);
    let local_member = |local: &str, member: &str| now.locals.iter().chain(before.locals.iter()).filter(|l| l.name == local).flat_map(|l| l.members.iter()).filter(|m| m.name == member).collect::<Vec<_>>();
    let mut out: Vec<ApiChange> = Vec::new();
    for n in new {
        let Some(o) = old.iter().find(|o| o.name == n.name && o.kind == n.kind) else { continue };
        if o.signature != n.signature || n.kind == "module" || n.kind == "namespace" {
            continue;
        }
        // the locals it reaches, through each other
        let mut reached: HashSet<String> = HashSet::new();
        let mut stack: Vec<HashSet<String>> = vec![words(n)];
        while let Some(ws) = stack.pop() {
            for (l, lw) in &local_words {
                if ws.contains(*l) && reached.insert(l.to_string()) {
                    stack.push(lw.clone());
                }
            }
        }
        // (and those it reaches without its parameters' default values: one reached only through a default is that
        // parameter's type - `f(x = D)` takes what `D` is)
        let mut reached_typed: HashSet<String> = HashSet::new();
        let mut stack: Vec<HashSet<String>> = vec![typed_words(n)];
        while let Some(ws) = stack.pop() {
            for (l, lw) in &local_typed_words {
                if ws.contains(*l) && reached_typed.insert(l.to_string()) {
                    stack.push(lw.clone());
                }
            }
        }
        for c in &changes {
            let (local, member) = match c.name.split_once('.') {
                Some((l, m)) => (l, Some(m)),
                None => (c.name.as_str(), None),
            };
            if !reached.contains(local) {
                continue;
            }
            // a constant reached only as a parameter's default value (`f(x = D)`), its type - declared, or its literal's
            // widened as a parameter's is (`10` → `number`) - the same or wider: the parameter takes what it took, and
            // a new default value is no API change
            // (not when the export's result is left to inference: `f(x = D) { return x; }` returns what `D` is)
            if member.is_none() && !reached_typed.contains(local) && c.change == "changed" && result_written(n) {
                let is_variable = now.locals.iter().chain(before.locals.iter()).any(|l| l.name == local && l.kind == "variable");
                if is_variable {
                    if let (Some(o), Some(w)) = (c.before.as_deref().and_then(default_value_type), c.after.as_deref().and_then(default_value_type)) {
                        if o == w || widens(&o, &w) {
                            continue;
                        }
                    }
                }
            }
            // (a member of a type alias or interface it builds on is one of its own; a class's or an enum's isn't - the
            // export changed as a whole, judged through it)
            let local_kind = now.locals.iter().chain(before.locals.iter()).find(|l| l.name == local).map(|l| l.kind.as_str()).unwrap_or("");
            // a `protected` member of a class consumers can't import, extend or get the constructor of: no subclass of
            // it can be written outside the package - no more API than its statics or its constructor
            if let Some(m) = member {
                if local_kind == "class" && sealed.contains(local) && local_member(local, m).iter().any(|x| x.protected) {
                    continue;
                }
            }
            let shape = (n.kind == "interface" || n.kind == "type") && !matches!(local_kind, "class" | "enum");
            let mut why = c.reason.clone().unwrap_or_else(|| format!("{} {}", c.kind, c.change));
            let mut verdict = c.verdict.clone();
            // an enum member removed from an enum consumers can't import and only ever read (returned, a constant's
            // type): nobody can name the one gone, and code reading it has fewer values to handle - as a same-name
            // enum with fewer members swapped in. Taken anywhere, or exported, its removal stays a break.
            if local_kind == "enum" && member.is_some() && c.change == "removed" && verdict == BREAKING && enum_only_read(local, before, now) {
                verdict = FEATURE.into();
                why = format!("{why}: only ever read, by code that can't name it - fewer values to handle");
            }
            // `readonly` added to or removed from a member (TypeScript's assignability ignores it): code writing it - to
            // an object consumers get - stops compiling
            if member.is_some() && c.change == "changed" {
                if let Some((v, r)) = readonly_verdict(local, local_kind, c.before.as_deref(), c.after.as_deref(), &received) {
                    verdict = v.into();
                    why = r;
                }
            }
            if member.is_some() && c.change == "added" && c.kind == "index" {
                if let Some((v, r)) = index_added_verdict(local, local_kind, &received, &passed) {
                    verdict = v.into();
                    why = r;
                }
            }
            let reason = Some(format!("{why} (in `{local}`, which `{}` includes and isn't exported)", n.name));
            let change = match member {
                Some(m) if shape => ApiChange { name: format!("{prefix}{}.{m}", n.name), reason, verdict, ..c.clone() },
                _ => ApiChange { name: format!("{prefix}{}", n.name), kind: n.kind.clone(), change: "changed".into(), before: c.before.clone(), after: c.after.clone(), verdict, reason, probe: false },
            };
            // (one line per export: the most severe of the local changes it reaches - a class's type parameters
            // renamed, compatible on their own, don't hide a member narrowed with them)
            match out.iter_mut().find(|x| x.name == change.name) {
                Some(x) if verdict_rank(&change.verdict) > verdict_rank(&x.verdict) => *x = change,
                Some(_) => {}
                None => out.push(change),
            }
        }
    }
    out
}

/// The types consumers get objects of from the package - and so can write to: what its functions, methods, getters
/// and API objects' methods return, its classes (instances consumers make), its constants' and class properties' types
/// and a callback's parameters - closed over the members of each (`Result { opts: Options }` hands out `Options`).
/// Generous on purpose: a type named anywhere in such a position counts.
fn received_types(api: &PackageApi) -> HashSet<String> {
    let all: Vec<&ApiItem> = api.items.iter().chain(api.entries.iter().flat_map(|e| e.items.iter())).chain(api.locals.iter()).collect();
    let idents = |t: &str| -> Vec<String> { t.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).filter(|w| !w.is_empty()).map(String::from).collect() };
    // what a signature hands out: its result, and what a function-typed part of it passes to a callback
    let handed = |sig: &str| -> Vec<String> {
        match callable(sig) {
            Some((_, params, ret)) => {
                let mut out = idents(&ret);
                for p in params.iter().filter(|p| p.ty.contains("=>")) {
                    out.extend(idents(&p.ty));
                }
                out
            }
            None => sig.split_once(':').map(|(_, t)| idents(t)).unwrap_or_default(),
        }
    };
    let mut out: HashSet<String> = HashSet::new();
    for i in &all {
        match i.kind.as_str() {
            "function" => {
                out.extend(handed(&i.signature));
                for m in i.members.iter().filter(|m| m.kind == "overload") {
                    out.extend(handed(&m.signature));
                }
            }
            "variable" => out.extend(handed(&i.signature)),
            "class" => {
                out.insert(i.name.clone());
            }
            _ => {}
        }
    }
    // closed over what the members of each type handed out hand out
    loop {
        let n = out.len();
        for i in &all {
            if !out.contains(&i.name) {
                continue;
            }
            for m in i.members.iter().filter(|m| m.kind != "constructor") {
                let more = match m.kind.as_str() {
                    "method" | "getter" | "overload" => handed(&m.signature),
                    _ => m.signature.split_once(':').map(|(_, t)| idents(t)).unwrap_or_else(|| idents(&m.signature)),
                };
                out.extend(more);
            }
            out.extend(idents(i.signature.split_once('=').map(|(_, t)| t).unwrap_or("")));
        }
        if out.len() == n {
            return out;
        }
    }
}

/// The types consumers hand to the package: named by a function's, a method's or a constructor's parameters (not a
/// callback's - what it's passed is received), closed over the members and alias of each.
fn passed_types(api: &PackageApi) -> HashSet<String> {
    let all: Vec<&ApiItem> = api.items.iter().chain(api.entries.iter().flat_map(|e| e.items.iter())).chain(api.locals.iter()).collect();
    let idents = |t: &str| -> Vec<String> { t.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).filter(|w| !w.is_empty()).map(String::from).collect() };
    let given = |sig: &str| -> Vec<String> {
        match callable(sig) {
            Some((_, params, _)) => params.iter().filter(|p| !p.ty.contains("=>")).flat_map(|p| idents(&p.ty)).collect(),
            None => Vec::new(),
        }
    };
    let mut out: HashSet<String> = HashSet::new();
    for i in &all {
        if i.kind == "function" {
            out.extend(given(&i.signature));
        }
        if matches!(i.kind.as_str(), "function" | "class" | "interface") {
            for m in i.members.iter().filter(|m| matches!(m.kind.as_str(), "overload" | "method" | "constructor" | "setter")) {
                out.extend(given(&m.signature));
            }
        }
    }
    loop {
        let n = out.len();
        for i in &all {
            if !matches!(i.kind.as_str(), "interface" | "type") || !out.contains(&i.name) {
                continue;
            }
            for m in i.members.iter().filter(|m| m.kind == "property") {
                out.extend(m.signature.split_once(':').map(|(_, t)| idents(t)).unwrap_or_default());
            }
            out.extend(idents(i.signature.split_once('=').map(|(_, t)| t).unwrap_or("")));
        }
        if out.len() == n {
            return out;
        }
    }
}

/// An index signature added to an interface or a type: one consumers make or hand in (an argument, an object of a
/// type they declared) no longer fits without one - `class X implements I`, a value of another interface passed for
/// it; one they only get (`received_types`, never passed in) is a feature, more to read.
fn index_added_verdict(owner: &str, owner_kind: &str, received: &HashSet<String>, passed: &HashSet<String>) -> Option<(&'static str, String)> {
    if !matches!(owner_kind, "interface" | "type") {
        return None;
    }
    if received.contains(owner) && !passed.contains(owner) {
        return Some((FEATURE, format!("an index signature added: consumers only get `{owner}` - more to read")));
    }
    Some((BREAKING, format!("an index signature added: a `{owner}` consumers make or hand in without one (a class implementing it, a value of another type) no longer fits")))
}

/// A member's change that is only `readonly` added or removed (`a: T` → `readonly a: T`, an index signature's too):
/// added, code writing it - to a class's instances, or an object of a type consumers get (`received_types`) - stops
/// compiling: breaking; a type only consumers make and hand in (an options object) loses nothing. Removed: nothing.
fn readonly_verdict(owner: &str, owner_kind: &str, before: Option<&str>, after: Option<&str>, received: &HashSet<String>) -> Option<(&'static str, String)> {
    let strip = |s: &str| -> (bool, String) {
        let s = one_line(s);
        match s.strip_prefix("readonly ") {
            Some(r) => (true, r.to_string()),
            None => (false, s),
        }
    };
    let ((ro_old, old), (ro_new, new)) = (strip(before?), strip(after?));
    if old != new {
        // (or inside the member's type literal - `inner: { v: string }` → `inner: { readonly v: string }`: an object
        // code gets the member's value of - not inside a parameter's, where `readonly` only takes more)
        let (n_old, bare_old) = without_readonly(&old);
        let (n_new, bare_new) = without_readonly(&new);
        if bare_old != bare_new || n_old == n_new || bare_old.contains('(') {
            return None;
        }
        if n_new < n_old {
            return Some((COMPATIBLE, "no longer readonly inside: code may now set it".into()));
        }
        return if owner_kind == "class" || received.contains(owner) {
            Some((BREAKING, format!("now readonly inside: code setting it on a `{owner}` it gets no longer compiles")))
        } else {
            Some((COMPATIBLE, format!("now readonly inside: consumers only make `{owner}` and hand it in - nothing they write sets it afterwards")))
        };
    }
    if ro_old == ro_new {
        return None;
    }
    if ro_old {
        return Some((COMPATIBLE, "no longer readonly: code may now set it".into()));
    }
    if owner_kind == "class" || received.contains(owner) {
        Some((BREAKING, format!("now readonly: code setting it on a `{owner}` it gets no longer compiles")))
    } else {
        Some((COMPATIBLE, format!("now readonly: consumers only make `{owner}` and hand it in - nothing they write sets it afterwards")))
    }
}

/// A type's text without its `readonly` modifiers, and how many it had.
fn without_readonly(s: &str) -> (usize, String) {
    let mut out = String::with_capacity(s.len());
    let mut count = 0;
    let mut rest = s;
    while let Some(at) = rest.find("readonly ") {
        let before = &rest[..at];
        let word_start = before.chars().last().is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '$'));
        out.push_str(before);
        if word_start {
            count += 1;
        } else {
            out.push_str("readonly ");
        }
        rest = &rest[at + "readonly ".len()..];
    }
    out.push_str(rest);
    (count, out)
}

/// Whether an export's result is written out - every function signature's return type, every method's and getter's
/// of a class - not left to inference.
fn result_written(i: &ApiItem) -> bool {
    let written = |sig: &str| callable(sig).is_some_and(|(_, _, ret)| !ret.is_empty());
    match i.kind.as_str() {
        "function" => written(&i.signature) && i.members.iter().filter(|m| m.kind == "overload").all(|m| written(&m.signature)),
        "class" => i.members.iter().filter(|m| matches!(m.kind.as_str(), "method" | "getter")).all(|m| written(&m.signature)),
        _ => true,
    }
}

/// The type a parameter defaulted to a constant takes from it: the constant's declared type (`const T: number`), or
/// its literal's, widened as a parameter's is (`const D = 10`: `number`). None when neither can be read.
fn default_value_type(sig: &str) -> Option<String> {
    let s = one_line(sig);
    let s = ["export ", "declare "].iter().fold(s.as_str(), |acc, p| acc.strip_prefix(p).unwrap_or(acc));
    let rest = ["const ", "let ", "var "].iter().find_map(|k| s.strip_prefix(k))?;
    let name_len = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$').map(char::len_utf8).sum::<usize>();
    let after = rest[name_len..].trim_start();
    if let Some(t) = after.strip_prefix(':') {
        let t = t.split(" = ").next().unwrap_or(t).trim();
        return (!t.is_empty()).then(|| t.to_string());
    }
    let v = after.strip_prefix('=')?.trim();
    let quoted = |q: char| v.len() >= 2 && v.starts_with(q) && v.ends_with(q);
    if quoted('\'') || quoted('"') || (quoted('`') && !v.contains("${")) {
        Some("string".into())
    } else if v == "true" || v == "false" {
        Some("boolean".into())
    } else if v.ends_with('n') && v[..v.len() - 1].chars().all(|c| c.is_ascii_digit() || c == '_') && v.len() > 1 {
        Some("bigint".into())
    } else if v.trim_start_matches('-').parse::<f64>().is_ok() || v.starts_with("0x") || v.starts_with("0b") || v.starts_with("0o") {
        Some("number".into())
    } else {
        None
    }
}

/// Every declaration of a package's API in both versions: each entry point's exports and the locals they reach.
fn all_declarations<'a>(before: &'a PackageApi, now: &'a PackageApi) -> impl Iterator<Item = &'a ApiItem> {
    [before, now].into_iter().flat_map(|a| a.items.iter().chain(a.entries.iter().flat_map(|e| e.items.iter())).chain(a.locals.iter()))
}

/// An item's text, its members' included, as words.
fn item_words(i: &ApiItem) -> HashSet<String> {
    let mut t = i.signature.clone();
    for m in &i.members {
        t.push('\n');
        t.push_str(&m.signature);
    }
    for r in &i.refs {
        t.push('\n');
        t.push_str(r);
    }
    t.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).filter(|w| !w.is_empty()).map(String::from).collect()
}

/// The local classes (`PackageApi::locals`) consumers can't subclass, in either version: none of the package's
/// declarations extends or implements one, hands out its constructor (`typeof Ctx`), or is a constant set from it
/// (`const C = Ctx`) - they only ever get its instances.
pub fn sealed_local_classes(before: &PackageApi, now: &PackageApi) -> HashSet<String> {
    let mut out: HashSet<String> = before.locals.iter().chain(now.locals.iter()).filter(|l| l.kind == "class").map(|l| l.name.clone()).collect();
    for i in all_declarations(before, now) {
        let w = item_words(i);
        let text = std::iter::once(i.signature.as_str()).chain(i.members.iter().map(|m| m.signature.as_str())).collect::<Vec<_>>().join("\n");
        let head = one_line(&i.signature);
        out.retain(|l| {
            if !w.contains(l) {
                return true;
            }
            let own = i.name == *l && i.kind == "class";
            let heritage = !own && (head.contains(" extends ") || head.contains(" implements "));
            // (`typeof Ctx`, or a construct signature in the same declaration - `new () => Ctx`, `abstract new () => Ctx`,
            // `{ new (): Ctx }`: consumers can extend what it gives them)
            let squeezed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
            let constructor = text.contains(&format!("typeof {l}")) || squeezed.contains("new(") || squeezed.contains("new<");
            let set_from = i.kind == "variable" && !head.contains(':');
            !(heritage || constructor || set_from)
        });
    }
    out
}

/// Whether a local enum is only ever read by consumers, in both versions: a string enum (every member set to a string
/// literal - a numeric one's values are numbers consumers write and compare against: `g() === 1`), and every
/// declaration naming it, in every entry point, is an exported function returning it (no parameter - its type or its
/// default -, type parameter or function or object type naming it) or a constant of its type - no local type,
/// interface or class passes it on, and nothing names it as `typeof` (`keyof typeof Unit` takes its keys).
fn enum_only_read(local: &str, before: &PackageApi, now: &PackageApi) -> bool {
    let plain = |t: &str| !t.contains("=>") && !t.contains('{') && !t.contains('(');
    let named = |t: &str| t.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).any(|w| w == local);
    // a type that hands out the enum's values and nothing keyed or shaped by it: the enum itself, an array of it or a
    // `Promise` of either, in a union with types that don't name it (`Record<Unit, number>` - a key consumers read -
    // or a template literal isn't)
    let read_only_type = |t: &str| {
        let t: String = t.chars().filter(|c| !c.is_whitespace()).collect();
        if !plain(&t) {
            return false;
        }
        let l = local;
        let forms = [l.to_string(), format!("{l}[]"), format!("Array<{l}>"), format!("ReadonlyArray<{l}>"), format!("readonly{l}[]")];
        split_top(&t, '|').into_iter().map(|p| unwrap_parens(p.trim()).to_string()).all(|p| {
            if !named(&p) {
                return true;
            }
            let inner = p.strip_prefix("Promise<").and_then(|x| x.strip_suffix('>')).unwrap_or(&p);
            forms.iter().any(|f| f == inner)
        })
    };
    let string_valued = |m: &ApiMember| m.signature.split_once('=').is_some_and(|(_, v)| {
        let v = v.trim();
        (v.starts_with('\'') && v.ends_with('\'')) || (v.starts_with('"') && v.ends_with('"')) || (v.starts_with('`') && v.ends_with('`') && !v.contains("${"))
    });
    let enums: Vec<&ApiItem> = all_declarations(before, now).filter(|i| i.name == local && i.kind == "enum").collect();
    if enums.is_empty() || enums.iter().any(|e| e.members.is_empty() || !e.members.iter().all(string_valued)) {
        return false;
    }
    let mut seen = false;
    for i in all_declarations(before, now) {
        if i.name == local && i.kind == "enum" {
            continue;
        }
        if !item_words(i).contains(local) {
            continue;
        }
        let text = std::iter::once(i.signature.as_str()).chain(i.members.iter().map(|m| m.signature.as_str())).collect::<Vec<_>>().join("\n");
        // (named as `typeof`, or by a parameter's default value - `u = Unit.A` takes a `Unit`)
        if text.contains(&format!("typeof {local}")) || i.refs.iter().any(|r| r == local) {
            return false;
        }
        let ok = match i.kind.as_str() {
            "function" => {
                let sigs: Vec<&str> = std::iter::once(i.signature.as_str()).chain(i.members.iter().filter(|m| m.kind == "overload").map(|m| m.signature.as_str())).collect();
                sigs.iter().all(|s| match callable(s) {
                    // (the head as written - a constraint `<T extends Unit>` among its words)
                    Some((_, params, ret)) => {
                        let line = one_line(s);
                        let head = line.split('(').next().unwrap_or(&line);
                        !named(head) && params.iter().all(|p| !named(&p.ty) && !named(&p.name)) && read_only_type(&ret)
                    }
                    None => false,
                })
            }
            "variable" => one_line(&i.signature).split_once(':').is_some_and(|(_, t)| read_only_type(t)),
            _ => false,
        };
        if !ok {
            return false;
        }
        seen = true;
    }
    seen
}

/// An entry point named internal (`./internal`, `./utilities/internal`): not consumer API.
fn internal_entry(sub: &str) -> bool {
    sub.split('/').any(|seg| seg == "internal" || seg == "_internal" || seg == "__internal")
}

/// A snapped version's files (from the scope's objects) written into `dir`; its main file. A file whose object the
/// scope doesn't have (or can't read) is an error: the version read without it would lose its exports - read as
/// removed, a wrong verdict.
fn write_version(repo: &crate::repo::Repository, v: &crate::models::Version, dir: &Path) -> Result<String> {
    let main = v.value["mainFile"].as_str().ok_or_else(|| anyhow::anyhow!("version {} has no main file", v.hash))?.to_string();
    let _ = std::fs::remove_dir_all(dir);
    for f in v.value["files"].as_array().into_iter().flatten() {
        let (Some(rel), Some(hash)) = (f["relativePath"].as_str(), f["file"].as_str()) else { continue };
        let obj = match repo.load(hash) {
            Ok(Some(obj)) => obj,
            Ok(None) => anyhow::bail!("{rel} of version {} is missing from the local scope (object {hash}): {BIT} import fetches it", &v.hash[..v.hash.len().min(9)]),
            Err(e) => anyhow::bail!("{rel} of version {} couldn't be read (object {hash}): {e:#}", &v.hash[..v.hash.len().min(9)]),
        };
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, &obj.body);
    }
    // a package's package.json isn't one of its files (Bit generates it): the fields it carries are in the pkg
    // config. Its `exports` subpaths are entry points, so without them every subpath reads as added since the
    // version, on every release
    if !dir.join("package.json").is_file() {
        let pkg = v.value["extensions"].as_array().into_iter().flatten().find(|e| crate::models::ext_id(e).as_deref() == Some("teambit.pkg/pkg"));
        if let Some(pj) = pkg.map(|e| &e["config"]["packageJson"]).filter(|p| p.is_object()) {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(dir.join("package.json"), serde_json::to_vec_pretty(pj).unwrap_or_default());
        }
    }
    Ok(main)
}

/// The API of a snapped version: its files in a scratch directory, extracted.
pub fn version_api(repo: &crate::repo::Repository, id: &str, v: &crate::models::Version) -> Result<PackageApi> {
    let dir = std::env::temp_dir().join(format!("bitx-api-{}-{}", std::process::id(), &v.hash[..v.hash.len().min(16)]));
    let main = write_version(repo, v, &dir);
    let api = main.map(|main| package_api(id, &dir, &main));
    let _ = std::fs::remove_dir_all(&dir);
    api
}

/// The API changes of the workspace's components with changes of their own (new ones have no API to compare),
/// by id - with the workspace's TypeScript judging the type changes when `typescript` and it's installed. What
/// `bitx tag` and the CI runs read before snapping or tagging (afterwards there's nothing to compare).
pub fn changed_components(ws: &crate::workspace::Workspace, typescript: bool) -> std::collections::BTreeMap<crate::models::ComponentId, Vec<ApiChange>> {
    changed_components_with_pass(ws, typescript).0
}

/// `changed_components`, with what the TypeScript pass did (and the exports left to inference it couldn't compare)
/// (A failure to work them out is in the pass's `api_error`, the map empty: never read as "no API change".)
pub fn changed_components_with_pass(ws: &crate::workspace::Workspace, typescript: bool) -> (std::collections::BTreeMap<crate::models::ComponentId, Vec<ApiChange>>, TypesPass) {
    let failed = |why: String| (Default::default(), TypesPass { api_error: Some(why), ..Default::default() });
    let report = match crate::status::status(ws) {
        Ok(r) => r.with_api(ws),
        Err(e) => return failed(format!("{e:#}")),
    };
    let api = match (report.api, report.api_error) {
        (Some(api), _) => api,
        (None, why) => return failed(why.unwrap_or_else(|| "the API changes couldn't be worked out".into())),
    };
    let mut list: Vec<(crate::models::ComponentId, Option<Vec<ApiChange>>)> = api.into_iter().map(|(id, c)| (id, Some(c))).collect();
    let pass = if typescript { refine_with_typescript(ws, &mut list) } else { TypesPass::default() };
    (list.into_iter().filter_map(|(id, c)| c.filter(|c| !c.is_empty()).map(|c| (id, c))).collect(), pass)
}

/// The API changes of the workspace components without changes of their own that depend (directly or through other
/// workspace components) on one whose files changed: what a tag auto-tags along. Each one's exports are compared
/// through the workspace's TypeScript between its version, reading its changed dependencies at their versions too,
/// and now - a type it names from a dependency that narrowed narrows its own API, its text the same
/// (`tooltip?: Omit<TooltipProps, …>` when TooltipProps narrowed). What `bitx tag` and `ci merge` bump an auto-tagged
/// dependent by. Those whose API reads the same aren't in the map. Without TypeScript (or the workspace installed)
/// nothing can be compared: the pass's `skipped` says why. `seeds`: the changed components to start from - those
/// whose own API changed (None: every component whose files changed); a change that leaves a component's API as it
/// was (a default value, an implementation) can't change its dependents' types. `own`: the changed components' own
/// API changes as `changed_components_with_pass` read them (one whose API didn't change absent) and its pass - with
/// them, a dependent whose changed dependencies all either only added exports (`additions_only`) or didn't change
/// their API isn't compared (no old versions written, no TypeScript): nothing its types name changed, and an export
/// added can't be named by a version that didn't have it - unless its code (or a package it reaches) reads a
/// workspace package as a whole module (`import * as x`), whose type does grow; that one is compared. (A changed
/// component the pass couldn't fully compare - uncompared, failed, read in part - keeps its dependents compared.)
pub fn dependent_changes(ws: &crate::workspace::Workspace, seeds: Option<&HashSet<crate::models::ComponentId>>, own: Option<(&std::collections::BTreeMap<crate::models::ComponentId, Vec<ApiChange>>, &TypesPass)>) -> (std::collections::BTreeMap<crate::models::ComponentId, Vec<ApiChange>>, TypesPass) {
    let report = match crate::status::status(ws) {
        Ok(r) => r,
        Err(e) => return (Default::default(), TypesPass { api_error: Some(format!("{e:#}")), ..Default::default() }),
    };
    let changed: HashSet<&crate::models::ComponentId> = report.components.iter().filter(|c| c.files_modified() && !c.is_new).map(|c| &c.id).collect();
    let starts: HashSet<&crate::models::ComponentId> = changed.iter().copied().filter(|id| seeds.is_none_or(|s| s.contains(*id))).collect();
    if starts.is_empty() {
        return Default::default();
    }
    // the dependents, transitively (what a tag takes along: versioned, unchanged themselves)
    let mut reached: HashSet<&crate::models::ComponentId> = starts.clone();
    loop {
        let before = reached.len();
        for c in &report.components {
            if !reached.contains(&c.id) && !c.is_new && !c.local_only && !c.version.is_empty() && c.fs_component_deps.iter().any(|d| reached.contains(d)) {
                reached.insert(&c.id);
            }
        }
        if reached.len() == before {
            break;
        }
    }
    let mut list: Vec<(crate::models::ComponentId, Option<Vec<ApiChange>>)> =
        report.components.iter().filter(|c| reached.contains(&c.id) && !changed.contains(&c.id) && !c.has_own_changes()).map(|c| (c.id.clone(), Some(Vec::new()))).collect();
    if list.is_empty() {
        return Default::default();
    }
    crate::progress::log(&format!("api types: comparing {} dependent(s) through their changed dependencies", list.len()));
    // the changed components no dependent's types can have changed through: their API the same, or only exports added
    let settled: HashSet<crate::models::ComponentId> = match own {
        Some((api, own_pass)) if own_pass.api_error.is_none() => {
            let id_in = |id: &str| own_pass.uncompared.contains_key(id) || own_pass.partial.contains_key(id) || own_pass.failed.contains(id) || own_pass.pending.contains(id);
            let candidates: Vec<&crate::models::ComponentId> = changed.iter().copied().filter(|id| !id_in(&id.to_string()) && api.get(*id).is_none_or(|c| c.is_empty() || additions_only(c))).collect();
            // (each read without a problem, now and at its version: a file that couldn't be read, or an API read in part,
            // may hide what changed)
            match (ws.bitmap(), crate::repo::Repository::open(&ws.scope_path)) {
                (Ok(bitmap), Ok(repo)) => {
                    use rayon::prelude::*;
                    candidates
                        .par_iter()
                        .filter(|id| {
                            let Some(e) = bitmap.entries.iter().find(|e| e.id() == ***id) else { return false };
                            let now = package_api(&id.to_string(), &ws.root.join(e.root_dir()), e.main_file());
                            let before = crate::models::ModelComponent::load(&repo, id)
                                .ok()
                                .flatten()
                                .and_then(|m| m.resolve(e.version()))
                                .and_then(|h| crate::models::Version::load(&repo, &h).ok().flatten())
                                .and_then(|v| cached_version_api(&repo, &ws.scope_path, &id.to_string(), &v).ok());
                            now.problems.is_empty() && before.is_some_and(|b| b.problems.is_empty())
                        })
                        .map(|id| (*id).clone())
                        .collect()
                }
                _ => HashSet::new(),
            }
        }
        _ => HashSet::new(),
    };
    let pass = refine_with(ws, &mut list, true, Judge::Run, &mut |_, _| {}, &settled);
    crate::progress::log("api types: dependents compared");
    if debug_enabled() {
        debug_record("dependents", &(list.iter().map(|(id, c)| (id.to_string(), c)).collect::<Vec<_>>(), &pass));
    }
    (list.into_iter().filter_map(|(id, c)| c.filter(|c| !c.is_empty()).map(|c| (id, c))).collect(), pass)
}

/// Whether every change listed is to internal API (`@internal`, a `_` member's type): nothing for consumers - not
/// "API changed"
pub fn only_internal(changes: &[ApiChange]) -> bool {
    !changes.is_empty() && changes.iter().all(|c| c.verdict == INTERNAL)
}

/// One line for a component's API changes: the verdict and its most severe change, `breaking: \`b\` export
/// removed (+2 more)`.
pub fn summary_line(changes: &[ApiChange]) -> Option<String> {
    let worst = changes.iter().max_by_key(|c| verdict_rank(&c.verdict))?;
    let what = worst.reason.clone().unwrap_or_else(|| format!("{} {}", worst.kind, worst.change));
    let n = changes.len();
    Some(format!("{}: `{}` {what}{}", worst.verdict, worst.name, if n > 1 { format!(" (+{} more)", n - 1) } else { String::new() }))
}

const TYPES_SCRIPT: &str = include_str!("api_types.js");

/// What the TypeScript pass over a diff did.
#[derive(Debug, Default, Clone, Serialize)]
pub struct TypesPass {
    /// the workspace's TypeScript judged the changes syntax couldn't
    pub ran: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// changes TypeScript gave a verdict
    pub refined: usize,
    /// why it didn't run, or what failed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// exports whose types are left to inference that couldn't be compared (TypeScript didn't run, or couldn't
    /// resolve them), by component: a change behind them can't be seen
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub uncompared: std::collections::BTreeMap<String, Vec<String>>,
    /// components whose API was read only in part (`NOT_FULLY_ANALYSED`: the extractor's budget ran out), and why:
    /// their verdicts are syntax's, what they inherit from bases left unread reviewed
    #[serde(rename = "notFullyAnalysed", skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub partial: std::collections::BTreeMap<String, String>,
    /// components TypeScript failed on (their changes keep syntax's verdicts, in `partial` too): not cached
    #[serde(skip)]
    pub failed: std::collections::BTreeSet<String>,
    /// `refine_reviews_cached`: the components with a change to review the cache had no TypeScript verdict for - their
    /// verdicts are syntax's until TypeScript judges them (`refine_reviews_for_cache`)
    #[serde(skip)]
    pub pending: std::collections::BTreeSet<String>,
    /// the API changes couldn't be worked out at all (status failed, a version couldn't be read): what was found is
    /// nothing, and that isn't "no API change" - a tag or merge bumping by the API stops, a report says it
    #[serde(rename = "apiError", skip_serializing_if = "Option::is_none")]
    pub api_error: Option<String>,
}

/// The nearest tsconfig.json from `dir` up to `root`.
fn tsconfig_above(root: &Path, dir: &Path) -> Option<PathBuf> {
    let mut d = Some(dir);
    while let Some(cur) = d {
        if cur.join("tsconfig.json").is_file() {
            return Some(cur.join("tsconfig.json"));
        }
        if cur == root {
            break;
        }
        d = cur.parent();
    }
    None
}

/// The changes syntax left to `review`, judged by the workspace's own TypeScript (its assignability, both
/// ways): a type that's the same, one that still fits where the old one was used, or one that doesn't - and the
/// exports left to inference compared through the types TypeScript infers for them. Needs node and the workspace
/// installed; without them the syntax verdicts stand, and the pass says why. What `bitx api --diff` runs.
pub fn refine_with_typescript(ws: &crate::workspace::Workspace, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)]) -> TypesPass {
    let pass = refine(ws, changes, true, Judge::Run, &mut |_, _| {});
    if debug_enabled() {
        debug_record("typescript", &(changes.iter().map(|(id, c)| (id.to_string(), c)).collect::<Vec<_>>(), &pass));
    }
    pass
}

/// `refine_with_typescript` for `bitx status`: the same verdicts for the changes syntax left to review, but only for
/// the components that have one (no inferred exports probed: a component whose syntax verdict is settled costs
/// nothing), and from the cache when nothing that decides them changed since the last run.
pub fn refine_reviews_with_typescript(ws: &crate::workspace::Workspace, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)]) -> TypesPass {
    refine(ws, changes, false, Judge::Run, &mut |_, _| {})
}

/// `refine_reviews_with_typescript` without TypeScript: the verdicts the cache has (an earlier run judged them, nothing
/// that decides them changed since), syntax's for the rest - those components in the pass's `pending`, for
/// `refine_reviews_for_cache` to judge behind the command. What `bitx status` shows: it never waits for TypeScript.
pub fn refine_reviews_cached(ws: &crate::workspace::Workspace, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)]) -> TypesPass {
    refine(ws, changes, false, Judge::CachedOnly, &mut |_, _| {})
}

/// `refine_reviews_with_typescript`, for the cache: what `refine_reviews_cached` left pending judged and cached - and
/// what TypeScript couldn't judge (it failed, timed out, a version couldn't be written) marked as tried, so the next
/// status doesn't start it again on the same workspace state.
pub fn refine_reviews_for_cache(ws: &crate::workspace::Workspace, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)]) -> TypesPass {
    refine(ws, changes, false, Judge::Refresh, &mut |_, _| {})
}

/// How `refine` gets the verdicts it has no cached one for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Judge {
    /// the workspace's TypeScript judges them
    Run,
    /// not at all: syntax's stand, the components listed as pending
    CachedOnly,
    /// TypeScript judges them, and what it couldn't is marked as tried (`TRIED_DIR`)
    Refresh,
}

/// Under the cached verdicts' directory: the keys TypeScript was run for in the background and couldn't judge - not
/// pending for `refine_reviews_cached` (a status doesn't restart a run that fails), still judged by a tag.
const TRIED_DIR: &str = "tried";

/// The verdicts as they stand before TypeScript runs, and the components it's about to judge (`refine_reviews_live`).
pub type BeforeJudging<'a> = dyn FnMut(&std::collections::BTreeMap<crate::models::ComponentId, Vec<ApiChange>>, &std::collections::BTreeSet<crate::models::ComponentId>) + 'a;

/// `refine_reviews_with_typescript`, telling `before_judging` - once the cached verdicts are in and before TypeScript
/// starts on the rest - each component's changes as they stand (cached verdicts, else syntax's) and which components
/// TypeScript is about to judge: what a terminal shows while it runs. Not called when there's nothing to judge. The
/// verdicts it ends with are `refine_reviews_with_typescript`'s.
pub fn refine_reviews_live(ws: &crate::workspace::Workspace, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)], before_judging: &mut BeforeJudging) -> TypesPass {
    refine(ws, changes, false, Judge::Run, before_judging)
}

/// What a component's TypeScript verdicts were, cached under `<scope>/cache/api-types/`.
#[derive(Serialize, Deserialize)]
struct JudgedEntry {
    version: String,
    changes: Vec<ApiChange>,
    #[serde(default)]
    uncompared: Vec<String>,
}

/// Everything in the workspace a TypeScript verdict can depend on, fingerprinted: the components' files TypeScript
/// can read (code, declarations and JSON - not their styles, docs or linter configs), by content - an edit anywhere,
/// a dependency's included, is a new fingerprint, a rewrite to the same content isn't (an install rewriting the
/// components' generated configs) - `.bitmap` (the versions compared against), the lockfiles and configs that decide
/// what's installed, and the TypeScript it runs. Contents come through the workspace's stat cache: a file whose stat
/// didn't change isn't read again.
fn types_fingerprint(ws: &crate::workspace::Workspace, bitmap: &crate::workspace::BitMap, probes: bool) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(TYPES_SCRIPT.as_bytes());
    h.update(format!("{API_CACHE_VERSION}\0{}\0{probes}\0", crate::workspace::stat_cache::build_stamp()).as_bytes());
    for f in [".bitmap", "bit.lock", "pnpm-lock.yaml", "package-lock.json", "yarn.lock", "package.json", "tsconfig.json", "workspace.jsonc", "node_modules/typescript/package.json"] {
        h.update(f.as_bytes());
        h.update(std::fs::read(ws.root.join(f)).unwrap_or_default());
    }
    let cache = if ws.scope_path.is_dir() {
        crate::workspace::stat_cache::StatCache::load(ws.scope_path.join("cache").join("nbit").join("stat-cache"))
    } else {
        crate::workspace::stat_cache::StatCache::disabled()
    };
    // what TypeScript reads: code and declarations, and JSON (package.json, tsconfig.json, an imported .json) - a
    // dotfile (.eslintrc.json, .prettierrc.json) isn't imported
    let read_by_typescript = |p: &Path| is_code(p) || (p.extension().is_some_and(|e| e == "json") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')));
    fn walk(dir: &Path, out: &mut Vec<PathBuf>, wanted: &(dyn Fn(&Path) -> bool + Sync)) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let name = e.file_name();
            if matches!(name.to_str(), Some("node_modules" | "dist" | ".git")) {
                continue;
            }
            let path = e.path();
            // (a link followed, as reading its metadata does)
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir() || (t.is_symlink() && path.is_dir()));
            if is_dir {
                walk(&path, out, wanted);
            } else if wanted(&path) {
                out.push(path);
            }
        }
    }
    let mut dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    dirs.sort();
    dirs.dedup();
    // (the components walked in parallel: on a large workspace, listing their directories is most of the time)
    use rayon::prelude::*;
    let mut files: Vec<PathBuf> = dirs
        .par_iter()
        .flat_map_iter(|d| {
            let mut out = Vec::new();
            walk(&ws.root.join(d), &mut out, &read_by_typescript);
            out
        })
        .collect();
    files.sort();
    files.dedup();
    // each file's content hash, the unchanged ones from the stat cache (in parallel: a stat each)
    let hashed: Vec<(String, String)> = files
        .par_iter()
        .map(|path| {
            let rel = path.strip_prefix(&ws.root).unwrap_or(path).to_string_lossy().replace('\\', "/");
            let content = cache.hash(&rel, path).unwrap_or_default();
            (rel, content)
        })
        .collect();
    for (rel, content) in hashed {
        h.update(format!("{rel}\0{content}\0").as_bytes());
    }
    let _ = cache.save();
    format!("{:x}", h.finalize())
}

/// The cached verdicts in `dir`, by key (none under `BITX_NO_CACHE=1`)
fn read_judged(dir: &Path, key: &str) -> Option<JudgedEntry> {
    if crate::workspace::stat_cache::no_cache() {
        return None;
    }
    serde_json::from_slice(&std::fs::read(dir.join(format!("{key}.json"))).ok()?).ok()
}

/// Caches `entry` under `key` in `dir` (`prune_judged` drops the stale ones, once a run)
fn write_judged(dir: &Path, key: &str, entry: &JudgedEntry) {
    if crate::workspace::stat_cache::no_cache() || std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let file = dir.join(format!("{key}.json"));
    let tmp = file.with_extension(format!("tmp-{}", std::process::id()));
    if std::fs::write(&tmp, serde_json::to_vec(entry).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}

/// Drops the cached verdicts in `dir` not used for a week (every edit makes new keys)
fn prune_judged(dir: &Path) {
    if crate::workspace::stat_cache::no_cache() {
        return;
    }
    let week = std::time::Duration::from_secs(7 * 24 * 3600);
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age > week) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The old trees of a run (`write_old_trees`) out of the way: moved aside at once, and removed - with what earlier runs
/// left aside (one that ended first) - while the command goes on.
fn remove_old_trees(cache: &Path) {
    let Some(parent) = cache.parent() else { return };
    let aside = parent.join(format!(".removed-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)));
    if std::fs::rename(cache, &aside).is_err() {
        let _ = std::fs::remove_dir_all(cache);
        return;
    }
    let parent = parent.to_path_buf();
    std::thread::spawn(move || {
        for e in std::fs::read_dir(&parent).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(".removed-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    });
}

/// A component TypeScript is to judge (`refine`): its changes, its directory, its current API and the changed workspace
/// packages its old version imports (read before its old version is written), and its version.
struct Todo<'a> {
    id: &'a crate::models::ComponentId,
    e: &'a crate::workspace::BitMapEntry,
    list: &'a Vec<ApiChange>,
    new_dir: PathBuf,
    now: Option<PackageApi>,
    deps: Option<Vec<(String, crate::models::Version)>>,
    v: crate::models::Version,
}

/// A component's old version as written for TypeScript (`write_old_trees`).
enum OldTree {
    /// its tree's root, its directory there, its API read there, the changed packages it imports whose versions
    /// couldn't be written (name, why), and how long writing and reading it took
    Written { root: PathBuf, dir: PathBuf, api: PackageApi, dep_errors: Vec<(String, String)>, took: std::time::Duration },
    /// its own version couldn't be written: why
    Unwritten(String),
}

/// The old versions of the components to judge, written under `cache` for TypeScript to read beside the workspace:
/// one tree for all of them - each at its directory, and each changed workspace package they import written once,
/// under the tree's node_modules (an old tree's copy resolves its imports to the old versions next to it, not to the
/// edited files), not once per component that imports it. (A component whose directory nests in another's gets a
/// tree of its own: one version's files would land in the other's.) Written, and each one's API read, in parallel.
fn write_old_trees(repo: &crate::repo::Repository, packages: &WorkspacePackages, cache: &Path, todo: &[Todo]) -> Vec<OldTree> {
    use rayon::prelude::*;
    let shared = cache.join("shared");
    let roots: Vec<PathBuf> = todo
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let dir = Path::new(t.e.root_dir());
            let nests = todo.iter().enumerate().any(|(j, o)| j != i && (Path::new(o.e.root_dir()).starts_with(dir) || dir.starts_with(o.e.root_dir())));
            if nests {
                cache.join(&t.v.hash[..t.v.hash.len().min(16)])
            } else {
                shared.clone()
            }
        })
        .collect();
    // each tree's changed packages, once: (root, name) → version
    let mut wanted: std::collections::BTreeMap<(PathBuf, String), &crate::models::Version> = std::collections::BTreeMap::new();
    for (t, root) in todo.iter().zip(&roots) {
        for (name, dv) in t.deps.iter().flatten() {
            wanted.entry((root.clone(), name.clone())).or_insert(dv);
        }
    }
    let written: HashMap<(PathBuf, String), std::result::Result<PathBuf, String>> = wanted
        .par_iter()
        .map(|((root, name), dv)| {
            let dir = root.join("node_modules").join(name);
            let r = write_version(repo, dv, &dir).map(|main| {
                before_package_json(&dir, name, &main);
                dir
            });
            ((root.clone(), name.clone()), r.map_err(|e| format!("{e:#}")))
        })
        .collect();
    // each tree's written packages, by name
    let mut by_root: HashMap<PathBuf, HashMap<String, PathBuf>> = HashMap::new();
    for ((root, name), r) in &written {
        if let Ok(dir) = r {
            by_root.entry(root.clone()).or_default().insert(name.clone(), dir.clone());
        }
    }
    // (each one's own imports resolve as the workspace's copy of it resolves them - the old versions of the others
    // in their place: a package with node_modules of its own gets the same links. One without finds the others where
    // the workspace's copy finds them, up the tree - in the tree's node_modules, before the workspace's)
    let mirrors: Vec<(&HashMap<String, PathBuf>, &String, &PathBuf, PathBuf)> = by_root
        .values()
        .flat_map(|w| w.iter().filter_map(move |(n, d)| packages.dirs.iter().find(|(pn, _)| pn == n).map(|(_, pdir)| (w, n, d, pdir.join("node_modules")))))
        .filter(|(_, _, _, own)| own.is_dir())
        .collect();
    mirrors.par_iter().for_each(|(w, name, dir, own)| {
        let others: HashMap<String, PathBuf> = w.iter().filter(|(n, _)| n != name).map(|(n, d)| (n.clone(), d.clone())).collect();
        mirror_node_modules(own, &dir.join("node_modules"), &others);
    });
    let none = HashMap::new();
    todo.par_iter()
        .zip(roots.par_iter())
        .map(|(t, root)| {
            let started = std::time::Instant::now();
            let dir = root.join(t.e.root_dir());
            let main = match write_version(repo, &t.v, &dir) {
                Ok(m) => m,
                Err(e) => return OldTree::Unwritten(format!("{e:#}")),
            };
            let tree = by_root.get(root).unwrap_or(&none);
            // a package with node_modules of its own (pnpm's isolated layout): the old tree gets the same links, the old
            // versions of the changed imports in their place
            if t.new_dir.join("node_modules").is_dir() {
                mirror_node_modules(&t.new_dir.join("node_modules"), &dir.join("node_modules"), tree);
            }
            let dep_errors: Vec<(String, String)> = t.deps.iter().flatten().filter_map(|(name, _)| written.get(&(root.clone(), name.clone())).and_then(|r| r.as_ref().err()).map(|e| (name.clone(), e.clone()))).collect();
            let api = package_api(&t.id.to_string(), &dir, &main);
            OldTree::Written { root: root.clone(), dir, api, dep_errors, took: started.elapsed() }
        })
        .collect()
}

fn refine(ws: &crate::workspace::Workspace, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)], probes: bool, judge: Judge, before_judging: &mut BeforeJudging) -> TypesPass {
    refine_with(ws, changes, probes, judge, before_judging, &HashSet::new())
}

/// `refine`, a component with no changes of its own (a dependent) left uncompared when every changed workspace
/// package it imports is one of `settled`'s - changed components whose API didn't change, or only gained exports
/// (`dependent_changes`) - and it reads none as a whole module.
fn refine_with(ws: &crate::workspace::Workspace, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)], probes: bool, judge: Judge, before_judging: &mut BeforeJudging, settled: &HashSet<crate::models::ComponentId>) -> TypesPass {
    if changes.iter().all(|(_, c)| c.is_none()) {
        return TypesPass::default();
    }
    // status: only the components with a change to review go to TypeScript
    if !probes && !changes.iter().any(|(_, c)| c.as_ref().is_some_and(|l| l.iter().any(|x| x.verdict == REVIEW))) {
        return TypesPass::default();
    }
    let modules = ws.root.join("node_modules");
    let (Ok(bitmap), Ok(repo)) = (ws.bitmap(), crate::repo::Repository::open(&ws.scope_path)) else {
        return TypesPass { skipped: Some("the workspace couldn't be read".into()), ..Default::default() };
    };
    // the old versions under node_modules, so their imports resolve like the workspace's (this run's own directory:
    // another bitx may be judging at the same time)
    let cache = modules.join(".cache").join("bitx-api").join(std::process::id().to_string());
    // the verdicts of an earlier run, when nothing that decides them changed since
    let judged_dir = ws.scope_path.join("cache").join("api-types");
    let fingerprint = modules.is_dir().then(|| types_fingerprint(ws, &bitmap, probes));
    let mut hits: std::collections::BTreeMap<String, JudgedEntry> = std::collections::BTreeMap::new();
    let mut keys: Vec<(String, String, Vec<ApiChange>)> = Vec::new();
    let mut items = Vec::new();
    let mut by_id: std::collections::BTreeMap<String, Vec<ApiChange>> = std::collections::BTreeMap::new();
    // without the workspace installed: the exports left to inference can't be compared - said, not hidden
    let mut not_installed: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
    // the workspace's component packages, and which of them differ from their versions (each checked once)
    let packages = workspace_packages_at(&ws.root, &bitmap.entries);
    let mut modified_memo = ImportsMemo::default();
    // `settled`'s package names (`modified_imports` names the changed packages)
    let settled_packages: HashSet<String> = settled
        .iter()
        .filter_map(|id| bitmap.entries.iter().find(|e| e.id() == *id))
        .filter_map(|e| packages.dirs.iter().find(|(_, d)| *d == ws.root.join(e.root_dir())).map(|(n, _)| n.clone()))
        .collect();
    // (the dependents left uncompared that way)
    let mut not_compared = 0usize;
    // components whose old version (or a dependency's) couldn't be written: compared by syntax alone, and said
    let mut unwritten: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    // first what decides each component's verdicts, and whether an earlier run judged them already (cheap); then, for
    // the rest, their old versions written and read, and TypeScript run over them (what takes the time)
    let mut todo: Vec<Todo> = Vec::new();
    // (with probes, each one's current API - read in parallel: a parse of its files each)
    let started = std::time::Instant::now();
    let mut nows: HashMap<&crate::models::ComponentId, PackageApi> = if probes {
        use rayon::prelude::*;
        changes
            .par_iter()
            .filter_map(|(id, c)| c.as_ref().map(|_| id))
            .filter_map(|id| bitmap.entries.iter().find(|e| e.id() == *id).map(|e| (id, package_api(&id.to_string(), &ws.root.join(e.root_dir()), e.main_file()))))
            .collect()
    } else {
        HashMap::new()
    };
    if probes {
        crate::progress::log(&format!("api types: {} current APIs read in {:?}", nows.len(), started.elapsed()));
    }
    // (what the ones compared through their imports alone import, and those packages' versions - what the loop below
    // asks for them - read ahead in parallel; every dependent's, when one may be left uncompared through them)
    let early: Vec<PathBuf> = changes
        .iter()
        .filter(|(id, c)| c.as_ref().is_some_and(|l| !l.iter().any(|x| x.verdict == REVIEW)) && (nows.get(id).is_some_and(|now| inferred_names(now).is_empty()) || (!settled_packages.is_empty() && c.as_ref().is_some_and(|l| l.is_empty()))))
        .filter_map(|(id, _)| bitmap.entries.iter().find(|e| e.id() == *id).map(|e| ws.root.join(e.root_dir())))
        .collect();
    if !early.is_empty() {
        let started = std::time::Instant::now();
        prefetch_imports(&repo, &bitmap, &packages, early, &mut modified_memo);
        crate::progress::log(&format!("api types: their imports and those packages' versions read in {:?}", started.elapsed()));
    }
    for (id, list) in changes.iter().filter_map(|(id, c)| c.as_ref().map(|c| (id, c))) {
        // (an internal declaration changed - `_Opts` narrowed - is compared too: a public export naming it, its text the
        // same, changed with it)
        let has_review = list.iter().any(|x| x.verdict == REVIEW || (probes && x.verdict == INTERNAL));
        if !probes && !has_review {
            continue;
        }
        let Some(e) = bitmap.entries.iter().find(|e| e.id() == *id) else { continue };
        let new_dir = ws.root.join(e.root_dir());
        let now = if probes { nows.remove(id) } else { None };
        let has_inferred = now.as_ref().is_some_and(|now| !inferred_names(now).is_empty());
        // the workspace components it imports that changed since their versions: its own types may have changed
        // through theirs, its text the same (`tooltip?: Omit<TooltipProps, …>` when TooltipProps narrowed) - here
        // only when they're all there is to compare, else once it's judged (a cached verdict doesn't need them)
        let deps = (!has_review && !has_inferred).then(|| modified_imports(&repo, &bitmap, &packages, &new_dir, &mut modified_memo));
        if deps.as_ref().is_some_and(|d| d.is_empty()) {
            continue;
        }
        // a dependent (no changes of its own) whose changed dependencies all only added exports or kept their API:
        // none of its types can name what was added, nor anything that changed - nothing to compare (what TypeScript
        // would find the same), unless it reads one of them as a whole module, whose type grew
        if list.is_empty() && fingerprint.is_some() && !settled_packages.is_empty() {
            let reached = match &deps {
                Some(d) => d.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
                None => modified_imports(&repo, &bitmap, &packages, &new_dir, &mut modified_memo).into_iter().map(|(n, _)| n).collect(),
            };
            // (the ones whose files changed: the others come along unchanged, reaching one of them)
            let through: Vec<&String> = reached.iter().filter(|n| modified_memo.versions.get(*n).is_some_and(|v| v.as_ref().is_some_and(|(_, differs)| *differs))).collect();
            if !through.is_empty() && through.iter().all(|n| settled_packages.contains(*n)) && !reads_a_module_whole(&packages, &new_dir, &mut modified_memo) {
                not_compared += 1;
                continue;
            }
        }
        let Some(v) = crate::models::ModelComponent::load(&repo, id)
            .ok()
            .flatten()
            .and_then(|m| m.resolve(e.version()))
            .filter(|_| !e.version().is_empty())
            .and_then(|h| crate::models::Version::load(&repo, &h).ok().flatten())
        else {
            continue;
        };
        let Some(fingerprint) = &fingerprint else {
            if has_inferred {
                not_installed.insert(id.to_string(), now.as_ref().map(inferred_names).unwrap_or_default());
            }
            continue;
        };
        let key = {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(format!("{fingerprint}\0{id}\0{}\0{}", v.hash, serde_json::to_string(list).unwrap_or_default()).as_bytes()))
        };
        if let Some(entry) = read_judged(&judged_dir, &key) {
            hits.insert(id.to_string(), entry);
            continue;
        }
        // (a background run that couldn't judge it: syntax's verdict stands for status, not tried again)
        if judge == Judge::CachedOnly && !crate::workspace::stat_cache::no_cache() && judged_dir.join(TRIED_DIR).join(&key).is_file() {
            continue;
        }
        keys.push((id.to_string(), key, list.clone()));
        todo.push(Todo { id, e, list, new_dir, now, deps, v });
    }
    if not_compared > 0 {
        crate::progress::log(&format!("api types: {not_compared} dependent(s) not compared: their changed dependencies only added exports or kept their API"));
    }
    if !todo.is_empty() {
        let standing: std::collections::BTreeMap<crate::models::ComponentId, Vec<ApiChange>> = changes
            .iter()
            .filter_map(|(id, c)| {
                let c = c.as_ref()?;
                Some((id.clone(), hits.get(&id.to_string()).map(|h| h.changes.clone()).unwrap_or_else(|| c.iter().filter(|x| !x.probe).cloned().collect())))
            })
            .collect();
        let judging: std::collections::BTreeSet<crate::models::ComponentId> = todo.iter().map(|t| t.id.clone()).collect();
        if judge == Judge::CachedOnly {
            // no TypeScript: the cached verdicts in, syntax's for the rest - which are pending
            crate::progress::log(&format!("api types: {} from the cache, {} pending TypeScript (not run here)", hits.len(), judging.len()));
            let pending = judging.iter().map(|i| i.to_string()).collect();
            drop(todo);
            return TypesPass { pending, ..cached_pass(hits, TypesPass::default(), changes) };
        }
        before_judging(&standing, &judging);
    }
    // each one's current API (read in parallel: a parse of its files each) and the changed workspace packages its old
    // version imports (in order: memoized for the run)
    {
        use rayon::prelude::*;
        todo.par_iter_mut().filter(|t| t.now.is_none()).for_each(|t| t.now = Some(package_api(&t.id.to_string(), &t.new_dir, t.e.main_file())));
    }
    let rest: Vec<PathBuf> = todo.iter().filter(|t| t.deps.is_none()).map(|t| t.new_dir.clone()).collect();
    if !rest.is_empty() {
        prefetch_imports(&repo, &bitmap, &packages, rest, &mut modified_memo);
    }
    for t in todo.iter_mut().filter(|t| t.deps.is_none()) {
        t.deps = Some(modified_imports(&repo, &bitmap, &packages, &t.new_dir, &mut modified_memo));
    }
    let started = std::time::Instant::now();
    let old_trees = write_old_trees(&repo, &packages, &cache, &todo);
    if !todo.is_empty() {
        crate::progress::log(&format!("api types: {} old versions written and read in {:?}", todo.len(), started.elapsed()));
    }
    for (Todo { id, list, new_dir, now, deps, .. }, tree) in todo.into_iter().zip(old_trees) {
        let (now, deps) = (now.unwrap_or_default(), deps.unwrap_or_default());
        let (old_root, old_dir, before) = match tree {
            OldTree::Unwritten(err) => {
                // said, not skipped: the verdict stands on syntax alone
                crate::progress::log(&format!("api types: {id}'s version couldn't be written: {err}"));
                unwritten.insert(id.to_string(), format!("its version couldn't be read: {err}"));
                continue;
            }
            OldTree::Written { root, dir, api, dep_errors, took } => {
                for (name, err) in dep_errors {
                    unwritten.insert(id.to_string(), format!("the version of `{name}` it imports couldn't be read: {err}"));
                }
                if !deps.is_empty() {
                    crate::progress::log(&format!("api types: {id}'s old version imports the old versions of {}", deps.iter().map(|(n, d)| format!("{n} ({})", &d.hash[..d.hash.len().min(8)])).collect::<Vec<_>>().join(", ")));
                }
                crate::progress::log(&format!("api types: old version of {id} written and read in {took:?}"));
                (root, dir, api)
            }
        };
        let mut list = list.clone();
        let mut extra = typescript_probes(&before, &now, &list, probes);
        // every export reading the same, when a component it imports changed: compared through the types it names
        if !deps.is_empty() {
            let via: Vec<&str> = deps.iter().map(|(n, _)| n.as_str()).collect();
            let taken: HashSet<(String, String)> = list.iter().chain(extra.iter()).map(|c| (c.name.clone(), c.kind.clone())).collect();
            extra.extend(import_probes(&before, &now, &taken, &via.join("`, `")));
        }
        list.extend(extra);
        if list.iter().any(|x| x.verdict == REVIEW) {
            items.extend(typescript_items(&ws.root, &old_root, &id.to_string(), &before, &old_dir, &now, &new_dir, &list));
            by_id.insert(id.to_string(), list);
        }
    }
    let t = std::time::Instant::now();
    let n_items = items.len();
    if n_items > 0 {
        crate::progress::phase("comparing types with the workspace's TypeScript".to_string(), 0);
    }
    let mut pass = judge_items(ws, items, &mut by_id);
    crate::progress::log(&format!("api types: TypeScript over {n_items} items in {:?} ({} from the cache)", t.elapsed(), hits.len()));
    remove_old_trees(&cache);
    settle_probes(&mut by_id, &mut pass);
    // (in the background: an edit made while TypeScript read the files isn't cached under the fingerprint taken
    // before it - the next status sees the new one, and judges it again)
    let stale = judge == Judge::Refresh && fingerprint.is_some() && ws.bitmap().ok().map(|b| types_fingerprint(ws, &b, probes)) != fingerprint;
    if stale {
        crate::progress::log("api types: the workspace changed while TypeScript judged it - its verdicts aren't cached");
    }
    if judge == Judge::Refresh && !stale && !crate::workspace::stat_cache::no_cache() {
        // what couldn't be judged (TypeScript failed or didn't run, a version couldn't be written): tried, for status
        let tried = judged_dir.join(TRIED_DIR);
        let judged = pass.ran || (n_items == 0 && pass.skipped.is_none());
        for (id, key, _) in &keys {
            if !judged || pass.failed.contains(id) || unwritten.contains_key(id) {
                let _ = std::fs::create_dir_all(&tried);
                let _ = std::fs::write(tried.join(key), b"");
            }
        }
        prune_judged(&tried);
    }
    // what this run judged, for the next one (not when TypeScript failed: the next run tries again)
    if !stale && (pass.ran || (n_items == 0 && pass.skipped.is_none())) {
        // (not a component TypeScript failed on, or one read in part: the next run tries again)
        for (id, key, original) in keys.into_iter().filter(|(id, _, _)| !pass.failed.contains(id) && !unwritten.contains_key(id)) {
            let entry = JudgedEntry {
                version: pass.version.clone(),
                changes: by_id.get(&id).cloned().unwrap_or_else(|| original.into_iter().filter(|c| !c.probe).collect()),
                uncompared: pass.uncompared.get(&id).cloned().unwrap_or_default(),
            };
            write_judged(&judged_dir, &key, &entry);
        }
        prune_judged(&judged_dir);
    }
    for (id, why) in unwritten {
        pass.partial.entry(id).or_insert(why);
    }
    if !not_installed.is_empty() {
        pass.uncompared.extend(not_installed);
        pass.skipped.get_or_insert_with(|| crate::cmds!("the workspace isn't installed ({BIT} install)").into());
    }
    apply_judged(hits, pass, by_id, changes)
}

/// `apply_judged` with only the cached verdicts (`hits`): what `refine` gives without running TypeScript.
fn cached_pass(hits: std::collections::BTreeMap<String, JudgedEntry>, pass: TypesPass, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)]) -> TypesPass {
    apply_judged(hits, pass, std::collections::BTreeMap::new(), changes)
}

/// The cached verdicts (`hits`) and this run's (`by_id`) given to `changes`, the probes TypeScript didn't settle left out.
fn apply_judged(hits: std::collections::BTreeMap<String, JudgedEntry>, mut pass: TypesPass, mut by_id: std::collections::BTreeMap<String, Vec<ApiChange>>, changes: &mut [(crate::models::ComponentId, Option<Vec<ApiChange>>)]) -> TypesPass {
    for (id, entry) in hits {
        if !entry.version.is_empty() {
            pass.ran = true;
            if pass.version.is_empty() {
                pass.version = entry.version.clone();
            }
        }
        // (a verdict TypeScript gave: counted as this run's)
        pass.refined += entry.changes.iter().filter(|c| c.reason.as_deref().is_some_and(|r| r.contains("(TypeScript)") || r.starts_with("inferred type:"))).count();
        if !entry.uncompared.is_empty() {
            pass.uncompared.insert(id.clone(), entry.uncompared);
        }
        by_id.insert(id, entry.changes);
    }
    for (id, c) in changes.iter_mut() {
        if let Some(list) = c.as_mut() {
            if let Some(judged) = by_id.remove(&id.to_string()) {
                *list = judged;
            } else if pass.uncompared.contains_key(&id.to_string()) || list.iter().any(|x| x.probe) {
                list.retain(|x| !x.probe);
            }
        }
    }
    pass
}

/// The TypeScript worker's input for one component: an item per entry point with changes to review (the main
/// entry, then each `exports` subpath - its changes named `<subpath>:<export>`), each with its old and new entry
/// file. A change goes by its name within the entry, its full name echoed back (`orig`).
pub fn typescript_items(ws_root: &Path, before_root: &Path, id: &str, before: &PackageApi, before_dir: &Path, now: &PackageApi, now_dir: &Path, changes: &[ApiChange]) -> Vec<serde_json::Value> {
    let project = tsconfig_above(ws_root, now_dir);
    // the entry points: (subpath, old file, new file, the new entry's items - for the parents' kinds)
    let mut entries: Vec<(Option<&str>, String, String, &[ApiItem])> = vec![(None, before.main_file.clone(), now.main_file.clone(), &now.items)];
    for n in &now.entries {
        if let Some(b) = before.entries.iter().find(|b| b.subpath == n.subpath) {
            entries.push((Some(n.subpath.as_str()), b.main_file.clone(), n.main_file.clone(), &n.items));
        }
    }
    // (the classes consumers can't subclass: their `protected` members aren't compared)
    let mut sealed: Vec<String> = sealed_local_classes(before, now).into_iter().collect();
    sealed.sort();
    let mut out = Vec::new();
    for (sub, old_file, new_file, items) in entries {
        let kinds: HashMap<&str, &str> = items.iter().map(|i| (i.name.as_str(), i.kind.as_str())).collect();
        let owners: HashMap<&str, Option<&str>> = items.iter().map(|i| (i.name.as_str(), if i.consumer_implemented { Some("consumers") } else if i.implemented { Some("package") } else { None })).collect();
        let review: Vec<serde_json::Value> = changes
            .iter()
            .filter(|c| c.verdict == REVIEW && c.kind != "entry")
            .filter_map(|c| {
                let name = match sub {
                    Some(s) => c.name.strip_prefix(&format!("{s}:"))?,
                    None if c.name.starts_with("./") => return None,
                    None => c.name.as_str(),
                };
                let parent = name.split_once('.').and_then(|(p, _)| kinds.get(p)).filter(|_| !kinds.contains_key(name));
                // who implements the interface a member is in: consumers (their side is judged), the package alone
                // (only reading is), or unknown
                let implemented_by = name.split_once('.').and_then(|(p, _)| owners.get(p)).copied().flatten();
                Some(serde_json::json!({ "name": name, "orig": c.name, "kind": c.kind, "parentKind": parent, "change": c.change, "implementedBy": implemented_by, "probe": c.probe }))
            })
            .collect();
        if !review.is_empty() {
            // (the trees' roots: their paths are left out when the types are compared, and a declaration is in a tree
            // by its file's path - the entry files and the roots in one form, the real one TypeScript resolves the
            // rest to: on Windows a long name, not the temp dir's 8.3 short one, and without the verbatim prefix)
            let real = |p: &Path| crate::platform::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            out.push(serde_json::json!({ "id": id, "project": project, "oldMain": real(&before_dir.join(&old_file)), "newMain": real(&now_dir.join(&new_file)), "oldRoot": real(before_root), "newRoot": real(ws_root), "sealedLocals": sealed, "changes": review }));
        }
    }
    out
}

/// Runs the workspace's TypeScript over `items` (`typescript_items`) and gives each change it judged its verdict, in
/// `changes` (by component id). Needs node and the workspace installed - else nothing changes, and the pass says why.
pub fn judge_items(ws: &crate::workspace::Workspace, items: Vec<serde_json::Value>, changes: &mut std::collections::BTreeMap<String, Vec<ApiChange>>) -> TypesPass {
    let mut pass = TypesPass::default();
    if items.is_empty() {
        // (only a JS/TS package's review is TypeScript's to settle: a crate's, a Python project's or a Java module's
        // isn't helped by installing the workspace)
        let dirs: std::collections::HashMap<String, String> = ws.bitmap().map(|b| b.entries.iter().map(|e| (e.id().to_string(), e.root_dir().to_string())).collect()).unwrap_or_default();
        let typescript_review = changes.iter().any(|(id, cs)| {
            cs.iter().any(|c| c.verdict == REVIEW)
                && dirs.get(id).is_none_or(|d| crate::toolchain::Toolchain::of(&ws.root, &ws.root.join(d)).is_none())
        });
        if typescript_review && !ws.root.join("node_modules").is_dir() {
            pass.skipped = Some(crate::cmds!("the workspace isn't installed ({BIT} install)").into());
        }
        return pass;
    }
    let Some(node) = crate::env_host::node_binary() else {
        pass.skipped = Some("node isn't installed".into());
        return pass;
    };
    let run = || -> Result<serde_json::Value> {
        use std::io::Write;
        let script = std::env::temp_dir().join(format!("bitx-api-types-{}.js", std::process::id()));
        std::fs::write(&script, TYPES_SCRIPT)?;
        let mut child = crate::env_host::node_command(&node)
            .arg(&script)
            .current_dir(&ws.root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        child.stdin.take().expect("stdin").write_all(serde_json::json!({ "root": ws.root, "items": items }).to_string().as_bytes())?;
        // its output read as it comes (a full pipe would stall it), and the worker given a deadline: past it, the
        // syntax verdicts stand - not fully analysed - instead of the diff hanging
        let read_all = |r: Option<Box<dyn std::io::Read + Send>>| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_end(&mut buf);
                }
                buf
            })
        };
        let stdout = read_all(child.stdout.take().map(|r| Box::new(r) as Box<dyn std::io::Read + Send>));
        let stderr = read_all(child.stderr.take().map(|r| Box::new(r) as Box<dyn std::io::Read + Send>));
        let limit = types_timeout();
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if started.elapsed() >= limit {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&script);
                crate::progress::log(&format!("api types: TypeScript ran over {}s and was stopped - the syntax verdicts stand ({NOT_FULLY_ANALYSED})", limit.as_secs()));
                anyhow::bail!("TypeScript ran over {}s: the syntax verdicts stand ({NOT_FULLY_ANALYSED}; BITX_API_TYPES_TIMEOUT sets the limit)", limit.as_secs());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let (out, err) = (stdout.join().unwrap_or_default(), stderr.join().unwrap_or_default());
        let _ = std::fs::remove_file(&script);
        if !status.success() {
            anyhow::bail!("{}", String::from_utf8_lossy(&err).lines().last().unwrap_or("TypeScript failed"));
        }
        Ok(serde_json::from_slice(&out)?)
    };
    let v = match run() {
        Ok(v) => v,
        Err(e) => {
            pass.skipped = Some(format!("{e:#}"));
            return pass;
        }
    };
    if let Some(e) = v["errors"].as_array().and_then(|e| e.iter().find(|e| e["id"] == "*")) {
        pass.skipped = e["error"].as_str().map(String::from);
        return pass;
    }
    pass.ran = true;
    pass.version = v["version"].as_str().unwrap_or_default().to_string();
    crate::progress::log(&format!("api types: TypeScript {}: programs created in {} ms, judged in {} ms", pass.version, v["timings"]["program"], v["timings"]["judge"]));
    // a component TypeScript failed on: its changes keep syntax's verdicts - said (not fully analysed), logged, and
    // never cached as judged
    for e in v["errors"].as_array().into_iter().flatten() {
        let Some(id) = e["id"].as_str().filter(|i| *i != "*") else { continue };
        let first = e["error"].as_str().and_then(|x| x.lines().next()).unwrap_or("TypeScript failed").to_string();
        crate::progress::log(&format!("api types: TypeScript failed on {id}: {}", e["error"].as_str().unwrap_or_default()));
        pass.failed.insert(id.to_string());
        pass.partial.entry(id.to_string()).or_insert(format!("TypeScript failed on it: {first}"));
    }
    for r in v["results"].as_array().into_iter().flatten() {
        let (Some(id), Some(name), Some(verdict)) = (r["id"].as_str(), r["name"].as_str(), r["verdict"].as_str()) else { continue };
        let Some(list) = changes.get_mut(id) else { continue };
        // (by name and kind: an interface and the const of its name are two changes under one name)
        let kind = r["kind"].as_str();
        for c in list.iter_mut().filter(|c| c.name == name && kind.is_none_or(|k| k == c.kind) && c.verdict == REVIEW) {
            let internal_probe = c.probe && c.reason.as_deref() == Some(INTERNAL_PROBE_REASON);
            // (an export judged for the changed declaration its type names: its reason says which)
            let via = c.reason.as_deref().filter(|_| c.probe).and_then(|r| r.strip_prefix(DEPENDENT_PROBE_PREFIX)).map(|v| v.trim_end_matches('`').to_string());
            apply_typescript_verdict(c, verdict, r["reason"].as_str());
            if let (Some(via), true) = (via, c.verdict != COMPATIBLE) {
                c.reason = Some(format!("{DEPENDENT_LABEL}{via}`: {}", c.reason.clone().unwrap_or_default()));
            }
            if internal_probe && c.verdict != COMPATIBLE {
                label_internal(c);
            }
            // a type left to inference reads the same in both: what TypeScript resolved is what changed (an export
            // changed through a declaration it names keeps its own declaration: the reason says through what)
            if c.probe && !c.reason.as_deref().is_some_and(|r| r.starts_with(DEPENDENT_LABEL)) {
                c.before = r["before"].as_str().map(String::from).or(c.before.take());
                c.after = r["after"].as_str().map(String::from).or(c.after.take());
            }
            pass.refined += 1;
        }
    }
    pass
}

/// How long the TypeScript worker may judge a diff: `BITX_API_TYPES_TIMEOUT` seconds, else 10 minutes - far above
/// what a large generated SDK takes (seconds), so only a pathological case reaches it.
fn types_timeout() -> std::time::Duration {
    let secs = std::env::var("BITX_API_TYPES_TIMEOUT").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|s| *s > 0).unwrap_or(600);
    std::time::Duration::from_secs(secs)
}

/// TypeScript's verdict on a change syntax left to review - except that API marked `@beta`/`@alpha`/`@experimental`, or
/// now `@internal`, stays review whatever TypeScript finds (labelled so): its changes aren't breaking for consumers.
fn apply_typescript_verdict(c: &mut ApiChange, verdict: &str, reason: Option<&str>) {
    let label = c.reason.as_deref().and_then(|r| match r.split_once(" API: ") {
        Some((tag, _)) if tag.starts_with('@') && !tag.contains(' ') => Some(format!("{tag} API")),
        _ if r.starts_with("now marked @internal") => Some("now marked @internal".to_string()),
        _ if r.starts_with(PRIVATE_LABEL) => Some(PRIVATE_LABEL.to_string()),
        _ => None,
    });
    match label {
        Some(l) if verdict == BREAKING => {
            c.verdict = REVIEW.to_string();
            c.reason = reason.map(|why| format!("{l}: {why}"));
        }
        _ => {
            c.verdict = verdict.to_string();
            c.reason = reason.map(String::from);
        }
    }
}

/// A version's API, from the scope's cache when it's been extracted before: a version never changes, so its API
/// is extracted once (`<scope>/cache/api/<hash>.json`, keyed by the extractor's own version too, and stamped with the
/// bitx that extracted it - another build extracts it again). Not under `BITX_NO_CACHE=1`.
fn cached_version_api(repo: &crate::repo::Repository, scope: &Path, id: &str, v: &crate::models::Version) -> Result<PackageApi> {
    #[derive(Serialize, Deserialize)]
    struct Stamped {
        stamp: String,
        api: PackageApi,
    }
    let no_cache = crate::workspace::stat_cache::no_cache();
    let stamp = crate::workspace::stat_cache::build_stamp();
    let file = scope.join("cache").join("api").join(format!("{}-{}.json", API_CACHE_VERSION, v.hash));
    if let Some(cached) = std::fs::read(&file).ok().filter(|_| !no_cache).and_then(|b| serde_json::from_slice::<Stamped>(&b).ok()).filter(|c| c.stamp == stamp) {
        return Ok(cached.api);
    }
    let api = version_api(repo, id, v)?;
    // a version whose files couldn't all be read isn't cached: the next run tries again
    if !api.problems.is_empty() || no_cache {
        return Ok(api);
    }
    let stamped = Stamped { stamp: stamp.to_string(), api };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
        let tmp = file.with_extension(format!("tmp-{}", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_vec(&stamped).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &file);
        }
    }
    Ok(stamped.api)
}

/// Bumped whenever extraction changes what it produces, so an old cache entry is never read.
const API_CACHE_VERSION: &str = "v23";

/// Each component's API changes since its current version (`None`: a new component, everything is new).
pub fn workspace_changes(ws: &crate::workspace::Workspace, ids: &[crate::models::ComponentId]) -> Result<Vec<(crate::models::ComponentId, Option<Vec<ApiChange>>)>> {
    use rayon::prelude::*;
    let bitmap = ws.bitmap()?;
    let repo = crate::repo::Repository::open(&ws.scope_path)?;
    let entries: Vec<_> = bitmap.entries.iter().filter(|e| ids.contains(&e.id())).collect();
    let mut out: Vec<(crate::models::ComponentId, Option<Vec<ApiChange>>)> = entries
        .par_iter()
        .map(|e| -> Result<(crate::models::ComponentId, Option<Vec<ApiChange>>)> {
            let id = e.id();
            // never versioned: everything is new, nothing to compare
            if e.version().is_empty() {
                return Ok((id, None));
            }
            let now = package_api(&id.to_string(), &ws.root.join(e.root_dir()), e.main_file());
            // a version that can't be read is an error, not "new": a modified component read as new would have no
            // API change, and be tagged as a patch
            let unreadable = |why: String| anyhow::anyhow!("{id}@{}: its API couldn't be compared - {why}", e.version());
            let model = crate::models::ModelComponent::load(&repo, &id).map_err(|err| unreadable(format!("{err:#}")))?.ok_or_else(|| unreadable(crate::cmds!("it's missing from the local scope ({BIT} import)").into()))?;
            let hash = model.resolve(e.version()).ok_or_else(|| unreadable(crate::cmds!("the local scope doesn't have that version ({BIT} import)").into()))?;
            let v = crate::models::Version::load(&repo, &hash).map_err(|err| unreadable(format!("{err:#}")))?.ok_or_else(|| unreadable(format!("its version object {hash} is missing from the local scope ({BIT} import)")))?;
            let before = cached_version_api(&repo, &ws.scope_path, &id.to_string(), &v).map_err(|err| unreadable(format!("{err:#}")))?;
            // a reader stopped: not compared (an error, as an unreadable version is)
            if let Some(why) = unread_reason(&now).or_else(|| unread_reason(&before)) {
                return Err(unreadable(why));
            }
            Ok((id, Some(package_diff(&before, &now))))
        })
        .collect::<Result<Vec<_>>>()?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    if debug_enabled() {
        debug_record("syntax", &out.iter().map(|(id, c)| (id.to_string(), c)).collect::<Vec<_>>());
    }
    Ok(out)
}

/// Whether `debug_record` writes anything (`BITX_DEBUG_API_LOG` set): read once, so a call site builds its record
/// only when it's wanted.
#[doc(hidden)]
pub fn debug_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BITX_DEBUG_API_LOG").is_some_and(|d| !d.is_empty()))
}

/// A record of the verdicts a command reached, for comparing two builds' (`scripts/api-verdict-diff.sh`): with
/// `BITX_DEBUG_API_LOG` set to a directory, one JSON file per record - the hook, the e2e case (`BITX_E2E_CASE`), the
/// command's arguments and `data`. Nothing when it isn't set: no user-facing behavior.
#[doc(hidden)]
pub fn debug_record<T: Serialize>(hook: &str, data: &T) {
    let Some(dir) = std::env::var_os("BITX_DEBUG_API_LOG").filter(|d| !d.is_empty()).map(PathBuf::from) else { return };
    let _ = std::fs::create_dir_all(&dir);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let record = serde_json::json!({ "hook": hook, "case": std::env::var("BITX_E2E_CASE").unwrap_or_default(), "cwd": std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(), "args": std::env::args().skip(1).collect::<Vec<_>>(), "t": t.to_string(), "data": data });
    let _ = std::fs::write(dir.join(format!("{t:024}-{}-{hook}.json", std::process::id())), serde_json::to_vec(&record).unwrap_or_default());
}
