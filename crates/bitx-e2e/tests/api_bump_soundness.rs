//! What a tag bumps by the API when a type's declarations merge or move (zod 3 → 4 shaped changes): a real break
//! still makes a major - an overload removed that wasn't a reduction, the const merged with an interface removed, a
//! class's static or constructor its new const visibly lacks, an `Error` member that may not come back the same type.

use crate::common;

use common::Helper;
use std::path::{Path, PathBuf};

/// `ui/schema` at `before`, tagged 2.0.0; then `after`, tagged: the version it got, and the tag's output.
fn bump(before: &str, after: &str) -> (String, String) {
    let h = Helper::new();
    h.write("ui/schema/index.ts", before);
    h.bit("add ui/schema");
    h.bit("tag schema --ver 2.0.0 -m first --skip-build");
    h.write("ui/schema/index.ts", after);
    let out = h.bit("tag -m changed --skip-build");
    let b = h.bitmap();
    (b["schema"]["version"].as_str().unwrap_or_default().to_string(), out)
}

#[test]
fn a_static_removed_beside_an_instance_member_of_its_name_is_a_major() {
    let (v, out) = bump("export class C {\n  static foo(a: string): void {}\n  foo(): void {}\n}\n", "export class C {\n  foo(): void {}\n}\n");
    assert_eq!(v, "3.0.0", "{out}");
}

#[test]
fn an_overload_whose_sibling_is_now_internal_is_a_major() {
    let (v, out) = bump(
        "export declare class C {\n  foo(a: string): void;\n  foo(a: number): void;\n}\n",
        "export declare class C {\n  /** @internal */\n  foo(a: string): void;\n}\n",
    );
    assert_eq!(v, "3.0.0", "{out}");
}

#[test]
fn the_const_merged_with_an_interface_removed_is_a_major() {
    let (v, out) = bump(
        "export interface Schema { parse(v: unknown): unknown }\nexport const Schema: { create(): Schema } = { create: () => null as any };\n",
        "export interface Schema { parse(v: unknown): unknown }\n",
    );
    assert_eq!(v, "3.0.0", "{out}");
}

#[test]
fn a_class_turned_interface_and_const_lacking_its_static_is_a_major() {
    let (v, out) = bump(
        "export class C {\n  static make(): C { return new C(); }\n  run(): void {}\n}\n",
        "export interface C {\n  run(): void;\n}\nexport const C: { other(): C } = null as any;\n",
    );
    assert_eq!(v, "3.0.0", "{out}");
}

#[test]
fn a_constructor_the_new_const_may_have_still_bumps_major() {
    let (v, out) = bump("export class C {\n  constructor(a: string) {}\n  run(): void {}\n}\n", "export interface C {\n  run(): void;\n}\nexport const C: Ctor<C> = null as any;\ntype Ctor<T> = { new (a: string): T };\n");
    assert_eq!(v, "3.0.0", "can't be shown not to break: {out}");
}

#[test]
fn an_error_getter_left_to_the_error_base_is_a_major() {
    let (v, out) = bump("export class AppError extends Error {\n  get message() { return 'x'; }\n}\n", "export class AppError extends Error {}\n");
    assert_eq!(v, "3.0.0", "its inferred type may not be `string`: {out}");
}

/// TypeScript from the bitx runtime (`BITX_E2E_TYPESCRIPT`, else under `~/.bitx/runtime`, the HOME set or the user's
/// own): the TypeScript pass needs it in the workspace
fn typescript() -> Option<PathBuf> {
    common::typescript_package()
}

/// As `bump`, with TypeScript installed in the workspace (the TypeScript pass runs): None when there's none to link
fn bump_with_typescript(before: &str, after: &str) -> Option<(String, String)> {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return None;
    };
    let h = Helper::new();
    std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
    h.write("ui/schema/index.ts", before);
    h.bit("add ui/schema");
    h.bit("tag schema --ver 2.0.0 -m first --skip-build");
    h.write("ui/schema/index.ts", after);
    let out = h.bit("tag -m changed --skip-build");
    let b = h.bitmap();
    Some((b["schema"]["version"].as_str().unwrap_or_default().to_string(), out))
}

#[cfg(unix)]
fn symlink(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(from, to)
}
#[cfg(windows)]
fn symlink(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(from, to)
}

/// An interface and the const of its name, both changed: TypeScript finds the interface the same and the const's type
/// broken - each verdict goes to its own change, not the interface's to both (they share a name)
#[test]
fn a_const_break_beside_its_compatible_interface_is_a_major() {
    let Some((v, out)) = bump_with_typescript(
        "interface A { run(): void }\ninterface B { run(): void }\nexport interface X extends A {}\nexport const X: { make(a: string): X } = { make: () => null as any };\n",
        "interface A { run(): void }\ninterface B { run(): void }\nexport interface X extends B {}\nexport const X: { make(a: number): X } = { make: () => null as any };\n",
    ) else {
        return;
    };
    assert_eq!(v, "3.0.0", "{out}");
}

/// A static `message` removed from a class extending `Error`: `Error` has no static of that name - a major
#[test]
fn a_static_error_member_removed_is_a_major() {
    let (v, out) = bump("export class AppError extends Error {\n  static message: string = 'x';\n}\n", "export class AppError extends Error {}\n");
    assert_eq!(v, "3.0.0", "{out}");
}

/// The const merged with an interface, its type left to inference: TypeScript compares what it resolves to - a
/// method's parameter narrowed there is a major
#[test]
fn an_inferred_const_merged_with_an_interface_is_compared_by_typescript() {
    let Some((v, out)) = bump_with_typescript(
        "function makeX() {\n  return { create(a: string) { return a; } };\n}\nexport interface X { run(): void }\nexport const X = makeX();\n",
        "function makeX() {\n  return { create(a: number) { return a; } };\n}\nexport interface X { run(): void }\nexport const X = makeX();\n",
    ) else {
        return;
    };
    assert_eq!(v, "3.0.0", "{out}");
}

/// A method's overload removed while another stays: calls of the one removed break - a major
#[test]
fn a_method_overload_removed_is_a_major() {
    let (v, out) = bump("export declare class C {\n  foo(a: string): void;\n  foo(a: number): void;\n}\n", "export declare class C {\n  foo(a: string): void;\n}\n");
    assert_eq!(v, "3.0.0", "{out}");
    let (v, out) = bump("export declare class C {\n  constructor(a: string);\n  constructor(a: number);\n}\n", "export declare class C {\n  constructor(a: string);\n}\n");
    assert_eq!(v, "3.0.0", "a constructor's: {out}");
}

/// An interface and a const of its name that became a class: a key of the const the class has no static for is
/// removed - a major, without TypeScript
#[test]
fn an_interface_and_const_turned_class_lacking_a_key_is_a_major() {
    let (v, out) = bump(
        "export interface Schema { parse(v: unknown): unknown }\nexport const Schema: { create(): Schema } = { create: () => null as any };\n",
        "export class Schema {\n  parse(v: unknown): unknown { return v; }\n}\n",
    );
    assert_eq!(v, "3.0.0", "{out}");
}

/// A class's `_` field changed (internal API: an untyped one holding a function, which the class's text doesn't show)
/// beside a field typed by an internal type that narrowed: the class's members are still compared through the type
/// they name - `setConfig`'s callers passing `a: number` break - a major (the export reviewed: TypeScript runs)
#[test]
fn a_member_taking_a_narrowed_type_beside_a_changed_underscore_field_is_a_major() {
    let Some((v, out)) = bump_with_typescript(
        "export interface _Config { a: string | number }\nexport const version: string = '1';\nexport class Client {\n  _make = (c: _Config): _Config => c;\n  setConfig = (c: _Config): void => {};\n}\n",
        "export interface _Config { a: string }\nexport const version: string | number = '1';\nexport class Client {\n  _make = (c: _Config, n?: number): _Config => c;\n  setConfig = (c: _Config): void => {};\n}\n",
    ) else {
        return;
    };
    assert_eq!(v, "3.0.0", "{out}");
}

/// The const merged with an interface, its type taking an internal type that narrowed while the interface names
/// none: the const is compared through it - declared before the interface, and exported with it by `export { X }` -
/// a major
#[test]
fn a_const_taking_a_narrowed_type_beside_its_interface_is_a_major() {
    for shape in ["export const X: (c: _Config) => X = null as any;\nexport interface X { run(): void }\n", "interface X { run(): void }\nconst X: (c: _Config) => X = null as any;\nexport { X };\n"] {
        let Some((v, out)) = bump_with_typescript(
            &format!("export interface _Config {{ a: string | number }}\nexport const version: string = '1';\n{shape}"),
            &format!("export interface _Config {{ a: string }}\nexport const version: string | number = '1';\n{shape}"),
        ) else {
            return;
        };
        assert_eq!(v, "3.0.0", "{shape}\n{out}");
    }
}

/// A dependency's type narrowed, and a dependent (its text the same) whose const - merged with an interface of its
/// name - takes it: the dependent's API narrowed through it - declared before the interface, exported by
/// `export { X }`, or after an interface - a major for the auto-tagged dependent
#[test]
fn a_dependents_const_beside_its_interface_narrowed_through_a_dependency_is_a_major() {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    for shape in [
        "export const X: (c: Config) => X = null as any;\nexport interface X { run(): void }\n",
        "interface X { run(): void }\nconst X: (c: Config) => X = null as any;\nexport { X };\n",
        "export interface X { run(): void }\nexport const X: (c: Config) => X = null as any;\n",
    ] {
        let h = Helper::new();
        std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
        symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
        h.write("ui/dep/index.ts", "export interface Config { a: string | number }\n");
        h.write("ui/schema/index.ts", &format!("import type {{ Config }} from '@my-scope/dep';\n{shape}"));
        h.bit("add ui/dep");
        h.bit("add ui/schema");
        h.bit("link");
        h.bit("tag --ver 2.0.0 -m first --skip-build");
        h.write("ui/dep/index.ts", "export interface Config { a: string }\n");
        let out = h.bit("tag -m changed --skip-build");
        let b = h.bitmap();
        assert_eq!(b["dep"]["version"].as_str(), Some("3.0.0"), "{out}");
        assert_eq!(b["schema"]["version"].as_str(), Some("3.0.0"), "{shape}\n{out}");
    }
}

/// A public const removed beside an `@internal` interface of its name: the const is public API - a major
#[test]
fn a_public_const_removed_beside_an_internal_interface_is_a_major() {
    let (v, out) = bump(
        "/** @internal */\nexport interface X { run(): void }\nexport const X: { make(): X } = null as any;\n",
        "/** @internal */\nexport interface X { run(): void }\n",
    );
    assert_eq!(v, "3.0.0", "{out}");
}

/// `cause` removed from a class extending `Error`: lib es2022's, which the target may not have - a major
#[test]
fn an_error_cause_removed_is_a_major() {
    let (v, out) = bump("export class AppError extends Error {\n  cause?: unknown;\n}\n", "export class AppError extends Error {}\n");
    assert_eq!(v, "3.0.0", "{out}");
}

