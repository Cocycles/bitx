//! `bitx api --diff` and `bitx status` with the workspace's TypeScript: the type changes syntax leaves to review are
//! judged the same way by both, and an export whose type is left to inference is compared through the type
//! TypeScript infers for it.

use crate::common;

use common::Helper;
use std::path::PathBuf;

/// A TypeScript package to link into a case's workspace: the one Bit's runtime installs (under `~/.bitx/runtime`).
/// None when there's none - the case is skipped, not failed.
fn typescript() -> Option<PathBuf> {
    common::typescript_package()
}

/// A workspace with TypeScript linked into its node_modules and `comps/card` tagged with `src`.
fn workspace(src: &str) -> Option<Helper> {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return None;
    };
    let h = Helper::new();
    std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
    h.write("comps/card/index.ts", src);
    h.bit("add comps/card");
    h.bit("tag -m first");
    Some(h)
}

/// An optional prop added to an intersection props type: syntax leaves it to review, TypeScript finds the type
/// equivalent - `api --diff` says compatible, and `status` shows the same verdict, not "api review".
#[test]
fn an_added_optional_prop_is_compatible_in_api_diff_and_status() {
    let Some(h) = workspace(
        "type Base = { id: string };\nexport type CardProps = Base & { title?: string };\nexport function Card({ id, title }: CardProps) { return `${id}${title}`; }\n",
    ) else {
        return;
    };
    h.write(
        "comps/card/index.ts",
        "type Base = { id: string };\nexport type CardProps = Base & { title?: string; onStart?: () => void };\nexport function Card({ id, title, onStart }: CardProps) { onStart?.(); return `${id}${title}`; }\n",
    );
    // syntax alone can't tell: it leaves the props type to review
    let syntax = h.bit("api --diff --syntax");
    assert!(syntax.contains("review"), "{syntax}");
    let diff = h.bit("api --diff");
    assert!(diff.contains("judged by the workspace's TypeScript") || diff.contains("checked by the workspace's TypeScript"), "{diff}");
    assert!(diff.contains("compatible · patch"), "{diff}");
    assert!(!diff.contains("review ·") && !diff.contains("breaking"), "{diff}");
    // status shows syntax's verdict and judges it in the background; then api --diff's verdict, from the cache
    h.judge_status_api();
    let status = h.bit("status");
    assert!(status.contains("card"), "{status}");
    assert!(!status.contains("api review") && !status.contains("breaking"), "status gives api --diff's verdict: {status}");
    // a second run reads the cached verdict: the same answer
    let again = h.bit("status");
    assert!(!again.contains("api review") && !again.contains("breaking"), "{again}");
}

/// A type change TypeScript finds incompatible is breaking in both.
#[test]
fn an_incompatible_type_change_is_breaking_in_api_diff_and_status() {
    let Some(h) = workspace("type Base = { id: string };\nexport type CardProps = Base & { title?: string };\nexport function Card(p: CardProps): string { return p.id; }\n") else {
        return;
    };
    h.write("comps/card/index.ts", "type Base = { id: string };\nexport type CardProps = Base & { title: number };\nexport function Card(p: CardProps): string { return p.id; }\n");
    let syntax = h.bit("api --diff --syntax");
    assert!(syntax.contains("review"), "{syntax}");
    let diff = h.bit("api --diff");
    assert!(diff.contains("breaking · major"), "{diff}");
    h.judge_status_api();
    let status = h.bit("status");
    assert!(status.contains("⚠ breaking"), "{status}");
}

