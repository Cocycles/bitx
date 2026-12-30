//! `bitx impact` doesn't call a change breaking when it isn't: a type that reads the same in both versions and holds
//! a member keyed by a unique symbol (TypeScript compares those by identity, so the two versions' copies never fit
//! each other) is compared by shape; a const typed by its overloads (Effect's `dual` APIs) is compared as a set -
//! reordered or with an overload added it isn't breaking, an overload removed is. A consumer's type error that the
//! old version gives too isn't the change's; one the change introduces is.

use crate::common;

use common::Helper;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// TypeScript 5 for the case, else None (the case says SKIPPED, or fails on CI)
fn typescript(case: &str) -> Option<PathBuf> {
    let ts = common::typescript_5_package();
    if ts.is_none() {
        common::skipped_without_typescript(case);
    }
    ts
}

/// `Option` and `Span` the way Effect declares them: members keyed by unique symbols - one declared
/// (`declare const TypeId: unique symbol`), one inferred (`const NodeInspectSymbol = Symbol.for(…)`).
const TRACER: &str = "export declare const TypeId: unique symbol;
export const NodeInspectSymbol = Symbol.for('nodejs.util.inspect.custom');
export interface Inspectable {
  [NodeInspectSymbol](): unknown;
}
export interface None<A> extends Inspectable {
  readonly [TypeId]: { readonly _A: A };
  readonly _tag: 'None';
}
export interface Some<A> extends Inspectable {
  readonly [TypeId]: { readonly _A: A };
  readonly _tag: 'Some';
  readonly value: A;
}
export type Option<A> = None<A> | Some<A>;
export interface Span {
  readonly name: string;
  readonly parent: Option<Span>;
}
export interface SpanOptions {
  readonly attributes?: Record<string, unknown> | undefined;
  readonly links?: ReadonlyArray<{ readonly span: Span }> | undefined;
}
export type Status = 'ok' | 'error';
";

/// The library's entry: an API naming the tracer's types, and dual APIs (data-last, then data-first)
const INDEX: &str = "import type { SpanOptions, Status } from './tracer';
export * from './tracer';
export interface Req {
  readonly url: string;
}
export interface Headers {
  readonly accept?: string;
}
export function withSpan(name: string, options?: SpanOptions | undefined): string {
  return name + String(options);
}
export function report(status: Status): Status {
  return status;
}
export declare const bodyJson: {
  (body: unknown): (self: Req) => Req;
  (self: Req, body: unknown): Req;
};
export declare const setUrl: {
  (url: string): (self: Req) => Req;
  (self: Req, url: string): Req;
};
export declare const headers: {
  (name: string): (self: Req) => Req;
  (self: Req, name: string): Req;
};
export type Body = { readonly a: number };
export declare const encode: {
  (body: Body): (self: Req) => Req;
  (self: Req, body: Body): Req;
};
";

/// `@acme/fx` (its source at the repository's root) committed; `../app` uses it, compiled with Effect's strictness
/// (`exactOptionalPropertyTypes`), one of its files with a type error of its own.
fn library(case: &str) -> Option<Helper> {
    let ts = typescript(case)?;
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "@acme/fx", "version": "4.2.1", "main": "index.ts", "types": "index.ts" }).to_string());
    h.write("tracer.ts", TRACER);
    h.write("index.ts", INDEX);
    let modules = h.ws.join("node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&ts, modules.join("typescript")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&ts, modules.join("typescript")).unwrap();
    std::fs::write(h.ws.join(".gitignore"), "node_modules\n").unwrap();
    git(&h.ws, &["init", "-q"]);
    git(&h.ws, &["add", "-A"]);
    git(&h.ws, &["commit", "-qm", "4.2.1"]);
    let app = h.root.join("app");
    write(&app.join("tsconfig.json"), &json!({ "compilerOptions": { "strict": true, "exactOptionalPropertyTypes": true, "target": "es2022", "module": "esnext", "moduleResolution": "bundler" } }).to_string());
    // (an error before any change: `undefined` given to an optional member under `exactOptionalPropertyTypes`)
    write(
        &app.join("src/trace.ts"),
        "import { withSpan, type Headers } from '@acme/fx';\n\ndeclare const accept: string | undefined;\nexport const hs: Headers = { accept };\nexport const s = withSpan('a', {});\n",
    );
    write(&app.join("src/status.ts"), "import { report } from '@acme/fx';\n\nexport const r = report('error');\n");
    write(&app.join("src/request.ts"), "import { bodyJson, setUrl, type Req } from '@acme/fx';\n\nexport const send = (r: Req) => setUrl(bodyJson(r, { a: 1 }), '/x');\nexport const later = bodyJson({ a: 1 });\n");
    Some(h)
}

