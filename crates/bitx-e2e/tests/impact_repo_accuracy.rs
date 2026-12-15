//! `bitx impact --repo <path>` on a zod 3 → 4 shaped change: what tsc says breaks in a consumer, and only that.
//! Members moved into a base interface are inherited, not removed; a removed optional parameter breaks only the calls
//! passing it; a base's namespace-qualified type arguments aren't type parameters; an implicit constructor isn't
//! removed; and a read of a member whose type changed is reviewed.

use crate::common;

use common::Helper;
use serde_json::json;
use std::process::Command;

fn git(h: &Helper, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

const V3: &str = "export interface ZodTypeDef { description?: string }
export class ZodType<Output = any, Def extends ZodTypeDef = ZodTypeDef, Input = Output> {
  readonly _def!: Def;
  constructor(def: Def) {}
  optional(): ZodType<Output | undefined> { return this as any; }
}
export interface ZodStringDef extends ZodTypeDef { checks: { kind: string; value: number }[] }
export class ZodString extends ZodType<string, ZodStringDef, string> {
  min(minLength: number, message?: string): this { return this; }
  max(maxLength: number, message?: string): this { return this; }
}
export class ZodNumber extends ZodType<number, ZodTypeDef, number> {}
export class ZodObject<T, UnknownKeys = string, Catchall = unknown> extends ZodType<T, ZodTypeDef, T> {
  strict(message?: string): ZodObject<T, 'strict', Catchall> { return this as any; }
}
export function string(params?: { description?: string }): ZodString { return new ZodString({ checks: [] }); }
export function number(params?: { description?: string }): ZodNumber { return new ZodNumber({}); }
export function any(params?: { description?: string }): ZodType { return new ZodType({}); }
export function object<T>(shape: T, params?: { description?: string }): ZodObject<T> { return new ZodObject({}); }
";

const V4: &str = "import * as core from './core';
export interface _ZodType<out Internals extends core.$ZodTypeInternals = core.$ZodTypeInternals> {
  _def: Internals['def'];
  optional(): ZodType;
}
export interface ZodType<out Output = unknown, out Input = unknown, out Internals extends core.$ZodTypeInternals = core.$ZodTypeInternals> extends _ZodType<Internals> {}
export const ZodType: core.$constructor<ZodType> = core.$constructor('ZodType');
export interface _ZodString<T extends core.$ZodStringInternals<unknown> = core.$ZodStringInternals<unknown>> extends _ZodType<T> {
  min(minLength: number, params?: string | core.$ZodCheckMinLengthParams): this;
  max(maxLength: number, params?: string | core.$ZodCheckMaxLengthParams): this;
}
export const _ZodString: core.$constructor<_ZodString> = core.$constructor('_ZodString');
export interface ZodString extends _ZodString<core.$ZodStringInternals<string>> {}
export const ZodString: core.$constructor<ZodString> = core.$constructor('ZodString');
export interface ZodNumber extends _ZodType<core.$ZodNumberInternals<number>> {}
export const ZodNumber: core.$constructor<ZodNumber> = core.$constructor('ZodNumber');
export interface ZodObject<out Shape = unknown, out Config = unknown> extends _ZodType<core.$ZodTypeInternals> {
  strict(): ZodObject<Shape, Config>;
}
export const ZodObject: core.$constructor<ZodObject> = core.$constructor('ZodObject');
export function string(params?: string | core.$ZodStringParams): ZodString { return new ZodString({}); }
export function number(params?: string | core.$ZodNumberParams): ZodNumber { return new ZodNumber({}); }
export function any(): ZodType { return new ZodType({}); }
export function object<T>(shape?: T, params?: string | core.$ZodObjectParams): ZodObject<T> { return new ZodObject({}); }
";

const CORE: &str = "export interface $ZodTypeInternals { def: { type: string } }
export interface $ZodStringInternals<T> extends $ZodTypeInternals { output: T }
export interface $ZodNumberInternals<T> extends $ZodTypeInternals { output: T }
export interface $ZodCheckMinLengthParams { error?: string }
export interface $ZodCheckMaxLengthParams { error?: string }
export interface $ZodStringParams { error?: string }
export interface $ZodNumberParams { error?: string }
export interface $ZodObjectParams { error?: string }
export type $constructor<T> = { new (def: unknown): T };
export function $constructor(name: string): any { return null; }
";

/// `@acme/schema` at its zod 3 shape, committed, then at its zod 4 shape; `../app`, a repository using it.
fn workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string(),
    );
    h.write(
        "packages/schema/package.json",
        &json!({ "name": "@acme/schema", "version": "3.25.0", "main": "index.ts" }).to_string(),
    );
    h.write("packages/schema/index.ts", V3);
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "v3"]);
    h.write("packages/schema/index.ts", V4);
    h.write("packages/schema/core.ts", CORE);
    let app = h.root.join("app");
    let w = |rel: &str, src: &str| {
        let p = app.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, src).unwrap();
    };
    w(
        "src/schemas.ts",
        "import * as z from '@acme/schema';
import { ZodString, ZodNumber, ZodObject, ZodType } from '@acme/schema';

export const name = z.string().min(1).max(20);
export const loose = z.any();
export const described = z.any({ description: 'x' });
export const user = z.object({ name }).strict();
export const closed = z.object({ name }).strict('no extra keys');
export function size(n: ZodNumber): ZodNumber { return n; }
export function shape(o: ZodObject<{ a: string }>): ZodObject<{ a: string }, 'strict', unknown> { return o as any; }
export function kind(s: ZodType): string { return s.constructor.name; }
export function checks(s: ZodString) {
  return s._def.checks;
}
",
    );
    h
}