/// A function declared before the interface of its name, both exported by `export { X }`, removed while the
/// interface stays: the value is gone - a major
#[test]
fn a_function_removed_beside_its_interface_is_a_major() {
    let (v, out) = bump(
        "function X(): X { return null as any; }\ninterface X { run(): void }\nexport { X };\n",
        "interface X { run(): void }\nexport { X };\n",
    );
    assert_eq!(v, "3.0.0", "{out}");
}

/// An interface removed while the const of its name stays (neither has members): the type is gone - a major
#[test]
fn an_interface_removed_beside_its_kept_const_is_a_major() {
    let (v, out) = bump("export interface X {}\nexport const X = 1;\n", "export const X = 1;\n");
    assert_eq!(v, "3.0.0", "{out}");
}

/// An interface and the const of its name, a key the interface also declares added to the const (`m`), and an
/// internal type the interface's method returns changed incompatibly: the key's change is the const's - the
/// interface, its text the same, is still compared through the type it names - a major
#[test]
fn a_const_key_the_interface_also_has_beside_a_type_broken_through_the_interface_is_a_major() {
    let Some((v, out)) = bump_with_typescript(
        "export interface _Dep { a: string }\nexport interface X { m: number; get(): _Dep }\nexport const X = { k: 1 };\n",
        "export interface _Dep { a: number }\nexport interface X { m: number; get(): _Dep }\nexport const X = { k: 1, m: 1 };\n",
    ) else {
        return;
    };
    assert_eq!(v, "3.0.0", "{out}");
}

// A class with private members deep inside a type (compared by identity across the two versions, even unchanged):
// whatever really changed beside it, or inside the type around it, still makes a major - and a type that reads the
// same is never "the same type" for naming such a class.

/// `L1 → L2 → … → Ln → Err` (a class with a private field): `Err` is n + 1 levels below a type with `l1: L1`
fn chain(n: usize) -> String {
    let mut s = String::from("export class Err { private x = 1; }\n");
    for i in 1..=n {
        if i == n {
            s.push_str(&format!("export interface L{i} {{ e: Err }}\n"));
        } else {
            s.push_str(&format!("export interface L{i} {{ next: L{} }}\n", i + 1));
        }
    }
    s
}

/// A parameter narrowed beside one naming the class deep inside: the narrowed one is still compared
#[test]
fn a_parameter_narrowed_beside_one_naming_a_deep_class_is_a_major() {
    for n in [6, 14] {
        let before = format!("{}export interface Options {{ l1: L1 }}\nexport function f(o: Options, n: number | string): void {{}}\n", chain(n));
        let after = format!("{}export interface Options {{ l1: L1 }}\nexport function f(o: Options, n: number): void {{}}\n", chain(n));
        let Some((v, out)) = bump_with_typescript(&before, &after) else { return };
        assert_eq!(v, "3.0.0", "n={n}: {out}");
    }
}

/// A member gone from the return type beside a parameter naming the class deep inside
#[test]
fn a_return_type_narrowed_beside_a_parameter_naming_a_deep_class_is_a_major() {
    for n in [6, 14] {
        let before = format!("{}export interface Options {{ l1: L1 }}\nexport function f(o: Options): {{ a: string; b: number }} {{ return null as any; }}\n", chain(n));
        let after = format!("{}export interface Options {{ l1: L1 }}\nexport function f(o: Options): {{ a: string }} {{ return null as any; }}\n", chain(n));
        let Some((v, out)) = bump_with_typescript(&before, &after) else { return };
        assert_eq!(v, "3.0.0", "n={n}: {out}");
    }
}

/// An options type narrowed (`a: string | number` → `a: string`) that also holds the class deep inside, taken by an
/// export whose text is unchanged: internal (its own change only reviewed), not exported, or a member's parameter
#[test]
fn an_options_type_narrowed_beside_a_deep_class_is_a_major() {
    for n in [0, 3, 6, 14] {
        let (c, field) = if n == 0 { (String::new(), "") } else { (chain(n), " l1: L1;") };
        let before = format!("{c}interface Options {{ a: string | number;{field} }}\nexport function f(o: Options): void {{}}\n");
        let after = format!("{c}interface Options {{ a: string;{field} }}\nexport function f(o: Options): void {{}}\n");
        let Some((v, out)) = bump_with_typescript(&before, &after) else { return };
        assert_eq!(v, "3.0.0", "unexported, n={n}: {out}");
    }
    for n in [3, 6, 14] {
        let before = format!("{}export interface _Config {{ a: string | number; l1: L1 }}\nexport const version: string = '1';\nexport class Client {{\n  _make = (c: _Config): _Config => c;\n  setConfig = (c: _Config): void => {{}};\n}}\n", chain(n));
        let after = format!("{}export interface _Config {{ a: string; l1: L1 }}\nexport const version: string | number = '1';\nexport class Client {{\n  _make = (c: _Config, n?: number): _Config => c;\n  setConfig = (c: _Config): void => {{}};\n}}\n", chain(n));
        let Some((v, out)) = bump_with_typescript(&before, &after) else { return };
        assert_eq!(v, "3.0.0", "internal, n={n}: {out}");
    }
}

/// An internal alias inside the options narrowed (`'a' | 'b'` → `'a'`), the class deep inside beside it
#[test]
fn an_internal_alias_narrowed_inside_options_beside_a_deep_class_is_a_major() {
    for n in [6, 14] {
        let before = format!("{}type _Mode = 'a' | 'b';\nexport interface Options {{ inner: {{ mode: _Mode }}; l1: L1 }}\nexport function f(o: Options): void {{}}\n", chain(n));
        let after = format!("{}type _Mode = 'a';\nexport interface Options {{ inner: {{ mode: _Mode }}; l1: L1 }}\nexport function f(o: Options): void {{}}\n", chain(n));
        let Some((v, out)) = bump_with_typescript(&before, &after) else { return };
        assert_eq!(v, "3.0.0", "n={n}: {out}");
    }
}

/// A class with a private member whose public method's parameter narrowed, taken by a function
#[test]
fn a_private_member_class_whose_method_narrowed_is_a_major() {
    let Some((v, out)) = bump_with_typescript(
        "export class Client { private k = 1; send(a: string | number): void {} }\nexport function use(c: Client): void {}\n",
        "export class Client { private k = 1; send(a: string): void {} }\nexport function use(c: Client): void {}\n",
    ) else {
        return;
    };
    assert_eq!(v, "3.0.0", "{out}");
}

/// An overload removed whose parameter names the class deep inside
#[test]
fn an_overload_removed_naming_a_deep_class_is_a_major() {
    let before = format!("{}export interface Options {{ l1: L1 }}\nexport declare function f(o: Options): void;\nexport declare function f(o: Options, n: number): void;\n", chain(14));
    let after = format!("{}export interface Options {{ l1: L1 }}\nexport declare function f(o: Options): void;\n", chain(14));
    let Some((v, out)) = bump_with_typescript(&before, &after) else { return };
    assert_eq!(v, "3.0.0", "{out}");
}

/// A dependency's type narrowed, holding the class deep inside: the dependent taking it, its text unchanged, is a
/// major too
#[test]
fn a_dependency_type_narrowed_beside_a_deep_class_makes_its_dependent_a_major() {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    for n in [3, 6, 14] {
        let h = Helper::new();
        std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
        symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
        h.write("ui/dep/index.ts", &format!("{}export interface Config {{ a: string | number; l1: L1 }}\n", chain(n)));
        h.write("ui/schema/index.ts", "import type { Config } from '@my-scope/dep';\nexport function make(c: Config): void {}\n");
        h.bit("add ui/dep");
        h.bit("add ui/schema");
        h.bit("link");
        h.bit("tag --ver 2.0.0 -m first --skip-build");
        h.write("ui/dep/index.ts", &format!("{}export interface Config {{ a: string; l1: L1 }}\n", chain(n)));
        let out = h.bit("tag -m changed --skip-build");
        let b = h.bitmap();
        assert_eq!(b["dep"]["version"], "3.0.0", "n={n}: {out}");
        assert_eq!(b["schema"]["version"], "3.0.0", "n={n}: {out}");
    }
}

/// A generic interface whose members instantiate it with ever longer arguments (`N<[T, 0]>`, `N<[T, 1]>`…): looking
/// through it for classes stops at its budget - quickly, and TypeScript's verdict on the rest still comes
#[test]
fn a_recursive_generic_is_judged_quickly() {
    for b in [3, 4] {
        let members: String = (0..b).map(|i| format!("m{i}: N<[T, {i}]>; ")).collect();
        let decl = format!("export interface N<T> {{ {members}v: T }}\n");
        let started = std::time::Instant::now();
        let Some((v, out)) = bump_with_typescript(&format!("{decl}export function f(x: N<string>, y: string): void {{}}\n"), &format!("{decl}export function f(x: N<string>, y: string | number): void {{}}\n")) else {
            return;
        };
        let took = started.elapsed();
        // (the walk to depth 12 took 16-23 s here, and lost TypeScript's verdicts)
        assert!(took < std::time::Duration::from_secs(45), "b={b}: {took:?}: {out}");
        assert!(out.contains("the new type fits everywhere the old one was used (TypeScript)"), "b={b}: TypeScript's verdict: {out}");
        assert_eq!(v, "2.1.0", "b={b}: a parameter only widened: {out}");
    }
}

/// As `bump_with_typescript`, with `ui/schema`'s files: `before` written and tagged 2.0.0, then `after` written over
/// them and tagged
fn bump_files_with_typescript(before: &[(&str, &str)], after: &[(&str, &str)]) -> Option<(String, String)> {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return None;
    };
    let h = Helper::new();
    std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
    for (f, c) in before {
        h.write(&format!("ui/schema/{f}"), c);
    }
    h.bit("add ui/schema");
    h.bit("tag schema --ver 2.0.0 -m first --skip-build");
    for (f, c) in after {
        h.write(&format!("ui/schema/{f}"), c);
    }
    let out = h.bit("tag -m changed --skip-build");
    let b = h.bitmap();
    Some((b["schema"]["version"].as_str().unwrap_or_default().to_string(), out))
}

/// A module augmentation that narrowed (or lost) a member of an interface declared in a file both versions have byte
/// for byte: that file isn't one declaration for both - each version's augmentation is its own
#[test]
fn an_augmentation_narrowed_into_an_unchanged_file_is_a_major() {
    let opts = "export interface Options { a: string }\n";
    let index = |y: &str| format!("import './aug';\nimport type {{ Options }} from './opts';\nexport type {{ Options }} from './opts';\nexport function f(o: Options, y: {y}): void {{}}\n");
    let aug = |members: &str| format!("export {{}};\ndeclare module './opts' {{\n  interface Options {{ {members} }}\n}}\n");
    for (b0, b1) in [("b: string | number", "b: string"), ("b: string", "c: number")] {
        let Some((v, out)) = bump_files_with_typescript(&[("opts.ts", opts), ("aug.ts", &aug(b0)), ("index.ts", &index("string"))], &[("aug.ts", &aug(b1)), ("index.ts", &index("string | number"))]) else { return };
        assert_eq!(v, "3.0.0", "{b0} → {b1}: {out}");
    }
}