fn changes(v: &Value) -> Vec<(String, String, String)> {
    v["apiChanges"].as_object().unwrap().values().flat_map(|l| l.as_array().unwrap()).map(|c| (c["name"].as_str().unwrap().to_string(), c["verdict"].as_str().unwrap().to_string(), c["reason"].as_str().unwrap_or("").to_string())).collect()
}

/// (file, line, verdict) of each use to act on (not those listed as safe)
fn findings(v: &Value) -> Vec<(String, u64, String)> {
    v["consumers"][0]["uses"].as_array().unwrap().iter().filter(|u| u["verdict"] != "safe").map(|u| (u["file"].as_str().unwrap().to_string(), u["line"].as_u64().unwrap(), u["verdict"].as_str().unwrap().to_string())).collect()
}

/// `Span` gets an optional member: `withSpan`'s options name it, through `Option<Span>` and its unique-symbol keys,
/// and read the same before and after - not "`SpanOptions | undefined` no longer accepted (now `SpanOptions |
/// undefined`)". The alias `Status`, unchanged, isn't a change either.
#[test]
fn a_type_with_unique_symbol_keys_that_reads_the_same_is_not_breaking() {
    let Some(h) = library(module_path!()) else { return };
    h.write("tracer.ts", &TRACER.replace("  readonly name: string;\n", "  readonly name: string;\n  readonly kind?: string;\n"));
    let v = h.json("impact --base HEAD --offline");
    assert_eq!(v["typescript"]["ran"], true, "{v}");
    let c = changes(&v);
    assert!(c.iter().any(|(n, _, _)| n == "Span.kind"), "{c:#?}");
    assert!(!c.iter().any(|(_, verdict, _)| verdict == "breaking"), "{c:#?}");
    assert!(!c.iter().any(|(_, _, r)| r.contains("no longer accepted")), "{c:#?}");
    // (nor left to review as "compared by identity": the two versions' unique symbols are one)
    assert!(!c.iter().any(|(n, verdict, _)| (n == "withSpan" || n == "SpanOptions") && verdict == "review"), "{c:#?}");
    assert!(!c.iter().any(|(n, _, _)| n == "Status" || n == "report"), "{c:#?}");
}

/// A member keyed by a unique symbol whose type really changed is still breaking.
#[test]
fn a_real_change_under_a_unique_symbol_key_is_breaking() {
    let Some(h) = library(module_path!()) else { return };
    h.write("tracer.ts", &TRACER.replace("  readonly parent: Option<Span>;\n", "  readonly parent: Option<Span>;\n  readonly traceId: string;\n").replace("readonly [TypeId]: { readonly _A: A };\n  readonly _tag: 'Some';", "readonly [TypeId]: { readonly _A: A; readonly _B: A };\n  readonly _tag: 'Some';"));
    let v = h.json("impact --base HEAD --offline");
    assert_eq!(v["typescript"]["ran"], true, "{v}");
    let c = changes(&v);
    assert!(c.iter().any(|(n, verdict, _)| n == "Span.traceId" && verdict == "breaking"), "{c:#?}");
}