fn uses(h: &Helper) -> Vec<(u64, String, String, String)> {
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = &v["consumers"][0];
    c["uses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            (
                u["line"].as_u64().unwrap(),
                u["export"].as_str().unwrap().to_string(),
                u["verdict"].as_str().unwrap().to_string(),
                u["note"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn only_what_tsc_rejects_breaks() {
    let h = workspace();
    let u = uses(&h);
    let breaks: Vec<(u64, String, String)> = u
        .iter()
        .filter(|x| x.2 == "breaks")
        .map(|x| (x.0, x.1.clone(), x.3.clone()))
        .collect();
    // `z.any({…})` passes the removed parameter; `.strict('…')` too; `ZodObject<…, 'strict', unknown>` passes 3 type
    // arguments to a type that takes 2 - and nothing else breaks
    assert_eq!(
        breaks,
        [
            (
                6,
                "any".to_string(),
                "passes 1 argument: parameter `params` removed".to_string()
            ),
            (
                8,
                "ZodObject.strict".to_string(),
                "passes 1 argument: parameter `message` removed".to_string()
            ),
            (
                10,
                "ZodObject".to_string(),
                "passes 3 type arguments: type parameter `Catchall` removed".to_string()
            ),
        ],
        "{u:#?}"
    );
    // `min`/`max` moved into the base interface `_ZodString`: inherited, not removed
    assert!(
        !u.iter().any(|x| x.1.ends_with(".min") && x.2 == "breaks"),
        "{u:#?}"
    );
    // `core` in `_ZodNumber<core.$ZodNumberInternals<number>>` isn't a type parameter
    assert!(!u.iter().any(|x| x.3.contains("`core`")), "{u:#?}");
    // `s.constructor` isn't a use of `ZodType`'s constructor - which, now the const's, is to review, not removed
    assert!(
        !u.iter()
            .any(|x| x.1 == "ZodType.constructor" && x.2 == "breaks"),
        "{u:#?}"
    );
}

#[test]
fn a_member_whose_type_changed_is_reviewed_where_it_is_read() {
    let h = workspace();
    let u = uses(&h);
    let review = u
        .iter()
        .find(|x| x.0 == 13 && x.2 == "review")
        .unwrap_or_else(|| panic!("`s._def` reviewed: {u:#?}"));
    assert!(
        review.3.contains("reads `_def`") && review.3.contains("internal API"),
        "{review:?}"
    );
    assert_eq!(
        u.iter().filter(|x| x.0 == 13).count(),
        1,
        "once a line, whichever schema type's: {u:#?}"
    );
}