/// A member narrowed far down a large graph of interfaces: the look for classes runs out of its budget, and the
/// types are compared by assignability (not left to an identity review that's then dropped)
#[test]
fn a_member_narrowed_past_the_walk_budget_is_a_major() {
    let graph = |n: usize, last: &str| {
        let mut s = String::new();
        for i in 0..n {
            let props: String = (1..=8).map(|k| format!("p{k}: T{}; ", (i * 7 + k * 131) % n)).collect();
            let extra = if i == n - 1 { format!("z: {last}; ") } else { String::new() };
            s.push_str(&format!("interface T{i} {{ {props}{extra}}}\n"));
        }
        s
    };
    for n in [300, 1000] {
        let src = |last: &str| format!("{}export interface _Root {{ r: T0 }}\nexport function f(x: _Root): void {{}}\n", graph(n, last));
        let Some((v, out)) = bump_with_typescript(&src("string | number"), &src("string")) else { return };
        assert_eq!(v, "3.0.0", "_Root, n={n}: {out}");
    }
    let src = |last: &str| format!("{}export function f(x: T0): void {{}}\n", graph(1500, last));
    let Some((v, out)) = bump_with_typescript(&src("string | number"), &src("string")) else { return };
    assert_eq!(v, "3.0.0", "unexported: {out}");
}

/// A class with a private member that changed: its members are compared one by one - a method's parameter narrowed
/// through a `_` alias, a property narrowed in a class callers create, a method gone - each a major
#[test]
fn a_changed_class_compared_by_identity_is_compared_member_by_member() {
    let cases = [
        ("_ alias in a method", "type _Mode = 'a' | 'b';\nexport class Client { private k = 1; set(m: _Mode): void {} }\nexport function use(c: Client): void {}\n", "type _Mode = 'a';\nexport class Client { private k = 1; set(m: _Mode): void {} }\nexport function use(c: Client): void {}\n"),
        ("_ class", "export class _Config { private k = 1; a: string | number = 1; }\nexport const version: string = '1';\nexport class Client {\n  _make = (c: _Config): _Config => c;\n  setConfig = (c: _Config): void => {};\n}\n", "export class _Config { private k = 1; a: string = ''; }\nexport const version: string | number = '1';\nexport class Client {\n  _make = (c: _Config, n?: number): _Config => c;\n  setConfig = (c: _Config): void => {};\n}\n"),
        ("local class", "class Config { private k = 1; a: string | number = 1; }\nexport function f(c: Config): void {}\n", "class Config { private k = 1; a: string = ''; }\nexport function f(c: Config): void {}\n"),
        ("local class method removed", "class Config { private k = 1; run(): void {} }\nexport function make(): Config { return new Config(); }\n", "class Config { private k = 1; }\nexport function make(): Config { return new Config(); }\n"),
    ];
    for (what, before, after) in cases {
        let Some((v, out)) = bump_with_typescript(before, after) else { return };
        assert_eq!(v, "3.0.0", "{what}: {out}");
    }
}

/// A dependency's class narrowed (a field) or with a method gone: the dependent taking or returning it is a major
#[test]
fn a_dependency_class_narrowed_makes_its_dependent_a_major() {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    for (what, dep_before, dep_after, schema) in [
        ("param", "export class Config { private k = 1; a: string | number = 1; }\n", "export class Config { private k = 1; a: string = ''; }\n", "import { Config } from '@my-scope/dep';\nexport function make(c: Config): void {}\n"),
        ("return, method removed", "export class Config { private k = 1; run(): void {} }\n", "export class Config { private k = 1; }\n", "import { Config } from '@my-scope/dep';\nexport function make(): Config { return new Config(); }\n"),
    ] {
        let h = Helper::new();
        std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
        symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
        h.write("ui/dep/index.ts", dep_before);
        h.write("ui/schema/index.ts", schema);
        h.bit("add ui/dep");
        h.bit("add ui/schema");
        h.bit("link");
        h.bit("tag --ver 2.0.0 -m first --skip-build");
        h.write("ui/dep/index.ts", dep_after);
        let out = h.bit("tag -m changed --skip-build");
        assert_eq!(h.bitmap()["schema"]["version"], "3.0.0", "{what}: {out}");
    }
}

/// Module augmentations however they're written - `module './opts'` in a .d.ts (no `declare`), a comment between the
/// words, `export declare module` - or reached however the augmenting file is (an import type, `import = require`),
/// or there only in the old version: the augmented file is each version's own, and a member narrowed there is a major
#[test]
fn an_augmentation_however_written_or_reached_is_a_major() {
    let opts = "export interface Options { a: string }\n";
    let index = |import: &str, y: &str| format!("{import}\nimport type {{ Options }} from './opts';\nexport function f(o: Options, y: {y}): void {{}}\n");
    let aug = |head: &str, b: &str| format!("export {{}};\n{head} './opts' {{\n  interface Options {{ b: {b} }}\n}}\n");
    let cases: [(&str, &str, &str, &str); 5] = [
        ("no declare, .d.ts", "aug.d.ts", "module", "import './aug';"),
        ("a comment between", "aug.ts", "declare /* x */ module", "import './aug';"),
        ("export declare, beside declare global", "aug.ts", "declare global { interface Window { q?: number } }\nexport declare /**/ module", "import './aug';"),
        ("an import type", "aug.ts", "declare module", "type _A = typeof import('./aug');"),
        ("import = require", "aug.ts", "declare module", "import A = require('./aug');"),
    ];
    for (what, file, head, import) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("opts.ts", opts), (file, &aug(head, "string | number")), ("index.ts", &index(import, "string"))], &[(file, &aug(head, "string")), ("index.ts", &index(import, "string | number"))]) else { return };
        assert_eq!(v, "3.0.0", "{what}: {out}");
    }
    // the augmenting file gone in the new version
    let Some(ts) = typescript() else { return };
    let h = Helper::new();
    std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
    h.write("ui/schema/opts.ts", opts);
    h.write("ui/schema/aug.ts", &aug("declare module", "number"));
    h.write("ui/schema/index.ts", &index("import './aug';", "string"));
    h.bit("add ui/schema");
    h.bit("tag schema --ver 2.0.0 -m first --skip-build");
    h.remove("ui/schema/aug.ts");
    h.write("ui/schema/index.ts", &index("", "string | number"));
    let out = h.bit("tag -m changed --skip-build");
    assert_eq!(h.bitmap()["schema"]["version"], "3.0.0", "old only: {out}");
}