/// Inferred return types (a function's, a class method's) that change incompatibly are caught, with the types
/// TypeScript inferred - and one with `any` in it is left to review rather than not compared.
#[test]
fn an_inferred_return_type_changing_incompatibly_is_caught() {
    let Some(h) = workspace(
        "export class Registry {\n  private tabs: string[] = [];\n  registerTab(name: string) { this.tabs.push(name); return this.tabs.length; }\n}\nexport function getRoute(id: string) { return `/r/${id}`; }\nexport function wrap(x: any) { return { x, n: 1 }; }\n",
    ) else {
        return;
    };
    h.write(
        "comps/card/index.ts",
        "export class Registry {\n  private tabs: string[] = [];\n  registerTab(name: string) { this.tabs.push(name); return this.tabs; }\n}\nexport function getRoute(id: string) { return { path: id }; }\nexport function wrap(x: any) { return { x, n: true }; }\n",
    );
    let diff = h.bit("api --diff");
    assert!(diff.contains("getRoute") && diff.contains("Registry.registerTab"), "{diff}");
    assert!(diff.contains("inferred type: the new type doesn't fit where the old one was used"), "{diff}");
    assert!(diff.contains("breaking · major"), "{diff}");
    // `wrap`'s inferred type has `any` in it: it changed, so it's reported to review - not "not compared"
    assert!(diff.contains("wrap"), "{diff}");
    assert!(!diff.contains("not compared"), "{diff}");
    let v = h.json("api --diff");
    let text = v.to_string();
    assert!(text.contains("with `any` in it"), "{text}");
}

/// A class whose members move into a mixin it now extends (`extends Focusable(Base)`): syntax can read Base but not
/// what the mixin adds, so a member that moved there is left to review - and TypeScript, looking it up on the class's
/// type, finds it inherited: not removed. A member really gone is breaking by TypeScript's lookup too.
#[test]
fn a_member_moved_into_a_mixin_is_found_by_typescript() {
    let Some(h) = workspace("export class Input {\n  value = '';\n  focus(): void {}\n  blur(): void {}\n}\n") else {
        return;
    };
    h.write(
        "comps/card/mixins.ts",
        "type Ctor<T = {}> = new (...args: any[]) => T;\nexport function Focusable<B extends Ctor>(base: B) {\n  return class extends base {\n    focus(): void {}\n  };\n}\nexport class Base {\n  value = '';\n}\n",
    );
    h.write("comps/card/index.ts", "import { Focusable, Base } from './mixins';\nexport class Input extends Focusable(Base) {}\n");
    let syntax = h.bit("api --diff --syntax");
    assert!(syntax.contains("Input.focus") && syntax.contains("may come from it"), "{syntax}");
    assert!(!syntax.contains("Input.value"), "Base's members are read: {syntax}");
    let diff = h.json("api --diff");
    let text = diff.to_string();
    assert!(text.contains("still there, the same type: inherited or re-exported (TypeScript)"), "{text}");
    assert!(text.contains("not on `Input`, own or inherited (TypeScript)"), "blur is gone: {text}");
    let focus = text.split("Input.focus").nth(1).unwrap_or_default();
    assert!(focus.contains("compatible") && !focus.split("Input.blur").next().unwrap_or_default().contains("breaking"), "{text}");
}

/// The members a class moves into an `abstract class Base` in another file of the component are its own still:
/// nothing removed, by syntax alone.
#[test]
fn members_moved_into_a_base_class_in_another_file_are_not_removed() {
    let Some(h) = workspace("export class Toast {\n  message: string = '';\n  show(ms?: number): void {}\n  hide(): void {}\n}\n") else {
        return;
    };
    h.write("comps/card/base.ts", "export abstract class Overlay {\n  show(ms?: number): void {}\n  hide(): void {}\n}\n");
    h.write("comps/card/index.ts", "import { Overlay } from './base';\nexport class Toast extends Overlay {\n  message: string = '';\n}\n");
    let syntax = h.bit("api --diff --syntax");
    assert!(!syntax.contains("breaking") && !syntax.contains("removed"), "{syntax}");
    assert!(syntax.contains("now extends Overlay"), "{syntax}");
}