/// The dual APIs: `bodyJson` reordered (data-first first) with an optional parameter added to each form - a feature;
/// `setUrl` with an overload added - a feature; `headers` with its data-first form removed - breaking. The consumer's
/// pre-existing error (TS2375 under `exactOptionalPropertyTypes`, in both versions) isn't a break; the call of the
/// removed form is.
#[test]
fn dual_apis_compare_as_overload_sets_and_only_new_errors_break() {
    let Some(h) = library(module_path!()) else { return };
    h.write(
        "index.ts",
        &INDEX
            .replace("  (body: unknown): (self: Req) => Req;\n  (self: Req, body: unknown): Req;\n", "  (self: Req, body: unknown, options?: { readonly contentType?: string }): Req;\n  (body: unknown, options?: { readonly contentType?: string }): (self: Req) => Req;\n")
            .replace("  (self: Req, url: string): Req;\n", "  (self: Req, url: string): Req;\n  (self: Req, url: URL): Req;\n")
            .replace("  (self: Req, name: string): Req;\n", "")
            // (reordered, its parameter's type renamed: syntax can't tell - TypeScript matches each old signature)
            .replace("export type Body = { readonly a: number };\n", "export type Body = { readonly a: number };\nexport type Payload = { readonly a: number };\n")
            .replace("  (body: Body): (self: Req) => Req;\n  (self: Req, body: Body): Req;\n", "  (self: Req, body: Payload): Req;\n  (body: Payload): (self: Req) => Req;\n"),
    );
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = changes(&v);
    let verdict = |name: &str| c.iter().find(|(n, _, _)| n == name).map(|(_, v, r)| (v.clone(), r.clone())).unwrap_or_else(|| panic!("no change to {name}: {c:#?}"));
    assert_eq!(verdict("bodyJson").0, "feature", "{c:#?}");
    assert_eq!(verdict("setUrl").0, "feature", "{c:#?}");
    let (v_encode, why) = verdict("encode");
    assert!(v_encode != "breaking" && why.contains("(TypeScript)"), "{c:#?}");
    let (v_headers, why) = verdict("headers");
    assert_eq!(v_headers, "breaking", "{c:#?}");
    assert!(why.contains("overload removed"), "{why}");
    let consumer = &v["consumers"][0];
    assert_eq!(consumer["typescript"]["ran"], true, "{consumer}");
    let f = findings(&v);
    // (nothing in the app calls `headers`: no use of it breaks, and the pre-existing error isn't one)
    assert!(!f.iter().any(|(_, _, verdict)| verdict == "breaks"), "{f:?}");
}

/// An error the consumer had before the change, which TypeScript names by another code after it (TS2322 before,
/// TS2375 under `exactOptionalPropertyTypes` after: the same assignment that didn't compile) isn't a break.
#[test]
fn an_error_the_old_version_gave_under_another_code_is_not_a_break() {
    let Some(h) = library(module_path!()) else { return };
    write(&h.root.join("app/src/accept.ts"), "import type { Headers } from '@acme/fx';\n\ndeclare const accept: number | undefined;\nexport const hs: Headers = { accept };\n");
    h.write("index.ts", &INDEX.replace("  readonly accept?: string;\n", "  readonly accept?: number;\n"));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    assert_eq!(v["consumers"][0]["typescript"]["ran"], true, "{v}");
    let f = findings(&v);
    assert!(!f.iter().any(|(_, _, verdict)| verdict == "breaks"), "{f:?}");
}

/// The consumer calls the removed data-first form: that call breaks (a new error), its pre-existing error doesn't.
#[test]
fn a_call_of_a_removed_overload_breaks_but_a_pre_existing_error_does_not() {
    let Some(h) = library(module_path!()) else { return };
    write(&h.root.join("app/src/headers.ts"), "import { headers, type Req } from '@acme/fx';\n\nexport const h = (r: Req) => headers(r, 'accept');\n");
    h.write("index.ts", &INDEX.replace("  (self: Req, name: string): Req;\n", ""));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let f = findings(&v);
    let breaks: Vec<&(String, u64, String)> = f.iter().filter(|(_, _, verdict)| verdict == "breaks").collect();
    assert_eq!(breaks, [&("src/headers.ts".to_string(), 3, "breaks".to_string())], "{f:?}");
}

/// (line, note) of each "breaks" in the consumer's `file`
fn breaks_in(v: &Value, file: &str) -> Vec<(u64, String)> {
    v["consumers"][0]["uses"].as_array().unwrap().iter().filter(|u| u["verdict"] == "breaks" && u["file"] == file).map(|u| (u["line"].as_u64().unwrap(), u["note"].as_str().unwrap_or("").to_string())).collect()
}