/// An unchanged class with a private field deep in an export's options, the export's type now written out (a review
/// for TypeScript): the files the versions share keep it one class - a patch - beside `declare global`, a theme
/// augmentation of an installed package, or a JSON import. An augmentation of a file of the package stops only that.
#[test]
fn sharing_unchanged_files_survives_globals_package_augmentations_and_json() {
    let errors = "export class HTTPError extends Error { #status = 0; get status(): number { return this.#status; } }\n";
    let hooks = "import type { HTTPError } from './errors';\nexport type Hooks = { beforeError?: ((e: HTTPError) => HTTPError)[] };\nexport type Options = { retries?: number; hooks?: Hooks };\n";
    let index = |extra: &str, ret: &str| format!("{extra}import type {{ Options }} from './hooks';\nexport type {{ Options }} from './hooks';\nexport {{ HTTPError }} from './errors';\nexport function f(o?: Options){ret} {{ }}\n");
    let tsconfig = r#"{ "compilerOptions": { "strict": true, "module": "esnext", "moduleResolution": "bundler", "resolveJsonModule": true } }"#;
    let cases: [(&str, Vec<(&str, &str)>, &str); 4] = [
        ("nothing else", vec![], ""),
        ("declare global", vec![("glob.ts", "export {};\ndeclare global { interface Window { myThing?: number } }\n")], "import './glob';\n"),
        ("an installed package's theme", vec![("theme.ts", "export {};\ndeclare module 'some-lib' { interface Theme { color: string } }\n")], "import './theme';\n"),
        ("a JSON import", vec![("data.json", "{ \"a\": 1 }\n")], "import data from './data.json';\nexport const size = data.a;\n"),
    ];
    for (what, files, extra) in cases {
        let Some(ts) = typescript() else {
            common::skipped_without_typescript(module_path!());
            return;
        };
        let h = Helper::new();
        std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
        symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
        h.write("node_modules/some-lib/package.json", r#"{ "name": "some-lib", "version": "1.0.0", "types": "index.d.ts" }"#);
        h.write("node_modules/some-lib/index.d.ts", "export interface Theme {}\n");
        h.write("ui/schema/tsconfig.json", tsconfig);
        h.write("ui/schema/errors.ts", errors);
        h.write("ui/schema/hooks.ts", hooks);
        for (f, c) in &files {
            h.write(&format!("ui/schema/{f}"), c);
        }
        h.write("ui/schema/index.ts", &index(extra, ""));
        h.bit("add ui/schema");
        h.bit("tag schema --ver 2.0.0 -m first --skip-build");
        h.write("ui/schema/index.ts", &index(extra, ": void"));
        let out = h.bit("tag -m changed --skip-build");
        assert_eq!(h.bitmap()["schema"]["version"], "2.0.1", "{what}: {out}");
    }
}

/// A class's protected and static members and its constructor are compared too: a parameter narrowed through a `_`
/// alias or an unexported interface, with a private field or without one, is a major
#[test]
fn a_class_constructor_protected_or_static_member_narrowed_is_a_major() {
    let cases = [
        ("protected method", "type _Mode = 'a' | 'b';\nexport class Base { private k = 1; protected set(m: _Mode): void {} }\n", "type _Mode = 'a';\nexport class Base { private k = 1; protected set(m: _Mode): void {} }\n"),
        ("static method", "type _Mode = 'a' | 'b';\nexport class Base { private k = 1; static make(m: _Mode): void {} }\n", "type _Mode = 'a';\nexport class Base { private k = 1; static make(m: _Mode): void {} }\n"),
        ("method returning a `_` type that lost a member", "interface _Res { a: string; b: number }\nexport class Base { private k = 1; get(): _Res { return null as any; } }\n", "interface _Res { a: string }\nexport class Base { private k = 1; get(): _Res { return null as any; } }\n"),
        ("method, no private field", "type _Mode = 'a' | 'b';\nexport class Base { set(m: _Mode): void {} }\n", "type _Mode = 'a';\nexport class Base { set(m: _Mode): void {} }\n"),
        ("constructor, `_` alias", "type _Mode = 'a' | 'b';\nexport class Base { private k = 1; constructor(m: _Mode) {} }\n", "type _Mode = 'a';\nexport class Base { private k = 1; constructor(m: _Mode) {} }\n"),
        ("constructor, unexported interface", "interface Opts { a: string | number }\nexport class Client { private k = 1; constructor(o: Opts) {} }\n", "interface Opts { a: string }\nexport class Client { private k = 1; constructor(o: Opts) {} }\n"),
        ("constructor, no private field", "interface Opts { a: string | number }\nexport class Client { constructor(o: Opts) {} }\n", "interface Opts { a: string }\nexport class Client { constructor(o: Opts) {} }\n"),
        ("constructor, `_` exported interface", "export interface _Opts { a: string | number }\nexport class Client { private k = 1; constructor(o: _Opts) {} }\n", "export interface _Opts { a: string }\nexport class Client { private k = 1; constructor(o: _Opts) {} }\n"),
    ];
    for (what, before, after) in cases {
        let Some((v, out)) = bump_with_typescript(before, after) else { return };
        assert_eq!(v, "3.0.0", "{what}: {out}");
    }
}

/// An augmentation of a module that re-exports the interface (`export *`, `export { Options }`, one level or two, or
/// the entry itself - a plugin registry's shape) adds to the declaration where it is: that file, unchanged, is each
/// version's own too, and a member narrowed there is a major
#[test]
fn an_augmentation_of_a_reexporting_module_is_a_major() {
    let opts = "export interface Options { a: string }\n";
    let aug = |target: &str, b: &str| format!("export {{}};\ndeclare module '{target}' {{\n  interface Options {{ b: {b} }}\n}}\n");
    let index = |from: &str, y: &str| format!("import './aug';\nimport type {{ Options }} from '{from}';\nexport type {{ Options }} from '{from}';\nexport function f(o: Options, y: {y}): void {{}}\n");
    let star = "export * from './opts';\n";
    let named = "export type { Options } from './opts';\n";
    let cases: Vec<(&str, Vec<(&str, &str)>, &str)> = vec![
        ("export *", vec![("api.ts", star)], "./api"),
        ("export { Options }", vec![("api.ts", named)], "./api"),
        ("export * twice", vec![("api.ts", star), ("top.ts", "export * from './api';\n")], "./top"),
        ("export { Options } twice", vec![("api.ts", named), ("top.ts", "export type { Options } from './api';\n")], "./top"),
        ("export * then export { Options }", vec![("api.ts", star), ("top.ts", "export type { Options } from './api';\n")], "./top"),
    ];
    for (what, files, target) in cases {
        let mut before: Vec<(&str, String)> = vec![("opts.ts", opts.to_string()), ("aug.ts", aug(target, "string | number")), ("index.ts", index(target, "string"))];
        before.extend(files.iter().map(|(f, c)| (*f, c.to_string())));
        let after: Vec<(&str, String)> = vec![("aug.ts", aug(target, "string")), ("index.ts", index(target, "string | number"))];
        let (before, after): (Vec<(&str, &str)>, Vec<(&str, &str)>) = (before.iter().map(|(f, c)| (*f, c.as_str())).collect(), after.iter().map(|(f, c)| (*f, c.as_str())).collect());
        let Some((v, out)) = bump_files_with_typescript(&before, &after) else { return };
        assert_eq!(v, "3.0.0", "{what}: {out}");
    }
    // the entry itself augmented, re-exporting the interface
    let index = |y: &str| format!("import './aug';\nimport type {{ Options }} from './opts';\nexport * from './opts';\nexport function f(o: Options, y: {y}): void {{}}\n");
    let Some((v, out)) = bump_files_with_typescript(&[("opts.ts", opts), ("aug.ts", &aug("./index", "string | number")), ("index.ts", &index("string"))], &[("aug.ts", &aug("./index", "string")), ("index.ts", &index("string | number"))]) else { return };
    assert_eq!(v, "3.0.0", "the entry: {out}");
}

/// A method of an interface consumers implement, its parameter now a type unrelated to the old one (a shape, or a class
/// declared in a file both versions share): `class P implements Plugin` and an object literal stop compiling - a major.
/// A parameter widened or narrowed still takes the old implementations - not a major.
#[test]
fn a_consumer_implemented_method_taking_an_unrelated_type_is_a_major() {
    let plugin = |p: &str| format!("import type {{ Ctx, Other }} from './ctx';\nexport type {{ Ctx, Other }} from './ctx';\nexport interface Plugin {{ run(ctx: {p}): void }}\nexport function use(p: Plugin): void {{}}\n");
    let ctx = "export class Ctx { private k = 1; name(): string { return ''; } }\nexport class Other { private j = 1; id(): number { return 1; } }\n";
    for (what, before, after, major) in [
        ("a shape", "{ a: string }", "{ b: number }", true),
        ("a class", "Ctx", "Other", true),
        ("fewer arguments than an implementation needs", "Ctx, extra: string", "Ctx", true),
        ("widened", "{ a: string }", "{ a: string | number }", false),
        ("narrowed", "{ a: string | number }", "{ a: string }", false),
    ] {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", ctx), ("index.ts", &plugin(before))], &[("index.ts", &plugin(after))]) else { return };
        if major {
            assert_eq!(v, "3.0.0", "{what}: {out}");
        } else {
            assert_ne!(v, "3.0.0", "{what}: {out}");
        }
    }
}

/// Many files augmenting the entry that re-exports many more (a plugin registry's shape), and plugin-style ones
/// augmenting an installed package (`declare module 'some-lib'`): each file walked once, not once per augmentation -
/// and sharing stays on for the installed package's
#[test]
fn many_augmentations_of_a_reexporting_entry_are_judged_quickly() {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    let (n, m) = (600usize, 150usize);
    let h = Helper::new();
    std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
    h.write("node_modules/some-lib/package.json", r#"{ "name": "some-lib", "version": "1.0.0", "types": "index.d.ts" }"#);
    h.write("node_modules/some-lib/index.d.ts", "export interface Theme {}\n");
    let mut idx = String::new();
    for i in 0..n {
        let next = (i + 1) % n;
        h.write(&format!("ui/schema/f{i}.ts"), &format!("import type {{ T{next} }} from './f{next}';\nexport interface T{i} {{ a: string; n?: T{next} }}\n"));
        idx.push_str(&format!("export * from './f{i}';\n"));
    }
    for j in 0..m {
        h.write(&format!("ui/schema/aug{j}.ts"), &format!("export {{}};\ndeclare module './index' {{\n  interface T{j} {{ x{j}?: string }}\n}}\n"));
        h.write(&format!("ui/schema/plugin{j}.ts"), &format!("export {{}};\ndeclare module 'some-lib' {{\n  interface Theme {{ p{j}?: string }}\n}}\n"));
        idx.push_str(&format!("import './aug{j}';\nimport './plugin{j}';\n"));
    }
    let ix = |y: &str| format!("{idx}export function g(y: {y}): void {{}}\n");
    h.write("ui/schema/index.ts", &ix("string"));
    h.bit("add ui/schema");
    h.bit("tag schema --ver 2.0.0 -m first --skip-build");
    h.write("ui/schema/index.ts", &ix("string | number"));
    let started = std::time::Instant::now();
    let out = h.bit("tag -m changed --skip-build");
    let took = started.elapsed();
    assert_eq!(h.bitmap()["schema"]["version"], "2.1.0", "{out}");
    // (well under a minute on a debug build; minutes when each augmentation walked every file again)
    assert!(took < std::time::Duration::from_secs(150), "took {took:?}: {out}");
}

/// A member of an interface consumers implement (`use(p: Plugin)`), at `member` before and after
fn plugin_member(member: &str) -> String {
    format!("export interface Plugin {{\n  {member}\n}}\nexport function use(p: Plugin): void {{}}\n")
}

/// Changes to what a consumer-implemented member receives, judged as `class P implements Plugin` and an object
/// literal compile under `strict`: a method's parameters both ways, a function-typed property's strictly, a generic
/// method's type parameter unified with the new one's (not compared alone, where the two never match)
const IMPLEMENTED_MAJOR: &[(&str, &str, &str)] = &[
    ("an unrelated primitive", "run(x: string): void;", "run(x: number): void;"),
    ("an unrelated shape, the return wider", "run(x: { a: string }): string;", "run(x: { b: number }): string | number;"),
    ("an unrelated shape", "run(ctx: { a: string }): void;", "run(ctx: { b: number }): void;"),
    ("an unrelated parameter, the return now void", "run(x: string): string;", "run(x: number): void;"),
    ("a generic method's callback taking less", "run<T>(x: T, cb: (v: string | number) => void): T;", "run<T>(x: T, cb: (v: string) => void): T;"),
    ("a function-typed property's parameter widened", "run: (x: string) => void;", "run: (x: string | number) => void;"),
    ("an optional function-typed property's parameter widened", "run?: (x: string) => void;", "run?: (x: string | number) => void;"),
    ("a function-typed property's parameter now optional", "run: (x: string) => void;", "run: (x?: string) => void;"),
    ("a function-typed property's unrelated shape", "run: (ctx: { a: string }) => void;", "run: (ctx: { b: number }) => void;"),
    ("a method now a property, its parameter widened", "run(x: string): void;", "run: (x: string | number) => void;"),
    ("a generic method, neither version fitting the other", "make<T>(k: string): T;", "make<T>(k: number): T;"),
];
const IMPLEMENTED_NOT_MAJOR: &[(&str, &str, &str)] = &[
    ("a generic method's parameter now a rest", "run<T>(x: T, y: string): T;", "run<T>(x: T, ...y: string[]): T;"),
    ("a generic method's object parameter, members now optional and more", "run<T>(x: T, o: { a: string }): T;", "run<T>(x: T, o: { a?: string; b?: number }): T;"),
    ("a generic method, an optional parameter added", "run<T>(x: T): T;", "run<T>(x: T, y?: string): T;"),
    ("a parameter now a rest", "run(x: number, y: string): number;", "run(x: number, ...y: string[]): number;"),
    ("a method's parameter widened", "run(x: string): void;", "run(x: string | number): void;"),
    ("a method's parameter narrowed", "run(x: string | number): void;", "run(x: string): void;"),
    ("a method's parameter now optional", "run(x: string): void;", "run(x?: string): void;"),
    ("a function-typed property's parameter narrowed", "run: (x: string | number) => void;", "run: (x: string) => void;"),
    ("a function-typed property's object parameter, a member added", "run: (ctx: { a: string }) => void;", "run: (ctx: { a: string; b?: number }) => void;"),
];
/// (judged as tsc does, not left to review for naming a type parameter: an implementation of the old member fits -
/// `use(p: Plugin)` may take more plugins now, a feature)
const IMPLEMENTED_FITS: &[(&str, &str, &str)] = &[
    ("a generic method's constraint tightened", "run<T>(x: T): void;", "run<T extends string>(x: T): void;"),
    ("a generic method's callback taking more", "run<T>(x: T, cb: (v: string) => void): T;", "run<T>(x: T, cb: (v: string | number) => void): T;"),
];

#[test]
fn what_a_consumer_implemented_member_receives_is_judged_as_implementations_compile() {
    for (what, before, after) in IMPLEMENTED_MAJOR {
        let Some((v, out)) = bump_with_typescript(&plugin_member(before), &plugin_member(after)) else { return };
        assert_eq!(v, "3.0.0", "{what}: {out}");
    }
    let (_, out) = bump_with_typescript(&plugin_member(IMPLEMENTED_MAJOR[4].1), &plugin_member(IMPLEMENTED_MAJOR[4].2)).unwrap();
    assert!(out.contains("parameter `cb`"), "the parameter is the reason, not the return: {out}");
    for (what, before, after) in IMPLEMENTED_NOT_MAJOR {
        let Some((v, out)) = bump_with_typescript(&plugin_member(before), &plugin_member(after)) else { return };
        assert_ne!(v, "3.0.0", "{what}: {out}");
    }
    for (what, before, after) in IMPLEMENTED_FITS {
        let Some((v, out)) = bump_with_typescript(&plugin_member(before), &plugin_member(after)) else { return };
        assert!(v == "2.0.1" || v == "2.1.0", "{what}: {out}");
        assert!(!out.contains("review"), "{what}: {out}");
    }
}

/// Without TypeScript, the syntax pass never settles a member whose implementations may stop compiling as a patch:
/// an unrelated parameter beside a wider return, a function-typed property's parameter widened or made optional
#[test]
fn without_typescript_a_consumer_implemented_break_is_never_a_patch() {
    for (what, before, after) in IMPLEMENTED_MAJOR {
        let (v, out) = bump(&plugin_member(before), &plugin_member(after));
        assert_ne!(v, "2.0.1", "{what}: {out}");
    }
}

const CTX_NAME_STRING: &str = "export class Ctx { private k = 1; name(): string { return ''; } }\n";
const CTX_NAME_NUMBER: &str = "export class Ctx { private k = 1; name(): number { return 1; } }\n";

/// A class or an enum the package doesn't export, reached only through an export's type (`make(): Ctx`, an interface's
/// property, an enum a function returns), changed in its own file: the export changed with it - judged through
/// TypeScript, member by member, not left a patch. (`index.ts` the same in both versions, `ctx.ts` changed.)
#[test]
fn a_class_or_enum_reached_only_through_an_export_is_compared() {
    let unit2 = "export enum Unit { A = 'a', B = 'b' }\n";
    let cases: &[(&str, &str, &str, &str, &str)] = &[
        ("a returned class's method narrowed", "import { Ctx } from './ctx';\nexport function make(): Ctx { return new Ctx(); }\n", CTX_NAME_STRING, CTX_NAME_NUMBER, "3.0.0"),
        ("a returned class's method removed", "import { Ctx } from './ctx';\nexport function make(): Ctx { return new Ctx(); }\n", "export class Ctx { private k = 1; name(): string { return ''; } id(): number { return 1; } }\n", "export class Ctx { private k = 1; id(): number { return 1; } }\n", "3.0.0"),
        ("a re-exported class's property", "export { Ctx } from './ctx';\nimport { Ctx } from './ctx';\nexport function make(): Ctx { return new Ctx(); }\n", "export class Ctx { private k = 1; v: string = ''; }\n", "export class Ctx { private k = 1; v: number = 1; }\n", "3.0.0"),
        ("an exported class's constructor narrowed", "import { Ctx } from './ctx';\nexport { Ctx };\nexport function use(c: Ctx): void {}\n", "export class Ctx { private k = 1; constructor(a: string | number) {} }\n", "export class Ctx { private k = 1; constructor(a: string) {} }\n", "3.0.0"),
        ("an enum member removed", "import { Unit } from './ctx';\nexport function g(u: Unit): Unit { return u; }\n", unit2, "export enum Unit { A = 'a' }\n", "3.0.0"),
        ("an enum member's value", "import { Unit } from './ctx';\nexport function g(): Unit { return Unit.A; }\n", unit2, "export enum Unit { A = 'x', B = 'b' }\n", "3.0.0"),
        ("a class in an interface's property", "import { Ctx } from './ctx';\nexport interface Opts { ctx: Ctx }\nexport function read(): Opts { return { ctx: new Ctx() }; }\n", CTX_NAME_STRING, CTX_NAME_NUMBER, "3.0.0"),
        ("an enum member added to what's returned", "import { Unit } from './ctx';\nexport function g(): Unit { return Unit.A; }\n", "export enum Unit { A = 'a' }\n", unit2, "2.1.0"),
        // (a generic class's member naming its type parameter: compared structurally, the parameter the same by position)
        ("a generic class's method's return widened", "import { Box } from './ctx';\nexport function make(): Box<string> { return new Box(''); }\n", "export class Box<T> { private k = 1; constructor(public v: T) {} get(): T { return this.v; } }\n", "export class Box<T> { private k = 1; constructor(public v: T) {} get(): T | undefined { return this.v; } }\n", "3.0.0"),
        ("only a comment changed", "import { Ctx } from './ctx';\nexport function make(x: string | number): Ctx { return new Ctx(); }\n", "export class Ctx { private k = 1; name(): string { return ''; } }\n// a comment\n", "export class Ctx { private k = 1; name(): string { return ''; } }\n// another comment\n", "2.0.1"),
    ];
    for (what, index, before, after, want) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", before), ("index.ts", index)], &[("ctx.ts", after)]) else { return };
        assert_eq!(v, *want, "{what}: {out}");
    }
}

/// The export spelled differently while the class it names changed (`type C = Ctx` inlined, the import renamed, the
/// parameter renamed): it prints the same, yet isn't the same type - not "same type", a major
#[test]
fn a_changed_class_behind_another_spelling_is_not_the_same_type() {
    let cases: &[(&str, &str, &str, &str, &str)] = &[
        ("an alias inlined", "import { Ctx } from './ctx';\ntype C = Ctx;\nexport function make(): C { return new Ctx(); }\n", CTX_NAME_STRING, "import { Ctx } from './ctx';\nexport function make(): Ctx { return new Ctx(); }\n", CTX_NAME_NUMBER),
        ("an enum alias inlined", "import { Unit } from './ctx';\ntype U = Unit;\nexport function g(u: U): void {}\n", "export enum Unit { A = 'a', B = 'b' }\n", "import { Unit } from './ctx';\nexport function g(u: Unit): void {}\n", "export enum Unit { A = 'a' }\n"),
        ("the import renamed", "import { Ctx as A } from './ctx';\nexport function make(): A { return new A(); }\n", CTX_NAME_STRING, "import { Ctx as B } from './ctx';\nexport function make(): B { return new B(); }\n", CTX_NAME_NUMBER),
        ("the parameter renamed", "import { Ctx } from './ctx';\nexport { Ctx };\nexport function use(a: Ctx): void {}\n", "export class Ctx { private k = 1; constructor(x: string | number) {} }\n", "import { Ctx } from './ctx';\nexport { Ctx };\nexport function use(b: Ctx): void {}\n", "export class Ctx { private k = 1; constructor(x: string) {} }\n"),
    ];
    for (what, index0, ctx0, index1, ctx1) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", ctx0), ("index.ts", index0)], &[("ctx.ts", ctx1), ("index.ts", index1)]) else { return };
        assert_eq!(v, "3.0.0", "{what}: {out}");
    }
}

