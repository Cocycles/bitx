//! A corpus of API changes for `scripts/api-verdict-diff.sh`, which runs it with two bitx builds and fails on any
//! verdict the newer one weakens: the shapes the declaration-merging and inheritance rules touch - an interface and
//! the const (or function) of its name in both orders and both export styles, `_` fields of a type the class also
//! returns, overloads (static, instance, internal, constructors, functions), `Error` subclasses, a class that became
//! an interface and a const (and back), subpath exports, base type arguments and variance. Each case tags three
//! components - `dep`, `schema` importing it, `user` importing the schema - then changes them and tags again, with
//! TypeScript when there is one (`BITX_E2E_TYPESCRIPT`, `~/.bitx/runtime`): the tag's verdicts, its dependents'
//! included, are what the script compares (bitx's `BITX_DEBUG_API_LOG` records). Here a case only asserts the tag
//! runs: what each verdict should be is the script's comparison and the other api suites' business.

use crate::common;

use common::Helper;

const CONFIG: &str = "export interface Config { a: string }\n";
const CONFIG_WIDENED: &str = "export interface Config { a: string | number }\n";
const USER: &str =
    "import type { X } from '@my-scope/schema';\nexport function useX(x: X): X { return x; }\n";

/// `dep`, `schema` and `user` at their first sources, tagged 2.0.0; then the second, tagged: with TypeScript linked
/// in when there's one (else syntax's verdicts only, said loudly).
fn tag_change(dep: (&str, &str), schema: (&str, &str), files: &[(&str, &str, &str)]) {
    let h = Helper::new();
    match common::typescript_package() {
        Some(ts) => {
            std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
            common::symlink(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
        }
        None => common::skipped_without_typescript("api_verdict_corpus (syntax verdicts only)"),
    }
    h.write("ui/dep/index.ts", dep.0);
    h.write("ui/schema/index.ts", schema.0);
    h.write("ui/user/index.ts", USER);
    for (path, before, _) in files {
        h.write(path, before);
    }
    for c in ["dep", "schema", "user"] {
        h.bit(&format!("add ui/{c}"));
    }
    h.bit("link");
    h.bit("tag --ver 2.0.0 -m first --skip-build");
    h.write("ui/dep/index.ts", dep.1);
    h.write("ui/schema/index.ts", schema.1);
    for (path, _, after) in files {
        h.write(path, after);
    }
    h.bit("api --diff --json");
    h.bit("tag -m changed --skip-build");
}

/// the schema's own change, the dependency as it was
fn own(before: &str, after: &str) {
    tag_change((CONFIG, CONFIG), (before, after), &[]);
}

/// the dependency's `Config` widened, the schema's text the same
fn through_dep(schema: &str) {
    tag_change((CONFIG, CONFIG_WIDENED), (schema, schema), &[]);
}

#[test]
fn interface_and_const_both_orders_and_export_styles_through_a_dependency() {
    let imp = "import type { Config } from '@my-scope/dep';\n";
    through_dep(&format!("{imp}export const X: {{ make(): Config }} = null as any;\nexport interface X {{ run(): void }}\n"));
    through_dep(&format!("{imp}export interface X {{ run(): void }}\nexport const X: {{ make(): Config }} = null as any;\n"));
    through_dep(&format!("{imp}interface X {{ run(): void }}\nconst X: {{ make(): Config }} = null as any;\nexport {{ X }};\n"));
    through_dep(&format!("{imp}const X: {{ make(): Config }} = null as any;\ninterface X {{ run(): void }}\nexport {{ X }};\n"));
    through_dep(&format!("{imp}export interface X {{ get(): Config }}\nexport const X: {{ make(): X }} = null as any;\n"));
    through_dep(&format!("{imp}function X(): Config {{ return null as any; }}\ninterface X {{ run(): void }}\nexport {{ X }};\n"));
}

#[test]
fn interface_and_const_both_orders_and_export_styles_changed_in_the_component() {
    let shapes = [
        "export const X: {{ make(): Config }} = null as any;\nexport interface X {{ run(): void }}\n",
        "export interface X {{ run(): void }}\nexport const X: {{ make(): Config }} = null as any;\n",
        "interface X {{ run(): void }}\nconst X: {{ make(): Config }} = null as any;\nexport {{ X }};\n",
        "const X: {{ make(): Config }} = null as any;\ninterface X {{ run(): void }}\nexport {{ X }};\n",
    ];
    for s in shapes {
        let s = s.replace("{{", "{").replace("}}", "}");
        own(
            &format!("export interface Config {{ a: string }}\n{s}"),
            &format!("export interface Config {{ a: string | number }}\n{s}"),
        );
        // the interface changed too, and the const alone
        own(
            &format!("export interface Config {{ a: string }}\n{s}"),
            &format!(
                "export interface Config {{ a: string }}\n{}",
                s.replace("run(): void", "run(): void; stop(): void")
            ),
        );
        own(
            &format!("export interface Config {{ a: string }}\n{s}"),
            &format!(
                "export interface Config {{ a: string }}\n{}",
                s.replace("make(): Config", "make(a: string): Config")
            ),
        );
        // removed: the const, the interface
        let without_const: String = s
            .lines()
            .filter(|l| !l.contains("const X"))
            .map(|l| format!("{l}\n"))
            .collect();
        own(
            &format!("export interface Config {{ a: string }}\n{s}"),
            &format!("export interface Config {{ a: string }}\n{without_const}"),
        );
        let without_interface: String = s
            .lines()
            .filter(|l| !l.contains("interface X"))
            .map(|l| format!("{l}\n"))
            .collect();
        own(
            &format!("export interface Config {{ a: string }}\n{s}"),
            &format!("export interface Config {{ a: string }}\n{without_interface}"),
        );
    }
    own(
        "export interface X {}\nexport const X = 1;\n",
        "export const X = 1;\n",
    );
    own("/** @internal */\nexport interface X { run(): void }\nexport const X: { make(a: string): X } = null as any;\n", "/** @internal */\nexport interface X { run(): void }\nexport const X: { make(a: number): X } = null as any;\n");
    own("/** @internal */\nexport interface X { run(): void }\nexport const X: { make(): X } = null as any;\n", "/** @internal */\nexport interface X { run(): void }\n");
    own("function makeX() { return { a: 1 }; }\nexport interface X { run(): void }\nexport const X = makeX();\n", "function makeX() { return { a: 'x' }; }\nexport interface X { run(): void; stop(): void }\nexport const X = makeX();\n");
}

#[test]
fn underscore_fields_of_a_type_the_class_returns() {
    let class = |field: &str, cfg: &str| {
        format!("{cfg}export declare class X {{\n  {field}\n  getConfig(): Config;\n  static create(c: Config): X;\n}}\n")
    };
    own(
        &class(
            "_config: Config;",
            "export interface Config { a: string }\n",
        ),
        &class(
            "_config: Config | undefined;",
            "export interface Config { a: string | number }\n",
        ),
    );
    own(
        &class(
            "_config: Config;",
            "export interface Config { a: string }\n",
        ),
        &class(
            "_config: Config;",
            "export interface Config { a: string | number }\n",
        ),
    );
    own(
        &class(
            "_def: { config: Config };",
            "export interface Config { a: string }\n",
        ),
        &class(
            "_def: { config: Config; extra: 1 };",
            "export interface Config { a: string }\n",
        ),
    );
    own(
        &class(
            "protected _config: Config;",
            "export interface Config { a: string }\n",
        ),
        &class(
            "protected _config: Config | null;",
            "export interface Config { a: string; b: string }\n",
        ),
    );
    // inherited from a base whose own text changed
    let based = |field: &str, cfg: &str| {
        format!("{cfg}export declare class Base {{\n  {field}\n}}\nexport declare class X extends Base {{\n  getConfig(): Config;\n}}\n")
    };
    own(
        &based(
            "_config: Config;",
            "export interface Config { a: string }\n",
        ),
        &based(
            "_config: Config | undefined;",
            "export interface Config { a: string | number }\n",
        ),
    );
    own(
        &based(
            "_def: { c: Config };",
            "export interface Config { a: string }\n",
        ),
        &based(
            "_def: { c: Config; d: 1 };",
            "export interface Config { a: string }\n",
        ),
    );
    // an untyped field holding a function (its value is its signature; the class's text doesn't show it)
    let valued = |value: &str, cfg: &str| {
        format!("{cfg}export class X {{\n  _make = {value};\n  getConfig(): Config {{ return null as any; }}\n}}\n")
    };
    own(
        &valued(
            "(c: Config): Config => c",
            "export interface Config { a: string }\n",
        ),
        &valued(
            "(c: Config, n?: number): Config => c",
            "export interface Config { a: string | number }\n",
        ),
    );
    own(
        &valued(
            "(c: Config): Config => c",
            "export interface Config { a: string }\n",
        ),
        &valued(
            "(c: Config, n?: number): Config => c",
            "export interface Config { a: string }\n",
        ),
    );
    let imp = "import type { Config } from '@my-scope/dep';\n";
    through_dep(&format!(
        "{imp}export declare class X {{\n  _config: Config;\n  getConfig(): Config;\n}}\n"
    ));
}

#[test]
fn overloads_static_instance_internal_constructors_functions() {
    own(
        "export class X {\n  static foo(a: string): void {}\n  foo(): void {}\n}\n",
        "export class X {\n  foo(): void {}\n}\n",
    );
    own(
        "export declare class X {\n  foo(a: string): void;\n  foo(a: number): void;\n}\n",
        "export declare class X {\n  foo(a: string): void;\n}\n",
    );
    own("export declare class X {\n  static foo(a: string): void;\n  static foo(a: number): void;\n}\n", "export declare class X {\n  static foo(a: string): void;\n}\n");
    own(
        "export declare class X {\n  foo(a: string): void;\n  foo(a: number): void;\n}\n",
        "export declare class X {\n  /** @internal */\n  foo(a: string): void;\n}\n",
    );
    own(
        "export declare class X {\n  constructor(a: string);\n  constructor(a: number);\n}\n",
        "export declare class X {\n  constructor(a: string);\n}\n",
    );
    own(
        "export declare class X {\n  foo(a: string): void;\n}\n",
        "export declare class X {\n  foo(a: string): void;\n  foo(a: number): void;\n}\n",
    );
    own("export interface X { run(): void }\nexport function f(a: string): void;\nexport function f(a: number): void;\nexport function f(a: any): void {}\n", "export interface X { run(): void }\nexport function f(a: string): void;\nexport function f(a: any): void {}\n");
    own("export interface X {\n  on(e: 'a', cb: () => void): void;\n  on(e: 'b', cb: (n: number) => void): void;\n}\n", "export interface X {\n  on(e: 'a', cb: () => void): void;\n}\n");
}

#[test]
fn error_subclasses() {
    for member in [
        "message: string;",
        "name: string;",
        "stack?: string;",
        "cause?: unknown;",
        "get message() { return 'x'; }",
        "static message: string = 'x';",
        "readonly message: string;",
        "code: string;",
    ] {
        own(
            &format!("export class X extends Error {{\n  {member}\n}}\n"),
            "export class X extends Error {}\n",
        );
    }
    own("export class Base extends Error {}\nexport class X extends Base {\n  message: string;\n}\n", "export class Base extends Error {}\nexport class X extends Base {}\n");
}

#[test]
fn class_to_interface_and_const_and_back() {
    let class = "export class X {\n  constructor(a: string) {}\n  static make(): X { return null as any; }\n  static foo(): X { return null as any; }\n  foo(): void {}\n  run(): void {}\n}\n";
    own(
        class,
        "export interface X { run(): void }\nexport const X: { foo(): X } = null as any;\n",
    );
    own(class, "export interface X { run(): void; foo(): void }\nexport const X: Ctor<X> = null as any;\ntype Ctor<T> = { new (a: string): T; make(): T; foo(): T };\n");
    own(class, "export interface X { run(): void; foo(): void }\nexport const X: { new (a: string): X; make(): X; foo(): X } = null as any;\n");
    own(class, "export interface X { run(): void; foo(): void }\nexport function X(a: string): X { return null as any; }\n");
    own("export interface X { run(): void }\nexport const X: { create(): X; readonly version: string } = null as any;\n", "export class X {\n  static version = '1';\n  run(): void {}\n}\n");
    own(
        "export interface X { run(): void }\nexport const X = { OK: 200, GONE: 410 };\n",
        "export class X {\n  static OK = 200;\n  run(): void {}\n}\n",
    );
    // zod 3 → 4: a class becomes an interface extending a base interface, each with a const of its name
    own(
        "export class ZodType<Output = any, Def = any, Input = Output> {\n  constructor(def: Def) {}\n  optional(): this { return this; }\n}\nexport class X extends ZodType<string, StringDef, string> {\n  min(n: number): this { return this; }\n}\ninterface StringDef {}\n",
        "export interface _ZodType<out I = unknown> {\n  optional(): this;\n}\nexport interface ZodType<out O = unknown, out I = unknown> extends _ZodType<I> {}\nexport const ZodType: Ctor<ZodType> = null as any;\nexport interface _X<T = unknown> extends _ZodType<T> {\n  min(n: number): this;\n}\nexport const _X: Ctor<_X> = null as any;\nexport interface X extends _X<string> {}\nexport const X: Ctor<X> = null as any;\ntype Ctor<T> = { new (def: unknown): T };\n",
    );
}

#[test]
fn bases_type_arguments_and_variance() {
    own(
        "export interface Base<T> { get(): T }\nexport interface X extends Base<string> {}\n",
        "export interface Base<T> { get(): T }\nexport interface X extends Base<number> {}\n",
    );
    own(
        "export interface X<T> { get(): T }\n",
        "export interface X<out T> { get(): T }\n",
    );
    own(
        "export interface X<T> { get(): T }\n",
        "export interface X<T, U> { get(): T }\n",
    );
    own(
        "export interface X<T, U = string> { get(): T }\n",
        "export interface X<T> { get(): T }\n",
    );
    own(
        "export class Base { run(): void {} }\nexport class X { run(): void {} stop(): void {} }\n",
        "export class Base { run(): void {} }\nexport class X extends Base { stop(): void {} }\n",
    );
    own(
        "export class Base { run(): void {} }\nexport class X extends Base { stop(): void {} }\n",
        "export class Base {}\nexport class X extends Base { stop(): void {} }\n",
    );
}

#[test]
fn parameters_widened_narrowed_removed() {
    own("export interface X { run(): void }\nexport function f(a: string, b?: string): void {}\n", "export interface X { run(): void }\nexport function f(a: string, b?: string | number): void {}\n");
    own("export interface X { run(): void }\nexport function f(a: string, b?: string | number): void {}\n", "export interface X { run(): void }\nexport function f(a: string, b?: string): void {}\n");
    own(
        "export interface X { run(): void }\nexport function f(a: string, b?: number): void {}\n",
        "export interface X { run(): void }\nexport function f(a: string): void {}\n",
    );
    own("export interface X { run(): void }\nexport function f(this: Window, a?: string): void {}\n", "export interface X { run(): void }\nexport function f(this: Window): void {}\n");
}

#[test]
fn subpath_exports() {
    let pj = "{\n  \"name\": \"@my-scope/schema\",\n  \"exports\": { \".\": \"./index.ts\", \"./sub\": \"./sub.ts\" }\n}\n";
    let schema = "export interface X { run(): void }\n";
    tag_change(
        (CONFIG, CONFIG),
        (schema, schema),
        &[
            ("ui/schema/package.json", pj, pj),
            ("ui/schema/sub.ts", "function makeY() { return { a: 1 }; }\nexport interface Y { run(): void }\nexport const Y = makeY();\n", "function makeY() { return { a: 'x' }; }\nexport interface Y { run(): void; stop(): void }\nexport const Y = makeY();\n"),
        ],
    );
    tag_change(
        (CONFIG, CONFIG_WIDENED),
        (schema, schema),
        &[("ui/schema/package.json", pj, pj), ("ui/schema/sub.ts", "import type { Config } from '@my-scope/dep';\nexport interface Y { run(): void }\nexport const Y: { make(): Config } = null as any;\n", "import type { Config } from '@my-scope/dep';\nexport interface Y { run(): void }\nexport const Y: { make(): Config } = null as any;\n")],
    );
}