/// `library` with `extra` added to its entry, committed as the base
fn library_with(case: &str, extra: &str) -> Option<Helper> {
    let h = library(case)?;
    h.write("index.ts", &format!("{INDEX}{extra}"));
    git(&h.ws, &["add", "-A"]);
    git(&h.ws, &["commit", "-qm", "4.2.2"]);
    Some(h)
}

/// rxjs 7.8.1 → 7.8.2 in small: `start`'s argument becomes required (line 3 stops compiling); `stop` always required
/// one (line 4 never compiled). Both say "Expected 1 arguments, but got 0." - the old error on line 4 doesn't hide
/// the new one on line 3, nor is it reported itself.
#[test]
fn an_old_error_with_the_same_message_does_not_hide_a_new_one() {
    let extra = "export declare function start(value?: number): void;\nexport declare function stop(value: number): void;\n";
    let Some(h) = library_with(module_path!(), extra) else { return };
    write(&h.root.join("app/src/calls.ts"), "import { start, stop } from '@acme/fx';\n\nexport const a = () => start();\nexport const b = () => stop();\n");
    h.write("index.ts", &format!("{INDEX}{}", extra.replace("value?: number", "value: number")));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    assert_eq!(v["consumers"][0]["typescript"]["ran"], true, "{v}");
    let b = breaks_in(&v, "src/calls.ts");
    assert_eq!(b.iter().map(|(l, _)| *l).collect::<Vec<_>>(), [3], "{b:?}");
}

/// A required member `trace` added to `Logger`; the consumer's `const log: Logger = { info: jest.fn() }` had "Cannot
/// find name 'jest'" before (no jest types) and has it still: the missing `trace` is the break, not hidden by it.
#[test]
fn an_old_error_in_the_same_statement_does_not_hide_a_new_one() {
    let extra = "export interface Logger {\n  info(msg: string): void;\n}\n";
    let Some(h) = library_with(module_path!(), extra) else { return };
    write(&h.root.join("app/src/logger.ts"), "import type { Logger } from '@acme/fx';\n\nexport const log: Logger = { info: jest.fn() };\n");
    h.write("index.ts", &format!("{INDEX}{}", extra.replace("  info(msg: string): void;\n", "  info(msg: string): void;\n  trace(msg: string): void;\n")));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    assert_eq!(v["consumers"][0]["typescript"]["ran"], true, "{v}");
    let b = breaks_in(&v, "src/logger.ts");
    assert!(b.iter().any(|(l, note)| *l == 3 && note.contains("'trace'")), "{b:?}");
    assert!(!b.iter().any(|(_, note)| note.contains("jest")), "{b:?}");
}

/// `mode`'s union widened ('a' | 'b' → 'a' | 'b' | 'c', additive). The consumer's `mode('x')` never compiled; it
/// still doesn't, with a message that prints the wider union. Not a break of this change.
#[test]
fn a_pre_existing_error_whose_message_prints_a_widened_union_is_not_a_break() {
    let extra = "export declare function mode(m: 'a' | 'b'): void;\n";
    let Some(h) = library_with(module_path!(), extra) else { return };
    write(&h.root.join("app/src/mode.ts"), "import { mode } from '@acme/fx';\n\nexport const m = () => mode('x');\n");
    h.write("index.ts", &format!("{INDEX}{}", extra.replace("'a' | 'b'", "'a' | 'b' | 'c'")));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    assert_eq!(v["consumers"][0]["typescript"]["ran"], true, "{v}");
    let b = breaks_in(&v, "src/mode.ts");
    assert!(b.is_empty(), "{b:?}");
}

/// `tick` gets an optional second parameter (additive). The consumer's `tick(1, 2, 3)` never compiled ("Expected 1
/// arguments, but got 3." → "Expected 1-2 arguments, but got 3."). Not a break of this change.
#[test]
fn a_pre_existing_arity_error_after_an_optional_parameter_is_added_is_not_a_break() {
    let extra = "export declare function tick(a: number): void;\n";
    let Some(h) = library_with(module_path!(), extra) else { return };
    write(&h.root.join("app/src/tick.ts"), "import { tick } from '@acme/fx';\n\nexport const t = () => tick(1, 2, 3);\n");
    h.write("index.ts", &format!("{INDEX}{}", extra.replace("a: number)", "a: number, b?: number)")));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    assert_eq!(v["consumers"][0]["typescript"]["ran"], true, "{v}");
    let b = breaks_in(&v, "src/tick.ts");
    assert!(b.is_empty(), "{b:?}");
}