/// A class swapped for another of its name from another file (both files the same in both versions): compared member
/// by member - a major where one's member doesn't fit. (An enum swapped so: review, not yet compared member by member.)
#[test]
fn a_class_swapped_for_another_of_its_name_is_compared() {
    let both = "export class Ctx { private k = 1; name(): string { return ''; } }\nexport enum Unit { A = 'a', B = 'b' }\n";
    let other = "export class Ctx { private k = 1; name(): number { return 1; } }\nexport enum Unit { A = 'a' }\n";
    let cases: &[(&str, &str, &str, &str)] = &[
        ("returned", "import { Ctx } from './ctx';\nexport function make(): Ctx { return new Ctx(); }\n", "import { Ctx as K } from './ctx2';\nexport function make(): K { return new K(); }\n", "3.0.0"),
        ("taken", "import { Ctx } from './ctx';\nexport { Ctx };\nexport function use(c: Ctx): void {}\n", "import { Ctx as K } from './ctx2';\nexport { K as Ctx };\nexport function use(c: K): void {}\n", "3.0.0"),
        ("an interface's property", "import { Ctx } from './ctx';\nexport interface Opts { ctx: Ctx }\n", "import { Ctx as K } from './ctx2';\nexport interface Opts { ctx: K }\n", "3.0.0"),
        ("an enum", "import { Unit } from './ctx';\nexport function g(): Unit { return Unit.A; }\n", "import { Unit as U } from './ctx2';\nexport function g(): U { return U.A; }\n", "2.1.0"),
    ];
    for (what, index0, index1, want) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", both), ("ctx2.ts", other), ("index.ts", index0)], &[("index.ts", index1)]) else { return };
        assert_eq!(v, *want, "{what}: {out}");
    }
}

/// A generic class reached through an export (`make(): Box<string>`), its members naming its type parameter: compared
/// structurally, the type parameter one symbol across the two versions by its position (renamed or not). What a
/// consumer reading or calling it would no longer compile with is a major; a rename alone or a wider parameter is a
/// patch, a narrower return to review (not a major).
#[test]
fn a_generic_class_member_naming_its_type_parameter_is_compared() {
    let index = "import { Box } from './ctx';\nexport function make(): Box<string> { return new Box(''); }\n";
    let index2 = "import { Pair } from './ctx';\nexport function make(): Pair<string, number> { return new Pair('', 1); }\n";
    let cases: &[(&str, &str, &str, &str, &str)] = &[
        ("return widened, the parameter renamed", index, "export class Box<T> { private k = 1; constructor(public v: T) {} get(): T { return this.v; } }\n", "export class Box<U> { private k = 1; constructor(public v: U) {} get(): U | undefined { return this.v; } }\n", "3.0.0"),
        ("a property's type now an array of it", index, "export class Box<T> { private k = 1; v!: T; }\n", "export class Box<T> { private k = 1; v!: T[]; }\n", "3.0.0"),
        ("a method's parameter narrowed", index, "export class Box<T> { private k = 1; set(v: T | number): void {} }\n", "export class Box<T> { private k = 1; set(v: T): void {} }\n", "3.0.0"),
        ("a callback's parameter now of the type parameter's array", index, "export class Box<T> { private k = 1; each(f: (v: T) => void): void {} }\n", "export class Box<T> { private k = 1; each(f: (v: T[]) => void): void {} }\n", "3.0.0"),
        ("two type parameters swapped", index2, "export class Pair<A, B> { private k = 1; constructor(public a: A, public b: B) {} first(): A { return this.a; } }\n", "export class Pair<A, B> { private k = 1; constructor(public a: A, public b: B) {} first(): B { return this.b; } }\n", "3.0.0"),
        ("both renamed, same positions", index2, "export class Pair<A, B> { private k = 1; constructor(public a: A, public b: B) {} first(): A { return this.a; } }\n", "export class Pair<X, Y> { private k = 1; constructor(public a: X, public b: Y) {} first(): X { return this.a; } }\n", "2.0.1"),
        ("only renamed", index, "export class Box<T> { private k = 1; constructor(public v: T) {} get(): T { return this.v; } }\n", "export class Box<U> { private k = 1; constructor(public v: U) {} get(): U { return this.v; } }\n", "2.0.1"),
        ("a method's parameter widened", index, "export class Box<T> { private k = 1; set(v: T): void {} }\n", "export class Box<T> { private k = 1; set(v: T | undefined): void {} }\n", "2.0.1"),
        ("a method's return narrowed", index, "export class Box<T> { private k = 1; get(): T | undefined { return undefined; } }\n", "export class Box<T> { private k = 1; get(): T { return null as any; } }\n", "2.1.0"),
    ];
    for (what, index, before, after, want) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", before), ("index.ts", index)], &[("ctx.ts", after)]) else { return };
        assert_eq!(v, *want, "{what}: {out}");
    }
}