/// An export moved into a sibling package the component now re-exports (`export * from '@scope/core'`): syntax reads
/// the installed package's types and leaves it to review, TypeScript finds the same type exported - compatible; one
/// the sibling doesn't export stays a removal.
#[test]
fn an_export_moved_into_a_reexported_sibling_package_is_still_exported() {
    let Some(h) = workspace("export function tooltip(el: string): void {}\nexport function popover(el: string): void {}\n") else {
        return;
    };
    h.write("node_modules/@scope/core/package.json", r#"{ "name": "@scope/core", "types": "index.d.ts", "main": "index.js" }"#);
    h.write("node_modules/@scope/core/index.d.ts", "export declare function tooltip(el: string): void;\n");
    h.write("node_modules/@scope/core/index.js", "exports.tooltip = function () {};\n");
    h.write("comps/card/index.ts", "export * from '@scope/core';\n");
    let syntax = h.json("api --diff --syntax").to_string();
    assert!(syntax.contains("now re-exported from `@scope/core`"), "{syntax}");
    let diff = h.json("api --diff").to_string();
    assert!(diff.contains("still there, the same type: inherited or re-exported (TypeScript)"), "{diff}");
    assert!(diff.contains("popover") && diff.contains("export removed"), "{diff}");
}

/// What TypeScript judges as not breaking: an inferred type whose union reads in another order (the same type), a
/// constant list that only got wider (code reading it still compiles), and a class turned function (its class
/// members gone: review). A narrowed list fits where the old one was read: a feature. An interface method whose
/// options gained a required field breaks code calling it (nothing says only consumers implement it).
#[test]
fn typescript_judges_reordered_unions_widened_constants_and_implemented_methods() {
    let Some(h) = workspace(
        "export const SIZES = ['s', 'm'] as Array<'s' | 'm'>;\nexport const LEVELS = ['a', 'b'] as Array<'a' | 'b'>;\nexport class Paths<T> { set(paths: Array<keyof T | '*'>) { return paths; } }\nexport interface Plugin { onInit?(options: { config: string }): void }\nexport class Group { state = {}; componentDidMount(): void {} }\n",
    ) else {
        return;
    };
    h.write(
        "comps/card/index.ts",
        "export const SIZES = ['s', 'm', 'l'] as Array<'s' | 'm' | 'l'>;\nexport const LEVELS = ['a'] as Array<'a'>;\nexport class Paths<T> { set(paths: Array<'*' | keyof T>) { return paths; } }\nexport interface Plugin { onInit?(options: { config: string; hooks: number }): void | false }\nexport function Group(props: { title?: string }) { return props.title; }\n",
    );
    let v = h.json("api --diff");
    let changes: Vec<serde_json::Value> = v.as_array().into_iter().flatten().flat_map(|c| c["changes"].as_array().cloned().unwrap_or_default()).collect();
    let verdict = |n: &str| changes.iter().filter(|c| c["name"] == n).map(|c| c["verdict"].as_str().unwrap_or_default().to_string()).max_by_key(|v| ["compatible", "feature", "review", "breaking"].iter().position(|x| x == v)).unwrap_or_else(|| "absent".into());
    let text = v.to_string();
    assert_eq!(verdict("SIZES"), "review", "{text}");
    assert_eq!(verdict("LEVELS"), "feature", "{text}");
    assert!(verdict("Paths.set") != "breaking", "{text}");
    // (nothing says who implements `Plugin`: code calling `onInit` without `hooks` no longer compiles - each method
    // parameter is compared on its own, TypeScript's method bivariance let it through)
    assert_eq!(verdict("Plugin.onInit"), "breaking", "{text}");
    assert_eq!(verdict("Group.componentDidMount"), "review", "{text}");
    assert_eq!(verdict("Group.state"), "review", "{text}");
}

/// Who implements an interface, judged by TypeScript: for one consumers hand in (a plugin registered through an
/// options type), what a hook receives changing is compatible and what it must return narrowing is breaking; an
/// event map's member that only got wider - a `void` alternative dropped, more values in a field - is a feature (code
/// creating it still compiles); and an `@internal` export's change is listed as internal, never breaking.
#[test]
fn typescript_judges_implementers_widened_outputs_and_internal_api() {
    let Some(h) = workspace(
        "export type InitArgs = { config: string };\nexport interface Plugin { onInit?: (args: InitArgs) => void; describe: () => string | number }\nexport interface ClientSettings { plugins?: Plugin[] }\nexport function createClient(settings: ClientSettings): void {}\nexport interface ViewEvents { zoom: void | { original?: 'touch' | 'wheel' } }\nexport class View { on<T extends keyof ViewEvents>(type: T, listener: (e: ViewEvents[T]) => void): void {} }\n/** @internal */\nexport function helper(a: string): void {}\n",
    ) else {
        return;
    };
    h.write(
        "comps/card/index.ts",
        "export type InitArgs = { config: string; region: string };\nexport interface Plugin { onInit?: (args: InitArgs) => void; describe: () => string }\nexport interface ClientSettings { plugins?: Plugin[] }\nexport function createClient(settings: ClientSettings): void {}\nexport interface ViewEvents { zoom: { original?: 'touch' | 'wheel' | 'keyboard' } }\nexport class View { on<T extends keyof ViewEvents>(type: T, listener: (e: ViewEvents[T]) => void): void {} }\n/** @internal */\nexport function helper(a: string, b: number): void {}\n",
    );
    let v = h.json("api --diff");
    let changes: Vec<serde_json::Value> = v.as_array().into_iter().flatten().flat_map(|c| c["changes"].as_array().cloned().unwrap_or_default()).collect();
    let verdict = |n: &str| changes.iter().find(|c| c["name"] == n).map(|c| c["verdict"].as_str().unwrap_or_default().to_string()).unwrap_or_else(|| "absent".into());
    let text = v.to_string();
    assert_eq!(verdict("Plugin.describe"), "breaking", "{text}");
    assert!(text.contains("breaks code that implements `Plugin`"), "{text}");
    // (a member of a shape consumers create got wider: what they pass still compiles - a feature)
    assert_eq!(verdict("ViewEvents.zoom"), "feature", "{text}");
    assert_eq!(verdict("helper"), "internal", "{text}");
    assert!(changes.iter().all(|c| c["name"] != "Plugin.onInit" || c["verdict"] != "breaking"), "{text}");
}

/// A type parameter added with a default (trpc's `TRPCProcedureOptions<TContext extends object = Record<string,
/// unknown>>`): a member now typed by it, defaulting to the type it had, is the same type for code not naming it; an
/// alias of the changed type (`type Alias<T> = Client<T>`) is that type's change, listed once. A member typed by a
/// parameter the type already had - code passing it gets another type - isn't.
#[test]
fn a_member_typed_by_a_type_parameter_added_with_its_old_type_as_default_is_compatible() {
    let Some(h) = workspace(
        "export type Ctx = Record<string, unknown>;\nexport interface Options { context?: Ctx; signal?: string }\nexport interface Box<T = string> { value: number }\nexport interface Client<R> { router: R; options: Options }\nexport type Alias<R> = Client<R>;\n",
    ) else {
        return;
    };
    h.write(
        "comps/card/index.ts",
        "export type Ctx = Record<string, unknown>;\nexport interface Options<TContext extends object = Record<string, unknown>> { context?: TContext; signal?: string }\nexport interface Box<T = string> { value: T }\nexport interface Client<R, TContext extends object = Ctx> { router: R; options: Options<TContext> }\nexport type Alias<R> = Client<R>;\n",
    );
    let v = h.json("api --diff");
    let changes: Vec<serde_json::Value> = v.as_array().into_iter().flatten().flat_map(|c| c["changes"].as_array().cloned().unwrap_or_default()).collect();
    let verdict = |n: &str| changes.iter().find(|c| c["name"] == n).map(|c| c["verdict"].as_str().unwrap_or_default().to_string()).unwrap_or_else(|| "absent".into());
    let text = v.to_string();
    assert_eq!(verdict("Options"), "feature", "{text}");
    assert_eq!(verdict("Options.context"), "compatible", "{text}");
    assert_eq!(verdict("Client"), "feature", "{text}");
    assert!(verdict("Alias") == "absent" || verdict("Alias") == "compatible", "{text}");
    assert_ne!(verdict("Box.value"), "compatible", "{text}");
}