/// The same as above, but the excess arguments are calls (`tick(1, n(), n())`): TypeScript reports the excess on the
/// first excess argument, itself a call - the error is `tick`'s (the call passing as many as it says), not that
/// argument's, which moves with the optional parameter.
#[test]
fn review3_pre_existing_arity_error_with_call_arguments_is_not_a_break() {
    let extra = "export declare function tick(a: number): void;\nexport declare function n(): number;\n";
    let Some(h) = library_with(module_path!(), extra) else { return };
    write(&h.root.join("app/src/tick.ts"), "import { tick, n } from '@acme/fx';\n\nexport const t = () => tick(1, n(), n());\n");
    h.write("index.ts", &format!("{INDEX}{}", extra.replace("tick(a: number)", "tick(a: number, b?: number)")));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    assert_eq!(v["consumers"][0]["typescript"]["ran"], true, "{v}");
    let b = breaks_in(&v, "src/tick.ts");
    assert!(b.is_empty(), "{b:?}");
}

/// An optional member added to `configure`'s options (additive). The consumer's `configure({ a: 1 })` never
/// compiled; TypeScript elaborates the same failure. Not a break.
#[test]
fn a_pre_existing_assignment_error_after_an_optional_member_is_added_is_not_a_break() {
    let extra = "export declare function configure(o: { a: string }): void;\n";
    let Some(h) = library_with(module_path!(), extra) else { return };
    write(&h.root.join("app/src/conf.ts"), "import { configure } from '@acme/fx';\n\nexport const c = () => configure({ a: 1 });\n");
    h.write("index.ts", &format!("{INDEX}{}", extra.replace("{ a: string }", "{ a: string; b?: string }")));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    assert_eq!(v["consumers"][0]["typescript"]["ran"], true, "{v}");
    let b = breaks_in(&v, "src/conf.ts");
    assert!(b.is_empty(), "{b:?}");
}

/// `many(1, 2, 3)` was too many for `many(a)`; the change makes it take four required. "Expected 4 arguments, but got
/// 3." on the same call isn't the old "Expected 1 arguments, but got 3.": a break.
#[test]
fn a_call_with_too_many_arguments_that_now_has_too_few_breaks() {
    let extra = "export declare function many(a: number): void;\n";
    let Some(h) = library_with(module_path!(), extra) else { return };
    write(&h.root.join("app/src/many.ts"), "import { many } from '@acme/fx';\n\nexport const m = () => many(1, 2, 3);\n");
    h.write("index.ts", &format!("{INDEX}{}", extra.replace("a: number)", "a: number, b: number, c: number, d: number)")));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    assert_eq!(v["consumers"][0]["typescript"]["ran"], true, "{v}");
    let b = breaks_in(&v, "src/many.ts");
    assert!(b.iter().any(|(l, note)| *l == 3 && note.contains("Expected 4 arguments")), "{b:?}");
}

/// `outer(inner(1))`: the change gives `outer` an optional second parameter (its old "Expected 2 arguments, but got
/// 1." goes) and makes `inner` take two (the same message, now on `inner`'s call): `inner`'s is a break, not
/// `outer`'s old error.
#[test]
fn a_nested_calls_new_argument_count_error_is_not_its_outer_calls_old_one() {
    let extra = "export declare function outer(a: number, b: number): number;\nexport declare function inner(a: number): number;\n";
    let Some(h) = library_with(module_path!(), extra) else { return };
    write(&h.root.join("app/src/nested.ts"), "import { outer, inner } from '@acme/fx';\n\nexport const n = () => outer(inner(1));\n");
    h.write("index.ts", &format!("{INDEX}{}", extra.replace("a: number, b: number): number", "a: number, b?: number): number").replace("inner(a: number)", "inner(a: number, b: number)")));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    assert_eq!(v["consumers"][0]["typescript"]["ran"], true, "{v}");
    let b = breaks_in(&v, "src/nested.ts");
    assert!(b.iter().any(|(l, note)| *l == 3 && note.contains("Expected 2 arguments, but got 1.")), "{b:?}");
}