/// A protected member of a class consumers can't import (reached only as `make(): Ctx`): no subclass of it can be
/// written outside, so it's no more API than its statics or its constructor. Exported, or re-exported, it stays a major.
#[test]
fn a_protected_member_of_a_class_consumers_cant_import_is_not_api() {
    let ctx0 = "export class Ctx { private k = 1; name(): string { return ''; } protected run(a: string | number): void {} }\n";
    let ctx1 = "export class Ctx { private k = 1; name(): string { return ''; } protected run(a: string): void {} }\n";
    let removed = "export class Ctx { private k = 1; name(): string { return ''; } }\n";
    let cases: &[(&str, &str, &str, &str)] = &[
        ("returned only, narrowed", "import { Ctx } from './ctx';\nexport function make(): Ctx { return new Ctx(); }\n", ctx1, "2.0.1"),
        ("returned only, removed", "import { Ctx } from './ctx';\nexport function make(): Ctx { return new Ctx(); }\n", removed, "2.0.1"),
        ("re-exported", "import { Ctx } from './ctx';\nexport { Ctx };\nexport function make(): Ctx { return new Ctx(); }\n", ctx1, "3.0.0"),
        ("re-exported under another name", "import { Ctx } from './ctx';\nexport { Ctx as Context };\nexport function make(): Ctx { return new Ctx(); }\n", ctx1, "3.0.0"),
        ("re-exported with export *", "import { Ctx } from './ctx';\nexport * from './ctx';\nexport function make(): Ctx { return new Ctx(); }\n", ctx1, "3.0.0"),
    ];
    for (what, index, after, want) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", ctx0), ("index.ts", index)], &[("ctx.ts", after)]) else { return };
        assert_eq!(v, *want, "{what}: {out}");
    }
    // (beside it, in the entry: the class declared there and not exported)
    let entry = |m: &str| format!("class Ctx {{ private k = 1; name(): string {{ return ''; }} {m} }}\nexport function make(): Ctx {{ return new Ctx(); }}\n");
    let Some((v, out)) = bump_files_with_typescript(&[("index.ts", &entry("protected run(a: string | number): void {}"))], &[("index.ts", &entry("protected run(a: string): void {}"))]) else { return };
    assert_eq!(v, "2.0.1", "declared in the entry: {out}");
}

/// An enum consumers can't import, only returned: a member removed leaves readers fewer values to handle and nobody
/// can name the one gone - a feature, as a same-name enum with fewer members swapped in is. Taken as a parameter, or
/// exported, its removal stays a major.
#[test]
fn an_enum_member_removed_from_an_enum_only_returned_is_a_feature() {
    let unit2 = "export enum Unit { A = 'a', B = 'b' }\n";
    let unit1 = "export enum Unit { A = 'a' }\n";
    let cases: &[(&str, &str, &str)] = &[
        ("returned only", "import { Unit } from './ctx';\nexport function g(): Unit { return Unit.A; }\n", "2.1.0"),
        ("in a returned interface's property", "import { Unit } from './ctx';\nexport interface Out { u: Unit }\nexport function g(): Out { return { u: Unit.A }; }\n", "3.0.0"),
        ("taken", "import { Unit } from './ctx';\nexport function g(u: Unit): void {}\n", "3.0.0"),
        ("taken and returned", "import { Unit } from './ctx';\nexport function g(u: Unit): Unit { return u; }\n", "3.0.0"),
        ("exported", "import { Unit } from './ctx';\nexport { Unit };\nexport function g(): Unit { return Unit.A; }\n", "3.0.0"),
        ("exported with export *", "import { Unit } from './ctx';\nexport * from './ctx';\nexport function g(): Unit { return Unit.A; }\n", "3.0.0"),
    ];
    for (what, index, want) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", unit2), ("index.ts", index)], &[("ctx.ts", unit1)]) else { return };
        assert_eq!(v, *want, "{what}: {out}");
    }
}

/// A class consumers can't import, its constructor handed out - as a construct signature (`new () => Ctx`, abstract or
/// not, or a type's `new (): Ctx`), `typeof Ctx`, a value set from it: consumers can extend what they get
/// (`class X extends factory() { f() { return this.p(); } }`), so its `protected` members are API - a major.
#[test]
fn a_protected_member_of_a_class_whose_constructor_is_handed_out_is_api() {
    let ctx0 = "export class Ctx { private k = 1; protected p(): string { return ''; } }\n";
    let ctx1 = "export class Ctx { private k = 1; protected p(): number { return 1; } }\n";
    let cases: &[(&str, &str)] = &[
        ("a construct signature returned", "import { Ctx } from './ctx';\nexport function factory(): new () => Ctx { return Ctx; }\n"),
        ("an abstract construct signature returned", "import { Ctx } from './ctx';\nexport function factory(): abstract new () => Ctx { return Ctx; }\n"),
        ("a type literal's construct signature", "import { Ctx } from './ctx';\nexport function factory(): { new (): Ctx } { return Ctx; }\n"),
        ("an interface's construct signature", "import { Ctx } from './ctx';\nexport interface Maker { new (): Ctx }\nexport function factory(): Maker { return Ctx; }\n"),
        ("typeof in an object", "import { Ctx } from './ctx';\nexport function f(): { k: typeof Ctx } { return { k: Ctx }; }\n"),
        ("an inferred object holding it", "import { Ctx } from './ctx';\nexport const o = { impl: Ctx };\n"),
        ("a static set from it", "import { Ctx } from './ctx';\nexport class Holder { static Impl = Ctx; }\n"),
        ("an inferred return of it", "import { Ctx } from './ctx';\nexport function f() { return Ctx; }\n"),
        ("the default export", "import { Ctx } from './ctx';\nexport default Ctx;\nexport function make(): Ctx { return new Ctx(); }\n"),
        ("an array of its constructor", "import { Ctx } from './ctx';\nexport function f(): Array<typeof Ctx> { return [Ctx]; }\n"),
    ];
    for (what, index) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", ctx0), ("index.ts", index)], &[("ctx.ts", ctx1)]) else { return };
        assert_eq!(v, "3.0.0", "{what}: {out}");
    }
}

/// An enum consumers can't import losing a member: a feature only where they can only ever read a string enum's
/// values (returned, in a `Promise`, a constant's type). A numeric enum's values are numbers they write and compare
/// (`g(1)`, `g() === 1`), and its keys (`keyof typeof Unit`), a default parameter, a constraint, an overload's
/// parameter, a class's property or accessor, an interface's property or a template literal type take it in: a major.
#[test]
fn an_enum_member_removed_is_a_feature_only_where_consumers_only_read_it() {
    let s2 = "export enum Unit { A = 'a', B = 'b' }\n";
    let s1 = "export enum Unit { A = 'a' }\n";
    let n2 = "export enum Unit { A, B }\n";
    let n1 = "export enum Unit { A }\n";
    let cases: &[(&str, &str, &str, &str, &str)] = &[
        ("keyof typeof a parameter", s2, s1, "import { Unit } from './ctx';\nexport function g(k: keyof typeof Unit): void {}\n", "3.0.0"),
        ("a numeric enum's default parameter", n2, n1, "import { Unit } from './ctx';\nexport function g(u = Unit.A): void {}\n", "3.0.0"),
        ("a numeric enum's constraint", n2, n1, "import { Unit } from './ctx';\nexport function g<T extends Unit>(u: T): void {}\n", "3.0.0"),
        ("a numeric enum returned", n2, n1, "import { Unit } from './ctx';\nexport function g(): Unit { return Unit.A; }\n", "3.0.0"),
        ("a string enum's default parameter", s2, s1, "import { Unit } from './ctx';\nexport function g(u = Unit.A): void {}\n", "3.0.0"),
        ("an overload taking it", s2, s1, "import { Unit } from './ctx';\nexport function g(): Unit;\nexport function g(u: Unit): Unit;\nexport function g(u?: Unit): Unit { return Unit.A; }\n", "3.0.0"),
        ("a class's property", s2, s1, "import { Unit } from './ctx';\nexport class C { u: Unit = Unit.A; }\n", "3.0.0"),
        ("a class's accessors", s2, s1, "import { Unit } from './ctx';\nexport class C { get u(): Unit { return Unit.A; } set u(v: Unit) {} }\n", "3.0.0"),
        ("an interface's property", s2, s1, "import { Unit } from './ctx';\nexport interface I { u: Unit }\n", "3.0.0"),
        ("a template literal type", s2, s1, "import { Unit } from './ctx';\nexport function g(): `${Unit}` { return 'a'; }\n", "3.0.0"),
        ("a Promise of it returned", s2, s1, "import { Unit } from './ctx';\nexport async function g(): Promise<Unit> { return Unit.A; }\n", "2.1.0"),
        ("a constant of its type", s2, s1, "import { Unit } from './ctx';\nexport const u: Unit = Unit.A;\n", "2.1.0"),
    ];
    for (what, before, after, index, want) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", before), ("index.ts", index)], &[("ctx.ts", after)]) else { return };
        assert_eq!(v, *want, "{what}: {out}");
    }
}

/// As `bump_files_with_typescript`, without TypeScript in the workspace (syntax only).
fn bump_files(before: &[(&str, &str)], after: &[(&str, &str)]) -> (String, String) {
    let h = Helper::new();
    for (f, c) in before {
        h.write(&format!("ui/schema/{f}"), c);
    }
    h.bit("add ui/schema");
    h.bit("tag schema --ver 2.0.0 -m first --skip-build");
    for (f, c) in after {
        h.write(&format!("ui/schema/{f}"), c);
    }
    let out = h.bit("tag -m changed --skip-build");
    let b = h.bitmap();
    (b["schema"]["version"].as_str().unwrap_or_default().to_string(), out)
}

