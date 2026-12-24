//! `bitx impact --repo` / `--package` says "breaks" only where a type check confirms it. Each case recreates a
//! pattern a field test of popular npm releases found reported as broken when it wasn't (a library repository's own
//! node_modules holding an older copy of the library, ...); `scripts/impact-precision.sh` runs the real repositories.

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

fn link(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(from, to).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(from, to).unwrap();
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

/// A library repository like rxjs's: one package at its root (`@acme/stream`, its manifest naming build output that
/// an unbuilt clone doesn't have - `dist/`), its source in `src/` with a subpath `./ops`, committed; `../app` imports
/// `first` and `map` from it, compiled with `strict`.
fn library(case: &str) -> Option<Helper> {
    let ts = typescript(case)?;
    let h = Helper::new();
    h.remove(".bitmap");
    let manifest = json!({
        "name": "@acme/stream",
        "version": "7.0.0",
        "main": "./dist/cjs/index.js",
        "types": "./dist/types/index.d.ts",
        "exports": {
            ".": { "types": "./dist/types/index.d.ts", "default": "./dist/cjs/index.js" },
            "./ops": { "types": "./dist/types/ops/index.d.ts", "default": "./dist/cjs/ops/index.js" }
        }
    });
    h.write("package.json", &manifest.to_string());
    h.write("src/index.ts", "export class Stream<T> {\n  constructor(public value: T) {}\n  next(value?: T): void {\n    this.value = value as T;\n  }\n}\nexport function first<T>(s: Stream<T>): T {\n  return s.value;\n}\n");
    h.write("src/ops/index.ts", "import { Stream } from '../index';\nexport function map<T, R>(s: Stream<T>, f: (v: T) => R): Stream<R> {\n  return new Stream(f(s.value));\n}\n");
    link(&ts, &h.ws.join("node_modules/typescript"));
    std::fs::write(h.ws.join(".gitignore"), "node_modules\n").unwrap();
    git(&h.ws, &["init", "-q"]);
    git(&h.ws, &["add", "-A"]);
    git(&h.ws, &["commit", "-qm", "init"]);
    let app = h.root.join("app");
    write(&app.join("tsconfig.json"), &json!({ "compilerOptions": { "strict": true, "target": "es2022", "module": "esnext", "moduleResolution": "bundler" } }).to_string());
    write(&app.join("src/read.ts"), "import { Stream, first } from '@acme/stream';\nimport { map } from '@acme/stream/ops';\n\nexport const n: number = first(map(new Stream('a'), (s) => s.length));\nexport function push(s: Stream<number>) {\n  s.next(1);\n}\n");
    Some(h)
}

fn consumer(v: &Value) -> &Value {
    &v["consumers"][0]
}

/// (file, line, verdict) of each use that isn't a safe one
fn findings(c: &Value) -> Vec<(String, u64, String)> {
    c["uses"].as_array().unwrap().iter().filter(|u| u["verdict"] != "safe").map(|u| (u["file"].as_str().unwrap().to_string(), u["line"].as_u64().unwrap(), u["verdict"].as_str().unwrap().to_string())).collect()
}

/// The library repository's own node_modules holds an older release of the library (installed for its tooling),
/// without `first` or the `./ops` subpath: TypeScript reads the repository's source - never that copy - so the app is
/// safe (no "no exported member `first`"), and a real break - `next(value)` now required - is still found on its line.
#[test]
fn the_changed_library_resolves_to_its_source_not_a_nested_older_copy() {
    let Some(h) = library(module_path!()) else { return };
    let old = h.ws.join("node_modules/@acme/stream");
    write(&old.join("package.json"), &json!({ "name": "@acme/stream", "version": "6.0.0", "types": "index.d.ts" }).to_string());
    write(&old.join("index.d.ts"), "export declare class Stream<T> {\n  value: T;\n  constructor(value: T);\n}\n");
    // no API change: safe, type-checked
    h.write("src/index.ts", &h.read("src/index.ts").replace("this.value = value as T;", "this.value = value as T; // set"));
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert_eq!(c["typescript"]["ran"], true, "{c}");
    assert!(c["typescript"]["unreached"].is_null(), "{c}");
    assert_eq!(findings(c), Vec::<(String, u64, String)>::new(), "{c}");
    assert!(!c.to_string().contains("no exported member"), "{c}");
    // `next(value?: T)` → `next(value: T)`: the app passes it - still safe; a call passing nothing breaks
    h.write("src/index.ts", &h.read("src/index.ts").replace("next(value?: T)", "next(value: T)"));
    write(&h.root.join("app/src/empty.ts"), "import { Stream } from '@acme/stream';\n\nexport function reset(s: Stream<number>) {\n  s.next();\n}\n");
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert_eq!(findings(c), [("src/empty.ts".to_string(), 4, "breaks".to_string())], "{c}");
    // the file passing a value uses `next` safely: listed with its line, type-checked (who uses a change, in JSON)
    let safe: Vec<(&str, u64, &str)> = c["uses"].as_array().unwrap().iter().filter(|u| u["verdict"] == "safe").map(|u| (u["file"].as_str().unwrap(), u["line"].as_u64().unwrap(), u["confidence"].as_str().unwrap())).collect();
    assert!(safe.contains(&("src/read.ts", 6, "type-checked")), "{c}");
}

/// `next(value?: T)` → `next(value: T)` with the app's `s.next()` in a file of its own: the setup of the cases below
fn required_next(h: &Helper) {
    h.write("src/index.ts", &h.read("src/index.ts").replace("next(value?: T)", "next(value: T)"));
    write(&h.root.join("app/src/empty.ts"), "import { Stream } from '@acme/stream';\n\nexport function reset(s: Stream<number>) {\n  s.next();\n}\n");
}

/// A consumer's TypeScript that fails as the worker runs it (an incompatible build, a crash): the failure is said
/// first, and what syntax saw - `s.next()` passing no argument, whatever `s` is - is a review it can't tell, never a
/// "breaks"
#[test]
fn a_failed_type_check_says_so_and_breaks_nothing() {
    let Some(h) = library(module_path!()) else { return };
    required_next(&h);
    let fake = h.root.join("app/node_modules/typescript");
    write(&fake.join("package.json"), &json!({ "name": "typescript", "version": "5.0.0-broken", "main": "index.js" }).to_string());
    write(&fake.join("index.js"), "module.exports = { version: '5.0.0-broken', createProgram() { throw new Error('boom'); } };\n");
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert_eq!(c["typescript"]["ran"], false, "{c}");
    let f = findings(c);
    assert!(!f.iter().any(|(_, _, v)| v == "breaks"), "{c}");
    assert!(f.contains(&("src/empty.ts".to_string(), 4, "review".to_string())), "{c}");
    let note = c["uses"].as_array().unwrap().iter().find(|u| u["file"] == "src/empty.ts" && u["verdict"] != "safe").unwrap()["note"].as_str().unwrap().to_string();
    assert!(note.starts_with("can't tell without a type check"), "{note}");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --repo ../app"));
    let repo = &out[out.find("REPO").unwrap()..];
    let lines: Vec<&str> = repo.lines().collect();
    assert!(lines[1].contains("TypeScript didn't run") && lines[1].contains("can't tell"), "{out}");
    assert!(lines[2].trim_start().starts_with("review") && !repo.contains('✖'), "{out}");
}

/// `--package` of published packages using the library, with `first` removed and `next(value)` now required. One is
/// plain JavaScript: TypeScript checks it as JavaScript against the library's source, its verdicts
/// "inferred-from-js" - an import of the removed `first` still breaks, but `next()` on a `Stream` whose type argument
/// JavaScript erased (`new Stream(x)`, `T` inferred) is a review: likely, not confirmed. One ships declarations: what
/// they reference is type-checked.
#[test]
fn a_package_without_types_is_inferred_and_only_type_independent_breaks_are_breaks() {
    let Some(h) = library(module_path!()) else { return };
    let reg = h.npm_registry(&["@use"]);
    let js = common::Package::new("@use/js-app", "1.0.0")
        .manifest(json!({ "dependencies": { "@acme/stream": "^7.0.0" }, "repository": { "type": "git", "url": "git+https://github.com/use/js-app.git" } }))
        .file("index.js", "import { first } from '@acme/stream';\n\nexport const head = (s) => first(s);\n")
        .file("lib/reset.js", "import { Stream } from '@acme/stream';\n\nexport function reset(x) {\n  const s = new Stream(x);\n  s.next();\n  return s;\n}\n");
    reg.publish(&h, &js);
    let typed = common::Package::new("@use/typed-app", "1.0.0")
        .manifest(json!({ "types": "index.d.ts", "dependencies": { "@acme/stream": "^7.0.0" } }))
        .file("index.js", "export const head = (s) => s.value;\n")
        .file("index.d.ts", "import { first } from '@acme/stream';\nexport declare const head: typeof first;\n");
    reg.publish(&h, &typed);
    required_next(&h);
    h.write("src/index.ts", &h.read("src/index.ts").replace("export function first<T>(s: Stream<T>): T {\n  return s.value;\n}\n", ""));

    let v = h.json("impact --base HEAD --offline --package @use/js-app");
    let c = consumer(&v);
    assert_eq!(c["typescript"]["ran"], true, "{c}");
    let uses = c["uses"].as_array().unwrap();
    let at = |file: &str| uses.iter().find(|u| u["file"] == file && u["verdict"] != "safe").unwrap_or_else(|| panic!("no finding in {file}: {c}"));
    let import = at("index.js");
    assert_eq!((import["verdict"].as_str(), import["confidence"].as_str()), (Some("breaks"), Some("inferred-from-js")), "{c}");
    let next = at("lib/reset.js");
    assert_eq!((next["verdict"].as_str(), next["line"].as_u64()), (Some("review"), Some(5)), "{c}");
    assert!(next["note"].as_str().unwrap().contains("likely, not confirmed"), "{c}");
    assert!(!uses.iter().any(|u| u["verdict"] == "breaks" && u["confidence"] == "type-checked"), "{c}");
    assert_eq!(c["source"], "https://github.com/use/js-app", "{c}");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --package @use/js-app"));
    assert!(out.contains("inferred from JavaScript") && out.contains("--repo https://github.com/use/js-app"), "{out}");

    let v = h.json("impact --base HEAD --offline --package @use/typed-app");
    let c = consumer(&v);
    let d = c["uses"].as_array().unwrap().iter().find(|u| u["file"] == "index.d.ts" && u["verdict"] != "safe").unwrap_or_else(|| panic!("{c}"));
    assert_eq!((d["verdict"].as_str(), d["confidence"].as_str()), (Some("breaks"), Some("type-checked")), "{c}");
}

/// rxjs's shape: a class with a protected member (TypeScript compares it by identity across the two versions), a type
/// guard returning it (`isStream(x): x is Stream<unknown>`), and a method under a computed key that isn't a literal
/// (`[key]` of a `string | symbol`). Only `next` changed: the guard isn't "breaking through `Stream`" with the same
/// text on both sides, and the computed member isn't an export "not compared" - TypeScript gives it no member.
#[test]
fn a_type_guard_and_a_computed_member_are_not_changes_through_the_changed_class() {
    let Some(h) = library(module_path!()) else { return };
    h.write("src/key.ts", "export const key: string | symbol = typeof Symbol === 'function' ? Symbol('key') : '@@key';\n");
    let src = h.read("src/index.ts").replace("export class Stream<T> {\n", "import { key as Symbol_key } from './key';\nexport class Stream<T> {\n  protected closed = false;\n  [Symbol_key]() {\n    return this;\n  }\n");
    h.write("src/index.ts", &format!("{src}export function isStream(x: any): x is Stream<unknown> {{\n  return x instanceof Stream;\n}}\n"));
    git(&h.ws, &["add", "-A"]);
    git(&h.ws, &["commit", "-qm", "guard"]);
    required_next(&h);
    let v = h.json("impact --base HEAD --offline");
    let changes: Vec<(&str, &str)> = v["apiChanges"].as_object().unwrap().values().flat_map(|l| l.as_array().unwrap()).map(|c| (c["name"].as_str().unwrap(), c["verdict"].as_str().unwrap())).collect();
    assert_eq!(changes, [("Stream.next", "breaking")], "{v}");
    assert_eq!(v["typescript"]["ran"], true, "{v}");
    assert!(v["typescript"]["uncompared"].is_null() && !v.to_string().contains("Symbol_key"), "{v}");
}

/// TanStack's shape: a client class's generic method takes a wider type (`NoInfer<T>` → a `DistributiveNoInfer<T>` of
/// its own), which TypeScript can only compare by identity across the versions - a review. `hydrate(client, options)`
/// and `HydrateOptions` name the class without changing: never "breaking through `Client`" - at most a review.
#[test]
fn a_widening_seen_through_a_referencing_type_is_not_breaking() {
    let Some(h) = library(module_path!()) else { return };
    // (the class deep inside the options: `HydrateOptions` → `defaultOptions` → `queries` → `queryFn` → its context)
    h.write("src/client.ts", "export type Updater<T> = T | ((old: T | undefined) => T);\nexport class Client {\n  private cache = new Map<string, unknown>();\n  set<T>(key: string, updater: NoInfer<Updater<T>>): T | undefined {\n    this.cache.set(key, updater);\n    return undefined;\n  }\n}\nexport interface FnContext {\n  client: Client;\n  signal: AbortSignal;\n}\nexport type QueryFn = (context: FnContext) => unknown;\nexport interface QueryOptions {\n  queryFn?: QueryFn;\n  retry?: number;\n}\nexport interface HydrateOptions {\n  defaultOptions?: { queries?: QueryOptions };\n}\nexport function hydrate(state: unknown, options?: HydrateOptions): void {\n  void state;\n  void options;\n}\n");
    h.write("src/index.ts", &format!("{}export * from './client';\n", h.read("src/index.ts")));
    git(&h.ws, &["add", "-A"]);
    git(&h.ws, &["commit", "-qm", "client"]);
    h.write("src/client.ts", &h.read("src/client.ts").replace("export class Client", "export type DistributiveNoInfer<T> = T extends unknown ? NoInfer<T> : never;\nexport class Client").replace("NoInfer<Updater<T>>", "DistributiveNoInfer<Updater<T>>"));
    let v = h.json("impact --base HEAD --offline");
    let changes: Vec<(&str, &str)> = v["apiChanges"].as_object().unwrap().values().flat_map(|l| l.as_array().unwrap()).map(|c| (c["name"].as_str().unwrap(), c["verdict"].as_str().unwrap())).collect();
    assert_eq!(v["typescript"]["ran"], true, "{v}");
    assert!(changes.iter().any(|(n, _)| n.starts_with("Client")), "{v}");
    assert!(!changes.iter().any(|(_, verdict)| *verdict == "breaking"), "{v}");
    // (`Client.set` is equivalent: what names `Client` didn't change)
    assert!(!changes.iter().any(|(n, _)| *n == "hydrate" || *n == "HydrateOptions"), "{v}");
}

/// A plain clone of an unscoped package (`rxjs`): named by its package, not the default scope's id
/// (`my-scope/rxjs`), and with no other package in the repository, said so - not "0 components use it"
#[test]
fn a_cloned_package_is_named_by_its_package() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "streamlib", "version": "1.0.0", "main": "index.ts" }).to_string());
    h.write("index.ts", "export function first(n: number): number {\n  return n;\n}\n");
    git(&h.ws, &["init", "-q"]);
    git(&h.ws, &["add", "-A"]);
    git(&h.ws, &["commit", "-qm", "init"]);
    h.write("index.ts", "export function first(n: number, m: number): number {\n  return n + m;\n}\n");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline"));
    assert!(out.lines().next().unwrap().trim_end().ends_with("· streamlib") || out.contains("impact · streamlib "), "{out}");
    assert!(out.contains("0 packages use it") && out.contains("no other package in this repository") && !out.contains("my-scope/"), "{out}");
}

/// A consumer on TypeScript 7 (the native compiler: its package has no compiler API - "Cannot read properties of
/// undefined (reading 'ES2022')"): the workspace's TypeScript judges it, and the break is found
#[test]
fn a_consumer_on_native_typescript_is_judged_with_the_workspaces() {
    let Some(h) = library(module_path!()) else { return };
    required_next(&h);
    let native = h.root.join("app/node_modules/typescript");
    write(&native.join("package.json"), &json!({ "name": "typescript", "version": "7.0.0", "main": "lib/version.cjs" }).to_string());
    write(&native.join("lib/version.cjs"), "module.exports = { version: '7.0.0' };\n");
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert_eq!(c["typescript"]["ran"], true, "{c}");
    assert!(c["typescript"]["version"].as_str().unwrap().starts_with("5."), "{c}");
    assert_eq!(findings(c), [("src/empty.ts".to_string(), 4, "breaks".to_string())], "{c}");
}
