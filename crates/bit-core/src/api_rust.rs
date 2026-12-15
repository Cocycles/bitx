//! `bitx api` for Rust crates: the crate's public API from its source, parsed with syn (no build). From the crate
//! root (`src/lib.rs`, or the main file), every `pub` item, through `pub mod`s (inline or in their files) as
//! `module::Item`: functions, structs (their public fields), enums (their variants), traits (their methods,
//! required or provided), type aliases, constants and statics, `pub use` re-exports and exported macros - and on
//! each struct, enum and trait, its inherent `pub fn`s and the traits implemented for it.
//!
//! Members carry what decides a change's verdict: a struct's field is a `field` when code elsewhere can build the
//! struct with a literal (every field public, not `#[non_exhaustive]`), else a `property`; an enum's variant is a
//! `variant` when matches elsewhere must be exhaustive, else a `member`; a trait's method is `required` when
//! implementors must write it, else a `method`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use quote::ToTokens;
use syn::{Attribute, Fields, ImplItem, Item, TraitItem, UseTree, Visibility};

use crate::api::{ApiItem, ApiMember};

/// The public API of the crate whose root is `main_file` in `dir`; files that couldn't be read or parsed go to
/// `problems`.
pub fn crate_api(
    dir: &Path,
    main_file: &str,
    problems: &mut Vec<(String, String)>,
) -> Vec<ApiItem> {
    let mut x = Walk {
        dir: dir.to_path_buf(),
        defs: Vec::new(),
        uses: Vec::new(),
        impls: Vec::new(),
        imports: Vec::new(),
        exporting_wrappers: HashMap::new(),
        exporting: false,
        problems: Vec::new(),
        generated: Vec::new(),
        hidden: false,
        mods: Vec::new(),
    };
    x.file(&dir.join(main_file), "", true, true);
    // the type names a macro call is handed (`define!(signed => I256, …)`), where no item of that name is declared:
    // likely what the call defines - recorded as generated, so a type moved into a macro isn't read as removed
    for (name, mac, file, public) in std::mem::take(&mut x.generated) {
        if !x.defs.iter().any(|(i, _)| i.name == name)
            && !x
                .uses
                .iter()
                .any(|u| format!("{}{}", u.module, u.name) == name)
        {
            let sig = format!("{mac}!(… {} …)", leaf(&name));
            x.push(name, "generated", sig, &file, Vec::new(), public);
        }
    }
    // inherent methods and trait impls onto their types: the type as the impl's module names it (its own item, a
    // `use`, a path), else the one type of that name in the crate
    for (module, ty, member) in std::mem::take(&mut x.impls) {
        let Some(target) = impl_target(&module, &ty, &x.defs, &x.imports) else {
            continue;
        };
        if let Some((item, _)) = x.defs.iter_mut().find(|(i, _)| i.name == target) {
            if !item
                .members
                .iter()
                .any(|m| m.name == member.name && m.signature == member.signature)
            {
                item.members.push(member);
            }
        }
    }
    // `pub use`: the item it names, under its new name - most of a crate's API is defined in private modules and
    // re-exported. Chains (a re-export of a re-export) resolve over a few rounds.
    for _ in 0..4 {
        let mut added = false;
        for u in &x.uses {
            let found: Vec<ApiItem> = match u.name.as_str() {
                "*" => resolve(&u.module, &u.target, &x.defs)
                    .map(|t| {
                        x.defs
                            .iter()
                            .filter(|(i, _)| {
                                i.name
                                    .strip_prefix(&format!("{t}::"))
                                    .is_some_and(|rest| !rest.contains("::"))
                            })
                            .map(|(i, _)| i.clone())
                            .collect()
                    })
                    .unwrap_or_default(),
                _ => resolve(&u.module, &u.target, &x.defs)
                    .and_then(|t| {
                        x.defs
                            .iter()
                            .find(|(i, _)| i.name == t)
                            .map(|(i, _)| vec![i.clone()])
                    })
                    .unwrap_or_default(),
            };
            for mut item in found {
                let name = format!(
                    "{}{}",
                    u.module,
                    if u.name == "*" {
                        leaf(&item.name).to_string()
                    } else {
                        u.name.clone()
                    }
                );
                if x.defs
                    .iter()
                    .any(|(i, _)| i.name == name && i.kind != "re-export")
                {
                    continue;
                }
                x.defs.retain(|(i, _)| i.name != name);
                item.name = name;
                // (a `pub use` of a hidden item from a public module, itself not hidden, makes it API)
                if u.public && !u.hidden {
                    item.release = None;
                }
                x.defs.push((item, u.public));
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    // a glob that resolved in the crate: its items are listed under their names here - its own line (keyed by the
    // module it came from) would read a moved module (`self::parser::*` → `self::impls::*`) as a removal; only a glob
    // of another crate's, unread, keeps one
    let mod_defs: Vec<(ApiItem, bool)> = x
        .mods
        .iter()
        .map(|m| {
            (
                ApiItem {
                    name: m.clone(),
                    ..Default::default()
                },
                false,
            )
        })
        .collect();
    let resolved_globs: Vec<String> = x
        .uses
        .iter()
        .filter(|u| {
            u.name == "*"
                && (resolve(&u.module, &u.target, &x.defs).is_some()
                    || resolve(&u.module, &u.target, &mod_defs).is_some())
        })
        .map(|u| format!("{}* from {}", u.module, u.target))
        .collect();
    x.defs
        .retain(|(i, _)| !(i.kind == "module" && resolved_globs.contains(&i.name)));
    problems.extend(x.problems);
    let mut out: Vec<ApiItem> = Vec::new();
    for (item, public) in x.defs {
        if public && !out.iter().any(|i| i.name == item.name) {
            out.push(item);
        }
    }
    out
}

/// Item tokens without the attributes a macro takes in type position (openssl-sys's
/// `fn f(a: #[const_ptr_if(ossl300)] X509)`), which aren't Rust until it expands them: an attribute right after
/// `:`, `(`, `,`, `->`, `*`, `&`, `mut` or `const`.
fn without_type_attrs(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(at) = rest.find("# [") {
        let before = rest[..at].trim_end();
        let word = before
            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");
        let in_type = ([":", "(", ",", ">", "*", "&"]
            .iter()
            .any(|t| before.ends_with(t))
            && !before.ends_with("::"))
            || matches!(word, "mut" | "const" | "dyn" | "impl");
        if !in_type {
            out.push_str(&rest[..at + 3]);
            rest = &rest[at + 3..];
            continue;
        }
        out.push_str(&rest[..at]);
        // to the attribute's closing bracket
        let mut depth = 0usize;
        let mut end = rest.len();
        for (i, c) in rest[at + 2..].char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = at + 2 + i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The full path of the type an `impl` in `module` is for, as written there (`Receiver`, `super::Receiver`).
fn impl_target(
    module: &str,
    ty: &str,
    defs: &[(ApiItem, bool)],
    imports: &[(String, String, String)],
) -> Option<String> {
    let is_type = |p: &str| {
        defs.iter()
            .any(|(i, _)| i.name == p && matches!(i.kind.as_str(), "struct" | "enum" | "trait"))
    };
    if ty.contains("::") {
        return resolve(module, ty, defs).filter(|p| is_type(p));
    }
    let own = format!("{module}{ty}");
    if is_type(&own) {
        return Some(own);
    }
    if let Some((_, _, path)) = imports.iter().find(|(m, n, _)| m == module && n == ty) {
        if let Some(p) = resolve(module, path, defs).filter(|p| is_type(p)) {
            return Some(p);
        }
    }
    // a glob import, or a path the walk can't follow: only when the name is the crate's one type by that name
    let mut by_leaf = defs
        .iter()
        .filter(|(i, _)| {
            leaf(&i.name) == ty && matches!(i.kind.as_str(), "struct" | "enum" | "trait")
        })
        .map(|(i, _)| i.name.clone());
    let first = by_leaf.next()?;
    by_leaf.next().is_none().then_some(first)
}

/// A `use` path written in module `module` (`a::b::`), as an item's full path: `crate::`, `self::`, `super::`, else
/// relative to the module (a child) or the crate root; None when it names nothing in the crate (another crate).
fn resolve(module: &str, target: &str, defs: &[(ApiItem, bool)]) -> Option<String> {
    let mut base: Vec<&str> = module
        .trim_end_matches("::")
        .split("::")
        .filter(|s| !s.is_empty())
        .collect();
    let mut segs: Vec<&str> = target.split("::").collect();
    let exists = |p: &str| {
        defs.iter()
            .any(|(i, _)| i.name == p || i.name.starts_with(&format!("{p}::")))
    };
    match segs.first() {
        Some(&"crate") => {
            segs.remove(0);
            base.clear();
        }
        Some(&"self") => {
            segs.remove(0);
        }
        Some(&"super") => {
            while segs.first() == Some(&"super") {
                segs.remove(0);
                base.pop();
            }
        }
        _ => {
            // a child of the module, else (2015 paths, or a root module named from anywhere) the crate root's
            let child = base
                .iter()
                .chain(segs.iter())
                .copied()
                .collect::<Vec<_>>()
                .join("::");
            if exists(&child) {
                return Some(child);
            }
            let root = segs.join("::");
            return exists(&root).then_some(root);
        }
    }
    let p = base
        .iter()
        .chain(segs.iter())
        .copied()
        .collect::<Vec<_>>()
        .join("::");
    exists(&p).then_some(p)
}

fn leaf(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

struct Walk {
    dir: PathBuf,
    /// every `pub` item by its full path (`module::Item`), and whether its modules are all public (so it's API as is)
    defs: Vec<(ApiItem, bool)>,
    /// `pub use`s, resolved once every module's been read
    uses: Vec<Use>,
    /// (module, the type as written, member) from `impl` blocks
    impls: Vec<(String, String, ApiMember)>,
    /// every `use` (public or not) by module: (module, name, path) - what an `impl`'s type names
    imports: Vec<(String, String, String)>,
    /// local `macro_rules!` that expand to an exported macro (`doc! { macro_rules! join { … } }`): by name
    exporting_wrappers: HashMap<String, bool>,
    /// walking the body of such a wrapper's invocation
    exporting: bool,
    problems: Vec<(String, String)>,
    /// (full name, macro, file, public): type-like names handed to item-position macro calls that aren't items
    generated: Vec<(String, String, String, bool)>,
    /// walking a `#[doc(hidden)]` item reachable from the crate's root: what it defines is recorded as internal (it
    /// still compiles for anyone naming it, so becoming hidden isn't a removal)
    hidden: bool,
    /// every module the crate declares, by full path (`a::b`): a glob of one is the crate's own, even when nothing
    /// in it can be read (items a macro generates)
    mods: Vec<String>,
}

/// `pub use target as name;` in `module`; `name` is `*` for a glob.
struct Use {
    module: String,
    name: String,
    target: String,
    public: bool,
    /// written in (or as) a `#[doc(hidden)]` item
    hidden: bool,
}

impl Walk {
    fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.dir)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    }

    /// A module's file: its items under `prefix`. `owns_dir`: a crate root or `mod.rs`, whose submodules sit beside it.
    fn file(&mut self, path: &Path, prefix: &str, public: bool, owns_dir: bool) {
        let src = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                self.problems.push((self.rel(path), e.to_string()));
                return;
            }
        };
        let parsed = match syn::parse_file(&src) {
            Ok(f) => f,
            Err(e) => {
                self.problems
                    .push((self.rel(path), format!("doesn't parse: {e}")));
                return;
            }
        };
        let sub_dir = if owns_dir {
            path.parent().map(Path::to_path_buf)
        } else {
            path.parent()
                .map(|p| p.join(path.file_stem().unwrap_or_default()))
        };
        let rel = self.rel(path);
        self.items(&parsed.items, prefix, public, sub_dir.as_deref(), &rel);
    }

    /// `public`: every module from the crate root down to these items is public.
    fn items(
        &mut self,
        items: &[Item],
        prefix: &str,
        public: bool,
        sub_dir: Option<&Path>,
        file: &str,
    ) {
        for item in items {
            self.item(item, prefix, public, sub_dir, file);
        }
    }

    fn push(
        &mut self,
        name: String,
        kind: &str,
        signature: String,
        file: &str,
        members: Vec<ApiMember>,
        public: bool,
    ) {
        if !self.defs.iter().any(|(i, _)| i.name == name) {
            let release = self.hidden.then(|| "internal".to_string());
            self.defs.push((
                ApiItem {
                    summary: signature.clone(),
                    name,
                    kind: kind.into(),
                    signature,
                    file: file.to_string(),
                    type_only: false,
                    members,
                    release,
                    ..Default::default()
                },
                public,
            ));
        }
    }

    fn item(
        &mut self,
        item: &Item,
        prefix: &str,
        public_mod: bool,
        sub_dir: Option<&Path>,
        file: &str,
    ) {
        // `#[doc(hidden)]`: not API by Rust's convention, but it compiles for anyone naming it - recorded as internal
        // (a `pub use` can still make it API), so an item becoming hidden is a change to review, never a removal
        let was = self.hidden;
        if public_mod && doc_hidden(item_attrs(item)) {
            self.hidden = true;
        }
        self.item_inner(item, prefix, public_mod, sub_dir, file);
        self.hidden = was;
    }

    fn item_inner(
        &mut self,
        item: &Item,
        prefix: &str,
        public_mod: bool,
        sub_dir: Option<&Path>,
        file: &str,
    ) {
        let named = |ident: &syn::Ident| format!("{prefix}{ident}");
        match item {
            Item::Fn(f) if public(&f.vis) => {
                let sig = tidy(&f.sig.to_token_stream().to_string());
                self.push(
                    named(&f.sig.ident),
                    "function",
                    sig,
                    file,
                    Vec::new(),
                    public_mod,
                );
            }
            Item::Struct(s) if public(&s.vis) => {
                let sealed = non_exhaustive(&s.attrs) || s.fields.iter().any(|f| !public(&f.vis));
                let kind = if sealed { "property" } else { "field" };
                let members = match &s.fields {
                    Fields::Named(f) => f
                        .named
                        .iter()
                        .filter(|x| public(&x.vis))
                        .map(|x| {
                            member(
                                x.ident.as_ref().map(|i| i.to_string()).unwrap_or_default(),
                                kind,
                                tidy(&format!(
                                    "{}: {}",
                                    x.ident.as_ref().map(|i| i.to_string()).unwrap_or_default(),
                                    x.ty.to_token_stream()
                                )),
                            )
                        })
                        .collect(),
                    Fields::Unnamed(f) => f
                        .unnamed
                        .iter()
                        .enumerate()
                        .filter(|(_, x)| public(&x.vis))
                        .map(|(n, x)| {
                            member(
                                n.to_string(),
                                kind,
                                tidy(&format!("{n}: {}", x.ty.to_token_stream())),
                            )
                        })
                        .collect(),
                    Fields::Unit => Vec::new(),
                };
                // ` { .. }`: it has private fields, so code elsewhere can't build it with a literal or match all of it
                let private_fields = s.fields.iter().any(|f| !public(&f.vis));
                let sig = format!(
                    "{}struct {}{}{}",
                    if non_exhaustive(&s.attrs) {
                        "#[non_exhaustive] "
                    } else {
                        ""
                    },
                    s.ident,
                    tidy(&s.generics.to_token_stream().to_string()),
                    if private_fields { " { .. }" } else { "" }
                );
                let mut members: Vec<ApiMember> = members;
                members.extend(derived_impls(&s.attrs, &s.ident.to_string()));
                self.push(named(&s.ident), "struct", sig, file, members, public_mod);
            }
            Item::Enum(e) if public(&e.vis) => {
                let kind = if non_exhaustive(&e.attrs) {
                    "member"
                } else {
                    "variant"
                };
                // (a discriminant by its value: `Nil = 0u8` and an implicit first variant are the same `Nil`; one
                // the counting would give anyway isn't written)
                let mut next: Option<i128> = Some(0);
                let members = e
                    .variants
                    .iter()
                    .map(|v| {
                        let sig = match (&v.fields, &v.discriminant) {
                            (Fields::Unit, Some((_, expr))) => {
                                match int_value(&expr.to_token_stream().to_string()) {
                                    Some(n) if Some(n) == next => {
                                        next = n.checked_add(1);
                                        v.ident.to_string()
                                    }
                                    Some(n) => {
                                        next = n.checked_add(1);
                                        format!("{} = {n}", v.ident)
                                    }
                                    None => {
                                        next = None;
                                        tidy(&strip_attrs(&v.to_token_stream().to_string()))
                                    }
                                }
                            }
                            (Fields::Unit, None) => {
                                next = next.and_then(|n| n.checked_add(1));
                                v.ident.to_string()
                            }
                            _ => {
                                next = next.and_then(|n| n.checked_add(1));
                                tidy(&strip_attrs(&v.to_token_stream().to_string()))
                            }
                        };
                        member(v.ident.to_string(), kind, sig)
                    })
                    .collect();
                let mut members: Vec<ApiMember> = members;
                members.extend(derived_impls(&e.attrs, &e.ident.to_string()));
                let sig = format!(
                    "{}enum {}{}",
                    if non_exhaustive(&e.attrs) {
                        "#[non_exhaustive] "
                    } else {
                        ""
                    },
                    e.ident,
                    tidy(&e.generics.to_token_stream().to_string())
                );
                self.push(named(&e.ident), "enum", sig, file, members, public_mod);
            }
            Item::Trait(t) if public(&t.vis) => {
                let members = t
                    .items
                    .iter()
                    .filter_map(|ti| match ti {
                        TraitItem::Fn(f) => Some(member(
                            f.sig.ident.to_string(),
                            if f.default.is_some() {
                                "method"
                            } else {
                                "required"
                            },
                            tidy(&f.sig.to_token_stream().to_string()),
                        )),
                        TraitItem::Type(ty) => Some(member(
                            ty.ident.to_string(),
                            if ty.default.is_some() {
                                "type"
                            } else {
                                "required"
                            },
                            tidy(&format!("type {}", ty.ident)),
                        )),
                        TraitItem::Const(c) => Some(member(
                            c.ident.to_string(),
                            if c.default.is_some() {
                                "const"
                            } else {
                                "required"
                            },
                            tidy(&format!("const {}: {}", c.ident, c.ty.to_token_stream())),
                        )),
                        _ => None,
                    })
                    .collect();
                let sig = format!(
                    "trait {}{}",
                    t.ident,
                    tidy(&t.generics.to_token_stream().to_string())
                );
                self.push(named(&t.ident), "trait", sig, file, members, public_mod);
            }
            Item::Type(t) if public(&t.vis) => {
                let sig = tidy(&format!(
                    "type {}{} = {}",
                    t.ident,
                    t.generics.to_token_stream(),
                    t.ty.to_token_stream()
                ));
                self.push(named(&t.ident), "type", sig, file, Vec::new(), public_mod);
            }
            Item::Const(c) if public(&c.vis) => {
                let sig = tidy(&format!("const {}: {}", c.ident, c.ty.to_token_stream()));
                self.push(
                    named(&c.ident),
                    "variable",
                    sig,
                    file,
                    Vec::new(),
                    public_mod,
                );
            }
            Item::Static(s) if public(&s.vis) => {
                let sig = tidy(&format!("static {}: {}", s.ident, s.ty.to_token_stream()));
                self.push(
                    named(&s.ident),
                    "variable",
                    sig,
                    file,
                    Vec::new(),
                    public_mod,
                );
            }
            Item::ForeignMod(fm) => {
                // `extern "C" { pub fn …; pub static …; }`: bindings crates (`-sys`) export these
                for fi in &fm.items {
                    match fi {
                        syn::ForeignItem::Fn(f) if public(&f.vis) => {
                            let sig = tidy(&f.sig.to_token_stream().to_string());
                            self.push(
                                named(&f.sig.ident),
                                "function",
                                sig,
                                file,
                                Vec::new(),
                                public_mod,
                            );
                        }
                        syn::ForeignItem::Static(s) if public(&s.vis) => {
                            let sig =
                                tidy(&format!("static {}: {}", s.ident, s.ty.to_token_stream()));
                            self.push(
                                named(&s.ident),
                                "variable",
                                sig,
                                file,
                                Vec::new(),
                                public_mod,
                            );
                        }
                        syn::ForeignItem::Type(t) if public(&t.vis) => {
                            self.push(
                                named(&t.ident),
                                "type",
                                format!("type {}", t.ident),
                                file,
                                Vec::new(),
                                public_mod,
                            );
                        }
                        _ => {}
                    }
                }
            }
            Item::Macro(m) if m.ident.is_some() => {
                let ident = m.ident.as_ref().expect("ident");
                // a macro's definition: exported ones live at the crate root, whatever module defines them - also one
                // defined inside a wrapper that exports what it wraps
                if m.attrs.iter().any(|a| a.path().is_ident("macro_export")) || self.exporting {
                    self.push(
                        ident.to_string(),
                        "macro",
                        format!("macro_rules! {ident}"),
                        file,
                        Vec::new(),
                        !doc_hidden(&m.attrs),
                    );
                }
                // a wrapper that adds `#[macro_export]` to what it wraps (doc wrappers do)
                if m.mac.tokens.to_string().contains("macro_export") {
                    self.exporting_wrappers.insert(ident.to_string(), true);
                }
            }
            Item::Macro(m) => {
                // a macro wrapping items, as crates gate modules by feature (`cfg_net! { pub mod net; }`): its body,
                // when it parses as items, is what it expands to
                let mac = m
                    .mac
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default();
                if mac == "cfg_if" {
                    // `cfg_if! { if #[cfg(…)] { items } else { items } }`: every branch's items (the first of a name
                    // wins: which branch builds depends on the target)
                    for tt in m.mac.tokens.clone() {
                        if let proc_macro2::TokenTree::Group(g) = tt {
                            if g.delimiter() == proc_macro2::Delimiter::Brace {
                                if let Ok(body) = syn::parse2::<syn::File>(g.stream()) {
                                    self.items(&body.items, prefix, public_mod, sub_dir, file);
                                }
                            }
                        }
                    }
                    return;
                }
                let body = syn::parse2::<syn::File>(m.mac.tokens.clone()).or_else(|e| {
                    syn::parse_str::<syn::File>(&without_type_attrs(&m.mac.tokens.to_string()))
                        .map_err(|_| e)
                });
                if let Ok(body) = body {
                    let was = std::mem::replace(
                        &mut self.exporting,
                        self.exporting_wrappers.get(&mac).copied().unwrap_or(false),
                    );
                    self.items(&body.items, prefix, public_mod, sub_dir, file);
                    self.exporting = was;
                } else {
                    // a macro generating items from its arguments (`define!(signed => I256, …)`): the type-like names
                    // it's handed (no expansion here: what it defines can't be read)
                    let mut names = Vec::new();
                    // (macros that never define an item: a compile-time error, an assertion, a log line)
                    const NOT_ITEMS: &[&str] = &[
                        "compile_error",
                        "assert",
                        "assert_eq",
                        "assert_ne",
                        "debug_assert",
                        "static_assertions",
                        "const_assert",
                        "println",
                        "eprintln",
                        "include",
                        "include_str",
                        "include_bytes",
                        "concat",
                        "env",
                        "option_env",
                        "cfg",
                    ];
                    if !NOT_ITEMS.contains(&mac.as_str()) {
                        type_like_idents(&m.mac.tokens.to_string(), &mut names);
                    }
                    for n in names {
                        self.generated.push((
                            format!("{prefix}{n}"),
                            mac.clone(),
                            file.to_string(),
                            public_mod,
                        ));
                    }
                }
            }
            Item::Use(u) if !public(&u.vis) => {
                let mut uses = Vec::new();
                flatten_use(&u.tree, String::new(), &mut uses);
                self.imports
                    .extend(uses.into_iter().map(|(n, p)| (prefix.to_string(), n, p)));
            }
            Item::Use(u) => {
                let mut uses = Vec::new();
                flatten_use(&u.tree, String::new(), &mut uses);
                self.imports.extend(
                    uses.iter()
                        .map(|(n, p)| (prefix.to_string(), n.clone(), p.clone())),
                );
                for (name, path) in uses {
                    // as written, until it resolves to the item it names (another crate's stays like this)
                    if name == "*" {
                        self.push(
                            format!("{prefix}* from {path}"),
                            "module",
                            format!("pub use {path}::*"),
                            file,
                            Vec::new(),
                            public_mod,
                        );
                    } else {
                        self.push(
                            format!("{prefix}{name}"),
                            "re-export",
                            format!("pub use {path}"),
                            file,
                            Vec::new(),
                            public_mod,
                        );
                    }
                    self.uses.push(Use {
                        module: prefix.to_string(),
                        name,
                        target: path,
                        public: public_mod,
                        hidden: self.hidden,
                    });
                }
            }
            Item::Mod(m) => {
                // a private module's items aren't API as they are, but a `pub use` can make them so - nor, by
                // convention, a `_module`'s (documentation and macro support: `_tutorial`, `_private`)
                let public_mod =
                    public_mod && public(&m.vis) && !m.ident.to_string().starts_with('_');
                let inner = format!("{prefix}{}::", m.ident);
                self.mods.push(format!("{prefix}{}", m.ident));
                match &m.content {
                    Some((_, items)) => {
                        let dir = sub_dir.map(|d| d.join(m.ident.to_string()));
                        self.items(items, &inner, public_mod, dir.as_deref(), file);
                    }
                    None => {
                        let Some(dir) = sub_dir else { return };
                        // `#[path = "…"]`, else `name.rs`, else `name/mod.rs`
                        let explicit = m.attrs.iter().find(|a| a.path().is_ident("path")).and_then(
                            |a| match &a.meta {
                                syn::Meta::NameValue(nv) => match &nv.value {
                                    syn::Expr::Lit(syn::ExprLit {
                                        lit: syn::Lit::Str(s),
                                        ..
                                    }) => Some(dir.join(s.value())),
                                    _ => None,
                                },
                                _ => None,
                            },
                        );
                        let flat = dir.join(format!("{}.rs", m.ident));
                        let nested = dir.join(m.ident.to_string()).join("mod.rs");
                        match (explicit, flat.is_file(), nested.is_file()) {
                            (Some(p), _, _) => self.file(
                                &p,
                                &inner,
                                public_mod,
                                p.file_name().is_some_and(|n| n == "mod.rs"),
                            ),
                            (None, true, _) => self.file(&flat, &inner, public_mod, false),
                            (None, false, true) => self.file(&nested, &inner, public_mod, true),
                            _ => self.problems.push((
                                format!("{}{}", self.rel(dir), m.ident),
                                "module file not found".into(),
                            )),
                        }
                    }
                }
            }
            Item::Impl(imp) => {
                // the type as written, without generics: `Receiver`, `super::Receiver`
                let ty = match &*imp.self_ty {
                    syn::Type::Path(p) => Some(
                        p.path
                            .segments
                            .iter()
                            .map(|s| s.ident.to_string())
                            .collect::<Vec<_>>()
                            .join("::"),
                    ),
                    _ => None,
                };
                let Some(ty) = ty else { return };
                let module = prefix.to_string();
                match &imp.trait_ {
                    // implementing a trait is API: code relies on it
                    Some((neg, path, _)) => {
                        // the trait as it's named, paths shortened: `std::fmt::Debug` and `Debug` (with a `use`) are one
                        // (and its lifetimes elided: `From<&'a Fields>` and `From<&Fields>` are one impl)
                        let tr = elide_lifetimes(&short_paths(&tidy(
                            &path.to_token_stream().to_string(),
                        )));
                        let sig = format!(
                            "impl {}{tr} for {}",
                            if neg.is_some() { "!" } else { "" },
                            leaf(&ty)
                        );
                        self.impls
                            .push((module, ty, member(format!("impl {tr}"), "impl", sig)));
                    }
                    None => {
                        for ii in &imp.items {
                            if let ImplItem::Fn(f) = ii {
                                if public(&f.vis) {
                                    self.impls.push((
                                        module.clone(),
                                        ty.clone(),
                                        member(
                                            f.sig.ident.to_string(),
                                            "method",
                                            tidy(&f.sig.to_token_stream().to_string()),
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn public(v: &Visibility) -> bool {
    matches!(v, Visibility::Public(_))
}

fn doc_hidden(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("doc")
            && a.meta
                .to_token_stream()
                .to_string()
                .replace(' ', "")
                .contains("hidden")
    })
}

fn item_attrs(item: &Item) -> &[Attribute] {
    match item {
        Item::Fn(x) => &x.attrs,
        Item::Struct(x) => &x.attrs,
        Item::Enum(x) => &x.attrs,
        Item::Trait(x) => &x.attrs,
        Item::Type(x) => &x.attrs,
        Item::Const(x) => &x.attrs,
        Item::Static(x) => &x.attrs,
        Item::Mod(x) => &x.attrs,
        Item::Use(x) => &x.attrs,
        Item::Macro(x) => &x.attrs,
        _ => &[],
    }
}

fn non_exhaustive(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| a.path().is_ident("non_exhaustive"))
}

fn member(name: String, kind: &str, signature: String) -> ApiMember {
    ApiMember {
        internal: false,
        name,
        kind: kind.into(),
        signature,
        is_static: false,
        ..Default::default()
    }
}

/// `pub use a::{b, c as d, e::*}` → (name, path) pairs: (`b`, `a::b`), (`d`, `a::c`), (`*`, `a::e`).
fn flatten_use(tree: &UseTree, base: String, out: &mut Vec<(String, String)>) {
    let join = |b: &str, s: &str| {
        if b.is_empty() {
            s.to_string()
        } else {
            format!("{b}::{s}")
        }
    };
    match tree {
        UseTree::Path(p) => flatten_use(&p.tree, join(&base, &p.ident.to_string()), out),
        UseTree::Name(n) => out.push((n.ident.to_string(), join(&base, &n.ident.to_string()))),
        UseTree::Rename(r) => out.push((r.rename.to_string(), join(&base, &r.ident.to_string()))),
        UseTree::Glob(_) => out.push(("*".into(), base)),
        UseTree::Group(g) => g
            .items
            .iter()
            .for_each(|t| flatten_use(t, base.clone(), out)),
    }
}

/// Every path to its last segment: `From<std::string::String>` → `From<String>`, `std::fmt::Debug` → `Debug`.
/// The identifiers in a macro call's tokens that name types by convention (`I256`, `U256`): upper-case first, not a
/// keyword-like name (`Self`), not a path segment's qualifier.
fn type_like_idents(tokens: &str, out: &mut Vec<String>) {
    let mut word = String::new();
    let mut qualifier = false;
    let chars: Vec<char> = tokens.chars().collect();
    // (a string literal's words name nothing: `compile_error!("The … Please …")`)
    let mut in_string = false;
    for (i, &c) in chars.iter().enumerate() {
        if c == '"' && (i == 0 || chars[i - 1] != '\\') {
            in_string = !in_string;
            word.clear();
            continue;
        }
        if in_string {
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            // `a::B`: `a` qualifies; a name followed by `::` is a path's qualifier, not what's defined
            let next_is_path = c == ':' && chars.get(i + 1) == Some(&':')
                || (c == ' ' && chars.get(i + 1) == Some(&':') && chars.get(i + 2) == Some(&':'));
            if !qualifier
                && !next_is_path
                && word.chars().next().is_some_and(char::is_uppercase)
                && word != "Self"
                && !out.contains(&word)
            {
                out.push(word.clone());
            }
            word.clear();
        }
        qualifier = false;
    }
    if !word.is_empty()
        && word.chars().next().is_some_and(char::is_uppercase)
        && word != "Self"
        && !out.contains(&word)
    {
        out.push(word);
    }
}

/// The trait impls a `#[derive(…)]` writes (`impl Copy`, `impl Clone`…), keyed like a written impl's, so a manual
/// impl replaced by a derive (or the other way) isn't a removal.
fn derived_impls(attrs: &[Attribute], ty: &str) -> Vec<ApiMember> {
    let mut out = Vec::new();
    for a in attrs.iter().filter(|a| a.path().is_ident("derive")) {
        let Ok(list) = a.meta.require_list() else {
            continue;
        };
        for t in list.tokens.to_string().split(',') {
            let t = t
                .trim()
                .rsplit("::")
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            if !t.is_empty() {
                out.push(member(
                    format!("impl {t}"),
                    "impl",
                    format!("impl {t} for {ty}"),
                ));
            }
        }
    }
    out
}

/// An integer literal's value, whatever its suffix or base (`0u8`, `0x1F`, `1_000`, `-1`); None for anything else.
fn int_value(lit: &str) -> Option<i128> {
    let t: String = lit
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_')
        .collect();
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r.to_string()),
        None => (false, t),
    };
    let (radix, digits) = if let Some(h) = t.strip_prefix("0x") {
        (16, h)
    } else if let Some(b) = t.strip_prefix("0b") {
        (2, b)
    } else if let Some(o) = t.strip_prefix("0o") {
        (8, o)
    } else {
        (10, t.as_str())
    };
    // (a type suffix: `u8`, `i32`, `usize`)
    let digits = [
        "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize",
    ]
    .iter()
    .find_map(|s| digits.strip_suffix(s))
    .unwrap_or(digits);
    let n = i128::from_str_radix(digits, radix).ok()?;
    Some(if neg { -n } else { n })
}

/// A path with its named lifetimes left out, as elision writes it: `From<&'a Fields>` → `From<&Fields>`,
/// `Cow<'a, str>` → `Cow<str>` (`'static` stays: it says something).
pub(crate) fn elide_lifetimes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' && chars.peek().is_some_and(|n| n.is_alphabetic() || *n == '_') {
            let mut name = String::new();
            while let Some(&n) = chars.peek() {
                if n.is_alphanumeric() || n == '_' {
                    name.push(n);
                    chars.next();
                } else {
                    break;
                }
            }
            if name == "static" {
                out.push_str("'static");
                continue;
            }
            // the lifetime and what separates it from the next argument
            while chars.peek() == Some(&' ') {
                chars.next();
            }
            if chars.peek() == Some(&',') {
                chars.next();
                while chars.peek() == Some(&' ') {
                    chars.next();
                }
            }
            continue;
        }
        out.push(c);
    }
    // `Cow<>` (a lifetime was the only argument) and `<x, >`
    out.replace("<>", "").replace(", >", ">")
}

pub(crate) fn short_paths(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut word = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() || c == '_' || c == '\'' {
            word.push(c);
        } else if c == ':' && chars.peek() == Some(&':') {
            // `a::` - drop the qualifier, keep what follows
            chars.next();
            word.clear();
        } else {
            out.push_str(&word);
            word.clear();
            out.push(c);
        }
    }
    out.push_str(&word);
    out
}

/// A variant's tokens without its attributes (`#[default]`, docs).
fn strip_attrs(s: &str) -> String {
    let mut out = s.trim().to_string();
    while out.starts_with('#') {
        let Some(end) = out.find(']') else { break };
        out = out[end + 1..].trim_start().to_string();
    }
    out
}

/// Token text as Rust is written: `fn add (a : u32 , b : Vec < u8 >) -> u32` → `fn add(a: u32, b: Vec<u8>) -> u32`.
pub fn tidy(s: &str) -> String {
    let mut t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    for (from, to) in [
        (" :: ", "::"),
        (":: ", "::"),
        (" ::", "::"),
        (" : ", ": "),
        (" ,", ","),
        ("( ", "("),
        (" )", ")"),
        ("[ ", "["),
        (" ]", "]"),
        ("< ", "<"),
        (" >", ">"),
        ("& ", "&"),
        (" ?", "?"),
        (" ;", ";"),
        ("# [", "#["),
        ("! (", "!("),
    ] {
        while t.contains(from) {
            t = t.replace(from, to);
        }
    }
    // `-> T`: the arrow stays spaced
    t = t
        .replace("->", " -> ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // a generic's or a call's opening right after its name: `Vec <` → `Vec<`, `add (` → `add(` (not `-> (`)
    let chars: Vec<char> = t.chars().collect();
    let mut out = String::with_capacity(t.len());
    for (i, c) in chars.iter().enumerate() {
        if *c == ' ' && i > 0 && i + 1 < chars.len() && matches!(chars[i + 1], '(' | '<') {
            let prev = chars[i - 1];
            let arrow = prev == '>' && i >= 2 && chars[i - 2] == '-';
            if (prev.is_alphanumeric() || prev == '_' || prev == '>') && !arrow {
                continue;
            }
        }
        out.push(*c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(files: &[(&str, &str)]) -> Vec<ApiItem> {
        let dir =
            std::env::temp_dir().join(format!("bitx-api-rust-{}", uuid::Uuid::new_v4().simple()));
        for (f, src) in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        }
        let mut problems = Vec::new();
        let items = crate_api(&dir, "src/lib.rs", &mut problems);
        assert!(problems.is_empty(), "{problems:?}");
        let _ = std::fs::remove_dir_all(&dir);
        items
    }

    #[test]
    fn public_items_through_modules_and_impls() {
        let items = api(&[
            ("src/lib.rs", "cfg_gated! {\n    pub mod gated;\n}\npub mod net;\nmod private;\npub use private::Hidden as Exposed;\npub fn spawn<F: Future>(f: F) -> JoinHandle<F::Output> { todo!() }\nfn internal() {}\npub(crate) fn crate_only() {}\n#[macro_export]\nmacro_rules! select { () => {} }\n"),
            ("src/net.rs", "pub struct TcpStream { inner: Fd }\nimpl TcpStream {\n    pub async fn connect(addr: &str) -> io::Result<TcpStream> { todo!() }\n    fn raw(&self) {}\n}\nimpl Read for TcpStream {}\npub struct Point { pub x: i32, pub y: i32 }\n#[non_exhaustive]\npub enum Shutdown { Read, Write }\npub enum Kind { A(u8), B { x: u32 } }\npub trait Service { type Response; fn call(&mut self) -> Self::Response; fn ready(&self) -> bool { true } }\npub const MAX: usize = 4;\n"),
            ("src/private.rs", "pub struct Hidden;\n"),
            ("src/gated.rs", "pub fn gated() {}\n"),
        ]);
        // items a macro wraps (feature gates) are API
        assert!(items.iter().any(|i| i.name == "gated::gated"), "{items:#?}");
        let get = |n: &str| {
            items
                .iter()
                .find(|i| i.name == n)
                .unwrap_or_else(|| panic!("{n} missing: {items:#?}"))
        };
        assert_eq!(
            get("spawn").signature,
            "fn spawn<F: Future>(f: F) -> JoinHandle<F::Output>"
        );
        assert!(
            items.iter().all(|i| i.name != "internal"
                && i.name != "crate_only"
                && i.name != "private::Hidden"),
            "{items:#?}"
        );
        // a re-export is the item it names, under its new name
        assert_eq!(
            (
                get("Exposed").kind.as_str(),
                get("Exposed").signature.as_str()
            ),
            ("struct", "struct Hidden")
        );
        assert_eq!(get("select").kind, "macro");
        let stream = get("net::TcpStream");
        // private fields: no literal elsewhere, so no fields; its pub fn and its trait impl
        let mut names = Vec::new();
        type_like_idents("unsigned => U256, signed => I256, unsigned_wide => u128, bits => 256, path => crate::Thing", &mut names);
        assert_eq!(names, vec!["U256", "I256", "Thing"]);
        let mut names = Vec::new();
        type_like_idents(
            "\"The `zerocopy` feature is unstable. Please pass RUSTFLAGS\"",
            &mut names,
        );
        assert!(names.is_empty(), "{names:?}");
        assert_eq!(
            (
                int_value("0u8"),
                int_value("0x1F"),
                int_value("1_000"),
                int_value("-1"),
                int_value("A + 1")
            ),
            (Some(0), Some(31), Some(1000), Some(-1), None)
        );
        assert_eq!(elide_lifetimes("From<&'a Fields>"), "From<&Fields>");
        assert_eq!(elide_lifetimes("PartialEq<&'a str>"), "PartialEq<&str>");
        assert_eq!(elide_lifetimes("Into<Cow<'a, str>>"), "Into<Cow<str>>");
        assert_eq!(elide_lifetimes("Fn(&'static str)"), "Fn(&'static str)");
        assert_eq!(
            stream
                .members
                .iter()
                .map(|m| (m.name.as_str(), m.kind.as_str(), m.signature.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (
                    "connect",
                    "method",
                    "async fn connect(addr: &str) -> io::Result<TcpStream>"
                ),
                ("impl Read", "impl", "impl Read for TcpStream")
            ]
        );
        // every field public: a literal can build it, so a new field breaks that
        assert!(get("net::Point").members.iter().all(|m| m.kind == "field"));
        assert!(
            get("net::Shutdown")
                .members
                .iter()
                .all(|m| m.kind == "member"),
            "non_exhaustive: variants can be added"
        );
        assert_eq!(
            get("net::Kind")
                .members
                .iter()
                .map(|m| (m.kind.as_str(), m.signature.as_str()))
                .collect::<Vec<_>>(),
            vec![("variant", "A(u8)"), ("variant", "B { x: u32 }")]
        );
        let service = get("net::Service");
        assert_eq!(
            service
                .members
                .iter()
                .map(|m| (m.name.as_str(), m.kind.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("Response", "required"),
                ("call", "required"),
                ("ready", "method")
            ]
        );
        assert_eq!(get("net::MAX").signature, "const MAX: usize");
    }

    #[test]
    fn re_exports_carry_the_api_they_name() {
        let items = api(&[
            ("src/lib.rs", "pub mod runtime;\nmod util;\npub use util::*;\npub use bytes::Bytes;\n"),
            ("src/runtime/mod.rs", "mod runtime;\npub use self::runtime::Runtime;\nmod builder;\npub use builder::Builder as RuntimeBuilder;\n"),
            ("src/runtime/runtime.rs", "pub struct Runtime { inner: u8 }\nimpl Runtime {\n    pub fn block_on<F: Future>(&self, f: F) -> F::Output { todo!() }\n}\n"),
            ("src/runtime/builder.rs", "pub use super::runtime::Runtime as Built;\npub struct Builder;\n"),
            ("src/util.rs", "pub fn helper() {}\npub struct Tool;\nfn private() {}\n"),
        ]);
        let get = |n: &str| {
            items.iter().find(|i| i.name == n).unwrap_or_else(|| {
                panic!(
                    "{n} missing: {:#?}",
                    items.iter().map(|i| &i.name).collect::<Vec<_>>()
                )
            })
        };
        // defined in a private module, its methods come with it
        let rt = get("runtime::Runtime");
        assert_eq!(
            rt.members
                .iter()
                .map(|m| m.signature.as_str())
                .collect::<Vec<_>>(),
            vec!["fn block_on<F: Future>(&self, f: F) -> F::Output"]
        );
        assert_eq!(get("runtime::RuntimeBuilder").kind, "struct");
        // a glob brings every public item of the module
        assert_eq!(get("helper").kind, "function");
        assert_eq!(get("Tool").kind, "struct");
        assert!(
            items.iter().all(|i| i.name != "private"
                && !i.name.starts_with("util::")
                && !i.name.starts_with("runtime::runtime::")),
            "{items:#?}"
        );
        // another crate's item: the re-export as written
        assert_eq!(
            (get("Bytes").kind.as_str(), get("Bytes").signature.as_str()),
            ("re-export", "pub use bytes::Bytes")
        );
    }

    #[test]
    fn impls_go_to_the_type_their_module_names() {
        let items = api(&[
            ("src/lib.rs", "pub mod mpsc;\npub mod watch;\nmacro_rules! doc { ($m:item) => { #[macro_export] $m }; }\ndoc! { macro_rules! join { () => {} } }\n"),
            ("src/mpsc.rs", "pub struct Receiver;\nimpl Receiver { pub fn recv(&mut self) {} }\n"),
            ("src/watch.rs", "mod imp;\npub struct Receiver;\n"),
            ("src/watch/imp.rs", "use super::Receiver;\nimpl Receiver { pub fn wait_for(&mut self) {} }\n"),
        ]);
        let members = |n: &str| {
            items
                .iter()
                .find(|i| i.name == n)
                .map(|i| i.members.iter().map(|m| m.name.clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        assert_eq!(members("mpsc::Receiver"), vec!["recv"]);
        assert_eq!(members("watch::Receiver"), vec!["wait_for"]);
        // defined inside a wrapper that exports it
        assert!(
            items.iter().any(|i| i.name == "join" && i.kind == "macro"),
            "{items:#?}"
        );
        let hidden = api(&[("src/lib.rs", "#[doc(hidden)]\npub mod support { pub fn poll_fn() {} }\n#[doc(hidden)]\npub fn internal() {}\npub fn open() {}\n")]);
        // doc(hidden) isn't API: kept, as internal (it still compiles for anyone naming it, so hiding it isn't a removal)
        assert_eq!(
            hidden
                .iter()
                .filter(|i| i.release.is_none())
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>(),
            vec!["open"],
            "doc(hidden) isn't API"
        );
        assert!(
            hidden
                .iter()
                .filter(|i| i.name != "open")
                .all(|i| i.release.as_deref() == Some("internal")),
            "{hidden:#?}"
        );
        let underscored = api(&[(
            "src/lib.rs",
            "pub mod _tutorial { pub fn chapter() {} }\npub fn open() {}\n",
        )]);
        assert_eq!(
            underscored
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>(),
            vec!["open"],
            "a _module isn't API"
        );
    }

    #[test]
    fn trait_impls_match_however_the_trait_is_written() {
        let old = api(&[("src/lib.rs", "pub struct Str;\nimpl From<std::string::String> for Str { fn from(_: std::string::String) -> Self { Str } }\nimpl std::fmt::Debug for Str {}\n")]);
        let new = api(&[("src/lib.rs", "use std::fmt::Debug;\npub struct Str;\nimpl From<String> for Str { fn from(_: String) -> Self { Str } }\nimpl Debug for Str {}\n")]);
        assert_eq!(crate::api::diff(&old, &new), vec![], "the same impls");
        assert_eq!(
            short_paths("From<&'_ std::string::String>"),
            "From<&'_ String>"
        );
    }

    /// a bindings crate's `extern "C"` functions and statics, also inside `cfg_if!` and inside a macro whose body
    /// takes attributes in type position (openssl-sys's `const_ptr_api!`), and a glob of a module only macros fill
    #[test]
    fn reads_foreign_items_and_macro_wrapped_ones() {
        let items = api(&[
            ("src/lib.rs", "pub use stack::*;\nmod stack;\nextern \"C\" { pub fn PEM_read(bio: *mut u8) -> i32; pub static ERR: i32; fn hidden(); }\ncfg_if::cfg_if! { if #[cfg(ossl300)] { pub struct Sha1(u8); } else { pub struct Sha1(u16); } }\nconst_ptr_api! { extern \"C\" { pub fn i2d_X509(x: #[const_ptr_if(ossl300)] X509, buf: *mut #[const_ptr_if(ossl110)] u8) -> i32; } }\n"),
            ("src/stack.rs", "stack!(stack_st_X509);\n"),
        ]);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        for n in ["PEM_read", "ERR", "Sha1", "i2d_X509"] {
            assert!(names.contains(&n), "{n} in {names:?}");
        }
        assert!(
            !names.contains(&"hidden") && !names.iter().any(|n| n.starts_with("* from")),
            "{names:?}"
        );
        assert_eq!(
            without_type_attrs("fn f (x : # [a (b)] X , y : * mut # [c] Y) ;"),
            "fn f (x :  X , y : * mut  Y) ;"
        );
        assert_eq!(
            without_type_attrs("# [cfg (x)] pub fn f () ;"),
            "# [cfg (x)] pub fn f () ;"
        );
    }

    #[test]
    fn tidies_token_text() {
        assert_eq!(
            tidy("fn add (a : u32 , b : Vec < u8 >) -> u32"),
            "fn add(a: u32, b: Vec<u8>) -> u32"
        );
        assert_eq!(tidy("fn pair () -> (u32 , u32)"), "fn pair() -> (u32, u32)");
        assert_eq!(
            tidy("fn f (x : & 'a mut [u8]) -> Option < & 'a str >"),
            "fn f(x: &'a mut [u8]) -> Option<&'a str>"
        );
        assert_eq!(
            tidy("type R = std :: io :: Result < () >"),
            "type R = std::io::Result<()>"
        );
    }
}