/// A parameter's default switched to another value of its type (`u = Unit.A` → `Unit.B`, one const for another, a
/// literal for a path, a method's): the signature reads `u?` either way - no API change, with TypeScript or without,
/// and nothing listed by `api --diff`.
#[test]
fn a_default_switched_to_another_value_of_its_type_is_no_api_change() {
    let unit = "export enum Unit { A = 'a', B = 'b' }\nexport const ONE = 1;\nexport const TWO = 2;\n";
    let cases: &[(&str, &str, &str)] = &[
        ("an enum member for another", "import { Unit } from './ctx';\nexport function f(u = Unit.A): void {}\n", "import { Unit } from './ctx';\nexport function f(u = Unit.B): void {}\n"),
        ("a const for another", "import { ONE } from './ctx';\nexport function f(n = ONE): void {}\n", "import { TWO } from './ctx';\nexport function f(n = TWO): void {}\n"),
        ("a literal for a path", "import { ONE } from './ctx';\nexport function f(n = 3): number { return ONE; }\n", "import { ONE } from './ctx';\nexport function f(n = ONE): number { return ONE; }\n"),
        ("a method's", "import { Unit } from './ctx';\nexport class C { m(u = Unit.A): void {} }\n", "import { Unit } from './ctx';\nexport class C { m(u = Unit.B): void {} }\n"),
    ];
    for (what, index0, index1) in cases {
        let (v, out) = bump_files(&[("ctx.ts", unit), ("index.ts", index0)], &[("index.ts", index1)]);
        assert_eq!(v, "2.0.1", "{what}, without TypeScript: {out}");
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", unit), ("index.ts", index0)], &[("index.ts", index1)]) else { continue };
        assert_eq!(v, "2.0.1", "{what}: {out}");
    }
    // (and `api --diff` lists nothing)
    let h = Helper::new();
    h.write("ui/schema/ctx.ts", unit);
    h.write("ui/schema/index.ts", cases[0].1);
    h.bit("add ui/schema");
    h.bit("tag schema --ver 2.0.0 -m first --skip-build");
    h.write("ui/schema/index.ts", cases[0].2);
    let out = h.bit("api --diff");
    assert!(!out.contains("typeof") && !out.contains("~ f"), "{out}");
}

/// A string enum consumers can't import, losing a member: a generic constraint (`g<T extends Unit>(u: T)`) takes it
/// in, and a returned type keyed or shaped by it (`Record<Unit, number>` - code reading `.b` breaks) isn't its values
/// handed out - a major. An array of it, or a `Promise` of one, returned is a feature.
#[test]
fn a_string_enum_constrained_or_wrapped_is_not_only_read() {
    let s2 = "export enum Unit { A = 'a', B = 'b' }\n";
    let s1 = "export enum Unit { A = 'a' }\n";
    let cases: &[(&str, &str, &str)] = &[
        ("a generic constraint", "import { Unit } from './ctx';\nexport function g<T extends Unit>(u: T): void {}\n", "3.0.0"),
        ("a returned Record keyed by it", "import { Unit } from './ctx';\nexport function g(): Record<Unit, number> { return {} as any; }\n", "3.0.0"),
        ("a returned Map keyed by it", "import { Unit } from './ctx';\nexport function g(): Map<Unit, number> { return new Map(); }\n", "3.0.0"),
        ("an array of it returned", "import { Unit } from './ctx';\nexport function g(): Unit[] { return [Unit.A]; }\n", "2.1.0"),
        ("a Promise of an array of it returned", "import { Unit } from './ctx';\nexport async function g(): Promise<Unit[]> { return [Unit.A]; }\n", "2.1.0"),
    ];
    for (what, index, want) in cases {
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", s2), ("index.ts", index)], &[("ctx.ts", s1)]) else { return };
        assert_eq!(v, *want, "{what}: {out}");
    }
}

/// A constant the package doesn't export, behind a parameter's default (`f(x = D)`): its value changed with its type
/// kept (`10` → `12`: `number` either way, as a parameter takes it), or its type widened (`number` → `number |
/// string`): the parameter takes what it took - a patch, with TypeScript or without. Narrowed, a major.
#[test]
fn a_constant_behind_a_default_changed_keeping_or_widening_its_type_is_a_patch() {
    let index = "import { D } from './ctx';\nexport function f(x = D): void {}\n";
    let method = "import { D } from './ctx';\nexport class C { m(x = D): void {} }\n";
    let cases: &[(&str, &str, &str, &str, &str)] = &[
        ("a number's value", index, "export const D = 10;\n", "export const D = 12;\n", "2.0.1"),
        ("a method's default", method, "export const D = 10;\n", "export const D = 12;\n", "2.0.1"),
        ("a string's value", index, "export const D = 'a';\n", "export const D = 'b';\n", "2.0.1"),
        ("a declared number's value", index, "export const D: number = 1;\n", "export const D: number = 2;\n", "2.0.1"),
        ("its declared type widened", index, "export const D: number = 1;\n", "export const D: number | string = 1;\n", "2.0.1"),
    ];
    for (what, index, before, after, want) in cases {
        let (v, out) = bump_files(&[("ctx.ts", before), ("index.ts", index)], &[("ctx.ts", after)]);
        assert_eq!(v, *want, "{what}, without TypeScript: {out}");
        let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", before), ("index.ts", index)], &[("ctx.ts", after)]) else { continue };
        assert_eq!(v, *want, "{what}: {out}");
    }
    // (its declared type narrowed: callers passing what's gone break)
    let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", "export const D: number | string = 1;\n"), ("index.ts", index)], &[("ctx.ts", "export const D: number = 1;\n")]) else { return };
    assert_eq!(v, "3.0.0", "narrowed: {out}");
}

/// An index signature's value type changed (`[k: string]: number` → `boolean`, widened, narrowed - an interface's, a
/// type literal's): compared through the type's index infos as a member is - read, and set in a shape consumers make
/// too - a major, not "a member TypeScript doesn't see". A class's: read - a major where the values no longer fit.
/// Without TypeScript: to review, never a patch.
#[test]
fn an_index_signatures_value_type_changed_is_compared() {
    let cases: &[(&str, &str, &str, &str)] = &[
        ("an interface's, to an unrelated type", "export interface D { [k: string]: number }\n", "export interface D { [k: string]: boolean }\n", "3.0.0"),
        ("an interface's, widened", "export interface D { [k: string]: number }\n", "export interface D { [k: string]: number | string }\n", "3.0.0"),
        ("an interface's, narrowed", "export interface D { [k: string]: number | string }\n", "export interface D { [k: string]: number }\n", "3.0.0"),
        ("a type literal's", "export type D = { [k: string]: number };\n", "export type D = { [k: string]: boolean };\n", "3.0.0"),
        ("a class's, to an unrelated type", "export class C { [k: string]: number; }\n", "export class C { [k: string]: boolean; }\n", "3.0.0"),
        ("a class's, widened", "export class C { [k: string]: number; }\n", "export class C { [k: string]: number | string; }\n", "3.0.0"),
        ("an interface's key type", "export interface D { [k: string]: number }\n", "export interface D { [k: number]: number }\n", "3.0.0"),
    ];
    for (what, before, after, want) in cases {
        let (v, out) = bump(before, after);
        assert_ne!(v, "2.0.1", "{what}, without TypeScript: {out}");
        let Some((v, out)) = bump_with_typescript(before, after) else { continue };
        assert_eq!(v, *want, "{what}: {out}");
    }
}

/// `readonly` added to a property (a class's, an interface's or a type literal's, an index signature): code setting it
/// on an object it gets from the package stops compiling - a major; on a type consumers only make and hand in (an
/// options object), nothing they write sets it afterwards - a patch, as `readonly` removed is. With TypeScript (its
/// assignability ignores `readonly`) and without.
#[test]
fn readonly_added_where_consumers_write_is_a_major() {
    let cases: &[(&str, &str, &str, &str)] = &[
        ("a class's property", "export class C { a: number = 1; }\n", "export class C { readonly a: number = 1; }\n", "3.0.0"),
        ("a returned interface's property", "export interface D { a: number }\nexport function get(): D { return { a: 1 }; }\n", "export interface D { readonly a: number }\nexport function get(): D { return { a: 1 }; }\n", "3.0.0"),
        ("a returned type literal's property", "export type D = { a: number };\nexport function get(): D { return { a: 1 }; }\n", "export type D = { readonly a: number };\nexport function get(): D { return { a: 1 }; }\n", "3.0.0"),
        ("a returned interface's index signature", "export interface D { [k: string]: number }\nexport function get(): D { return {}; }\n", "export interface D { readonly [k: string]: number }\nexport function get(): D { return {}; }\n", "3.0.0"),
        ("an options object inside a returned result", "export interface Opts { a: number }\nexport interface Result { opts: Opts }\nexport function run(o: Opts): Result { return { opts: o }; }\n", "export interface Opts { readonly a: number }\nexport interface Result { opts: Opts }\nexport function run(o: Opts): Result { return { opts: o }; }\n", "3.0.0"),
        ("an options object only handed in", "export interface Opts { a: number }\nexport function run(o: Opts): void {}\n", "export interface Opts { readonly a: number }\nexport function run(o: Opts): void {}\n", "2.0.1"),
        ("a class's property no longer readonly", "export class C { readonly a: number = 1; }\n", "export class C { a: number = 1; }\n", "2.0.1"),
        ("a type literal inside a returned interface", "export interface I { inner: { v: string } }\nexport function get(): I { return { inner: { v: '' } }; }\n", "export interface I { inner: { readonly v: string } }\nexport function get(): I { return { inner: { v: '' } }; }\n", "3.0.0"),
        ("a type literal inside an options object only handed in", "export interface I { inner: { v: string } }\nexport function run(o: I): void {}\n", "export interface I { inner: { readonly v: string } }\nexport function run(o: I): void {}\n", "2.0.1"),
    ];
    for (what, before, after, want) in cases {
        let (v, out) = bump(before, after);
        assert_eq!(v, *want, "{what}, without TypeScript: {out}");
        let Some((v, out)) = bump_with_typescript(before, after) else { continue };
        assert_eq!(v, *want, "{what}: {out}");
    }
}

/// A constant behind a default whose type widened, the export's result left to inference (`f(x = D) { return x; }`):
/// its result widened with it - a major with TypeScript, to review without (not "only a default changed"). An
/// `as const` literal default changed (`'a'` → `'b'`): the parameter's type is the literal - a major.
#[test]
fn a_default_reaching_an_inferred_result_or_a_const_literal_is_compared() {
    let ctx0 = "export const D: number = 1;\n";
    let ctx1 = "export const D: number | string = 1;\n";
    let index = "import { D } from './ctx';\nexport function f(x = D) { return x; }\n";
    let (v, out) = bump_files(&[("ctx.ts", ctx0), ("index.ts", index)], &[("ctx.ts", ctx1)]);
    assert_ne!(v, "2.0.1", "an inferred result, without TypeScript: {out}");
    if let Some((v, out)) = bump_files_with_typescript(&[("ctx.ts", ctx0), ("index.ts", index)], &[("ctx.ts", ctx1)]) {
        assert_eq!(v, "3.0.0", "an inferred result: {out}");
    }
    let lit = |v: &str| format!("export function f(x = '{v}' as const): void {{}}\n");
    let (v, out) = bump(&lit("a"), &lit("b"));
    assert_ne!(v, "2.0.1", "an `as const` default, without TypeScript: {out}");
    if let Some((v, out)) = bump_with_typescript(&lit("a"), &lit("b")) {
        assert_eq!(v, "3.0.0", "an `as const` default: {out}");
    }
    // an `as const` literal behind a constant: the parameter's type is the literal, read through the constant
    let behind: &[(&str, &str, &str)] = &[
        ("a string", "const D = 'a' as const;\nexport function f(x = D): void {}\n", "const D = 'b' as const;\nexport function f(x = D): void {}\n"),
        ("a number", "const D = 1 as const;\nexport function f(x = D): void {}\n", "const D = 2 as const;\nexport function f(x = D): void {}\n"),
        ("an object's member", "const D = { a: 'x' } as const;\nexport function f(x = D.a): void {}\n", "const D = { a: 'y' } as const;\nexport function f(x = D.a): void {}\n"),
    ];
    for (what, before, after) in behind {
        let (v, out) = bump(before, after);
        assert_ne!(v, "2.0.1", "{what} behind a constant, without TypeScript: {out}");
        if let Some((v, out)) = bump_with_typescript(before, after) {
            assert_eq!(v, "3.0.0", "{what} behind a constant: {out}");
        }
    }
}

/// An index signature added: to a type consumers make or hand in (an options object, a type they implement), a
/// value of another type or a class implementing it no longer fits - a major; to a type they only get, more to read -
/// a minor. With TypeScript and without.
#[test]
fn an_index_signature_added_is_a_major_where_consumers_make_the_type() {
    let cases: &[(&str, &str, &str, &str)] = &[
        ("an options object handed in", "export interface Opts { a: number }\nexport function run(o: Opts): void {}\n", "export interface Opts { a: number; [k: string]: number }\nexport function run(o: Opts): void {}\n", "3.0.0"),
        ("a type alias handed in", "export type Opts = { a: number };\nexport function run(o: Opts): void {}\n", "export type Opts = { a: number; [k: string]: number };\nexport function run(o: Opts): void {}\n", "3.0.0"),
        ("a result only received", "export interface Result { a: number }\nexport function get(): Result { return { a: 1 }; }\n", "export interface Result { a: number; [k: string]: number }\nexport function get(): Result { return { a: 1 }; }\n", "2.1.0"),
    ];
    for (what, before, after, want) in cases {
        let (v, out) = bump(before, after);
        assert_eq!(v, *want, "{what}, without TypeScript: {out}");
        let Some((v, out)) = bump_with_typescript(before, after) else { continue };
        assert_eq!(v, *want, "{what}: {out}");
    }
}

/// An auto-tagged dependent whose static `provider([logger]: [LoggerMain])` (a Harmony aspect's) takes a dependency's class
/// with private members, its result inferred: the dependency's class lost a method and changed another's return.
/// Callers pass the instance they get from the dependency, at the version they have too - no object literal is one -
/// so the dependent isn't broken: the dependency's own change is the major, not "`0.getHistory` removed: code
/// that sets it no longer compiles" on the dependent.
#[test]
fn a_dependency_class_in_a_providers_tuple_parameter_is_not_a_break_of_the_dependent() {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    let h = Helper::new();
    std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
    h.write("ui/logger/index.ts", "export class LoggerMain {\n  private secret = 1;\n  getHistory(): string { return ''; }\n  registerOption(option: string[]): LoggerMain { return this; }\n}\n");
    h.write("ui/store/index.ts", "import type { LoggerMain } from '@my-scope/logger';\nexport class StoreMain {\n  constructor(private logger: LoggerMain) {}\n  static async provider([logger]: [LoggerMain]) {\n    return new StoreMain(logger);\n  }\n}\n");
    h.bit("add ui/logger");
    h.bit("add ui/store");
    h.bit("link");
    h.bit("tag --ver 2.0.0 -m first --skip-build");
    h.write("ui/logger/index.ts", "export class LoggerMain {\n  private secret = 1;\n  registerOption(option: string[]): this { return this; }\n}\n");
    let out = h.bit("tag -m changed --skip-build");
    let b = h.bitmap();
    assert_eq!(b["logger"]["version"].as_str(), Some("3.0.0"), "{out}");
    assert_ne!(b["store"]["version"].as_str(), Some("3.0.0"), "{out}");
    assert!(!out.contains("code that sets it"), "{out}");
}

/// A provider taking a long tuple of a dependency's classes - some with private members, some without - when only
/// methods were added to them: the tuple is compared by its elements, never by the array members it has (`sort`,
/// `map`, each naming the whole tuple again). With a large type among them too, the walk cut short by its budget
/// compares no array member either.
#[test]
fn a_long_tuple_of_dependency_classes_is_compared_by_its_elements() {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    let classes = |added: bool| -> String {
        (0..12)
            .map(|i| {
                let private = if i % 2 == 0 { "  private secret = 1;\n" } else { "" };
                let extra = if added && i % 3 == 0 { "  added(): number { return 1; }\n" } else { "" };
                format!("export class Dep{i}Main {{\n{private}  getHistory(): string {{ return ''; }}\n{extra}}}\n")
            })
            .collect()
    };
    let names: Vec<String> = (0..12).map(|i| format!("Dep{i}Main")).collect();
    let big: String = (0..4200).map(|i| format!("  m{i}: 'v{i}';\n")).collect();
    for large in [false, true] {
        let h = Helper::new();
        std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
        symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
        h.write("ui/deps/index.ts", &classes(false));
        let (tuple, extra) = if large { (format!("{}, Big", names.join(", ")), format!("export interface Big {{\n{big}}}\n")) } else { (names.join(", "), String::new()) };
        h.write(
            "ui/store/index.ts",
            &format!(
                "import type {{ {} }} from '@my-scope/deps';\n{extra}export class StoreMain {{\n  constructor(private first: Dep0Main) {{}}\n  static async provider([first]: [{tuple}]) {{\n    return new StoreMain(first);\n  }}\n}}\n",
                names.join(", ")
            ),
        );
        h.bit("add ui/deps");
        h.bit("add ui/store");
        h.bit("link");
        h.bit("tag --ver 2.0.0 -m first --skip-build");
        h.write("ui/deps/index.ts", &classes(true));
        let out = h.bit("tag -m changed --skip-build");
        let b = h.bitmap();
        assert_eq!(b["deps"]["version"].as_str(), Some("2.1.0"), "large: {large}\n{out}");
        assert_ne!(b["store"]["version"].as_str(), Some("3.0.0"), "large: {large}\n{out}");
        assert!(!out.contains("`sort`") && !out.contains("no longer accepted"), "large: {large}\n{out}");
    }
}

/// An installed package's generic in a parameter, by its variance: `Handler<T> { (x: T): void }` and
/// `PropBox<T> { set: (x: T) => void }` take their `T` in - narrowed, every handler callers passed still fits (a minor),
/// widened it doesn't (a major); `Promise<T>` gives it out - narrowed, a major; `Set<T>` widened is left to review.
/// A returned tuple's rest element removed: code reading `t[1]` no longer compiles - a major.
#[test]
fn an_installed_generics_type_arguments_are_compared_by_its_variance() {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    let lib = "export interface Handler<T> { (x: T): void }\nexport interface PropBox<T> { set: (x: T) => void }\n";
    let on = |p: &str| format!("import type {{ Handler, PropBox }} from 'ext-lib';\nexport type Keep = Handler<string> | PropBox<string>;\nexport function on(h: {p}): void {{}}\n");
    let cases: &[(&str, &str, &str, &str)] = &[
        ("a handler's parameter narrowed", "Handler<string | number>", "Handler<string>", "2.1.0"),
        ("a handler's parameter widened", "Handler<string>", "Handler<string | number>", "3.0.0"),
        ("a setter's parameter narrowed", "PropBox<string | number>", "PropBox<string>", "2.1.0"),
        ("a setter's parameter widened", "PropBox<string>", "PropBox<string | number>", "3.0.0"),
        ("a promise narrowed", "Promise<string | number>", "Promise<string>", "3.0.0"),
        ("a set widened", "Set<string>", "Set<string | number>", "2.1.0"),
    ];
    for (what, before, after, want) in cases {
        let h = Helper::new();
        std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
        symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
        h.write("node_modules/ext-lib/package.json", r#"{ "name": "ext-lib", "version": "1.0.0", "types": "index.d.ts" }"#);
        h.write("node_modules/ext-lib/index.d.ts", lib);
        h.write("ui/schema/index.ts", &on(before));
        h.bit("add ui/schema");
        h.bit("tag schema --ver 2.0.0 -m first --skip-build");
        h.write("ui/schema/index.ts", &on(after));
        let out = h.bit("tag -m changed --skip-build");
        let b = h.bitmap();
        assert_eq!(b["schema"]["version"].as_str(), Some(*want), "{what}: {out}");
    }
    let tuple = |t: &str| format!("export function t(): {t} {{ return null as any; }}\n");
    let Some((v, out)) = bump_with_typescript(&tuple("[string, ...number[]]"), &tuple("[string]")) else { return };
    assert_eq!(v, "3.0.0", "a returned tuple's rest removed: {out}");
}

/// A dependent handing out or taking a library generic of a dependency's type - `Map<string, Evt>`, `Set<Evt>`,
/// `ReadonlyMap`, `Iterable`, `Record`, `Promise` - when that type lost a field (code reading `.id` off what it gets
/// breaks) or gained a required one (what callers pass no longer fits): a major, compared through the generic's type
/// arguments - not left to review for an `any` in the generic's own members (`forEach(…, thisArg?: any)`).
#[test]
fn a_dependency_type_inside_a_library_generic_is_compared() {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    let generics = ["Map<string, Evt>", "Set<Evt>", "ReadonlyMap<string, Evt>", "Iterable<Evt>", "Record<string, Evt>", "Promise<Evt>"];
    let mut cases: Vec<(String, &str, String)> = Vec::new();
    for g in generics {
        cases.push((format!("export function get(): {g} {{ return null as any; }}\n"), "export interface Evt { name: string }\n", format!("returned {g}, a field removed")));
        cases.push((format!("export function put(m: {g}): void {{}}\n"), "export interface Evt { id: string; name: string; at: number }\n", format!("taken {g}, a field required")));
    }
    for (store, after, what) in &cases {
        let h = Helper::new();
        std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
        symlink(&ts, &h.ws.join("node_modules").join("typescript")).unwrap();
        h.write("ui/logger/index.ts", "export interface Evt { id: string; name: string }\n");
        h.write("ui/store/index.ts", &format!("import type {{ Evt }} from '@my-scope/logger';\n{store}"));
        h.bit("add ui/logger");
        h.bit("add ui/store");
        h.bit("link");
        h.bit("tag --ver 2.0.0 -m first --skip-build");
        h.write("ui/logger/index.ts", after);
        let out = h.bit("tag -m changed --skip-build");
        let b = h.bitmap();
        if what.contains("removed") {
            assert_eq!(b["logger"]["version"].as_str(), Some("3.0.0"), "{what}: {out}");
        }
        assert_eq!(b["store"]["version"].as_str(), Some("3.0.0"), "{what}: {out}");
        assert!(!out.contains("with `any` in it"), "{what}: {out}");
    }
}
