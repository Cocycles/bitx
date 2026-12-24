//! `bitx tag` in a manifest-mode workspace (no .bitmap; packages from package.json workspaces / Cargo): the
//! versions are the manifests'. A package's first tag continues its manifest version (its API compared with the
//! release's git tag), every tag is written back into package.json / Cargo.toml, and the ranges other packages
//! of the workspace have on it follow.

use crate::common;

use common::Helper;
use serde_json::{json, Value};
use std::process::Command;

fn git(h: &Helper, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap() + "\n"
}

/// `a` 1.4.2 (exports `PaymentError` and `retry`), `b` 2.0.0 depending on `a` by `^1.4.2`, `c` 2.0.0 by
/// `workspace:*`; committed, with `a`'s 1.4.2 release tagged `a@1.4.2` when `release_tag`
fn npm_workspace(release_tag: bool) -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &pretty(&json!({ "name": "root", "private": true, "workspaces": ["packages/*"] })));
    h.write("packages/a/package.json", &pretty(&json!({ "name": "a", "version": "1.4.2", "description": "keeps its formatting", "main": "index.ts" })));
    h.write("packages/a/index.ts", "export interface PaymentError { code: string }\nexport function retry(id: string): boolean { return id.length > 0; }\n");
    h.write("packages/b/package.json", &pretty(&json!({ "name": "b", "version": "2.0.0", "main": "index.ts", "dependencies": { "a": "^1.4.2" } })));
    h.write("packages/b/index.ts", "import { retry } from 'a';\nexport const b = () => retry('b');\n");
    h.write("packages/c/package.json", &pretty(&json!({ "name": "c", "version": "2.0.0", "main": "index.ts", "dependencies": { "a": "workspace:*" } })));
    h.write("packages/c/index.ts", "import type { PaymentError } from 'a';\nexport const c = (e: PaymentError) => e.code;\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    if release_tag {
        git(&h, &["tag", "a@1.4.2"]);
    }
    h
}

fn pj(h: &Helper, dir: &str) -> Value {
    serde_json::from_str(&h.read(&format!("{dir}/package.json"))).unwrap()
}

fn lock_version(h: &Helper, dir: &str) -> String {
    let lock = h.read("bit.lock");
    let v: Value = serde_json::from_str(&lock[lock.find('{').unwrap()..]).unwrap();
    v["components"][dir]["version"].as_str().unwrap_or_default().to_string()
}

#[test]
fn a_first_tag_continues_the_package_json_version_and_bumps_by_the_api_since_the_release() {
    let h = npm_workspace(true);
    // a breaking change since 1.4.2: PaymentError removed
    h.write("packages/a/index.ts", "export function retry(id: string, attempts = 3): boolean { return id.length > 0 && attempts > 0; }\n");
    let out = h.bit("tag -m retry");
    assert!(out.contains("1.4.2 → 2.0.0"), "{out}");
    assert_eq!(pj(&h, "packages/a")["version"], "2.0.0");
    assert_eq!(lock_version(&h, "packages/a"), "2.0.0");
    // the range that 2.0.0 leaves follows it; workspace:* follows on its own
    assert_eq!(pj(&h, "packages/b")["dependencies"]["a"], "^2.0.0");
    assert_eq!(pj(&h, "packages/c")["dependencies"]["a"], "workspace:*");
    // the dependents' own versions continue theirs too
    assert_eq!(pj(&h, "packages/b")["version"], "2.0.1");
    assert_eq!(lock_version(&h, "packages/b"), "2.0.1");
    // only the version changed: the file is as it was written otherwise
    let a = h.read("packages/a/package.json");
    assert_eq!(a, pretty(&json!({ "name": "a", "version": "2.0.0", "description": "keeps its formatting", "main": "index.ts" })));
    assert!(out.contains("versions written to"), "{out}");
}

/// `api_bump` off (`bitx config set api_bump false`): a tag with no release type asked for is a patch, as in the
/// classic CLI, even for a breaking change; an explicit release type still wins
#[test]
fn with_api_bump_off_a_tag_without_a_release_type_is_a_patch() {
    let h = npm_workspace(true);
    h.bit("config set api_bump false");
    h.write("packages/a/index.ts", "export function retry(id: string, attempts = 3): boolean { return id.length > 0 && attempts > 0; }\n");
    let out = h.bit("tag -m retry");
    assert!(out.contains("1.4.2 → 1.4.3"), "{out}");
    assert_eq!(pj(&h, "packages/a")["version"], "1.4.3");
    h.write("packages/a/index.ts", "export function retry(id: string): boolean { return id.length > 0; }\n");
    let out = h.bit("tag -m retry --major");
    assert!(out.contains("1.4.3 → 2.0.0"), "{out}");
}

#[test]
fn the_next_tag_bumps_from_the_last_one_and_writes_it_too() {
    let h = npm_workspace(true);
    h.write("packages/a/index.ts", "export function retry(id: string): boolean { return id.length > 0; }\n");
    h.bit("tag -m first");
    assert_eq!(pj(&h, "packages/a")["version"], "2.0.0");
    // a feature: an export added
    h.write("packages/a/index.ts", "export function retry(id: string): boolean { return id.length > 0; }\nexport const MAX = 3;\n");
    let out = h.bit("tag -m feature");
    assert!(out.contains("2.0.0 → 2.1.0"), "{out}");
    assert_eq!(pj(&h, "packages/a")["version"], "2.1.0");
    assert_eq!(lock_version(&h, "packages/a"), "2.1.0");
    // ^2.0.0 still takes 2.1.0: left as it is
    assert_eq!(pj(&h, "packages/b")["dependencies"]["a"], "^2.0.0");
}

#[test]
fn without_a_release_tag_the_first_tag_is_a_patch_and_says_why() {
    let h = npm_workspace(false);
    h.write("packages/a/index.ts", "export function retry(id: string): boolean { return id.length > 0; }\n");
    let out = h.bit("tag -m retry");
    assert!(out.contains("1.4.2 → 1.4.3"), "{out}");
    assert!(out.contains("no release to compare the API with"), "{out}");
    assert_eq!(pj(&h, "packages/a")["version"], "1.4.3");
    // ^1.4.2 takes 1.4.3
    assert_eq!(pj(&h, "packages/b")["dependencies"]["a"], "^1.4.2");
}

#[test]
fn an_explicit_release_type_wins_and_is_written() {
    let h = npm_workspace(false);
    h.write("packages/a/index.ts", "export function retry(id: string): boolean { return id.length > 0; }\n");
    let out = h.bit("tag a --major -m retry");
    assert!(out.contains("1.4.2 → 2.0.0"), "{out}");
    assert!(!out.contains("no release to compare"), "a release type was given: {out}");
    assert_eq!(pj(&h, "packages/a")["version"], "2.0.0");
    assert_eq!(pj(&h, "packages/b")["dependencies"]["a"], "^2.0.0");
}

#[test]
fn a_package_without_a_version_stays_without_one() {
    let h = npm_workspace(true);
    h.write("packages/app/package.json", &pretty(&json!({ "name": "app", "private": true, "main": "index.ts", "dependencies": { "a": "workspace:*" } })));
    h.write("packages/app/index.ts", "export const app = 1;\n");
    h.bit("tag -m app");
    assert!(pj(&h, "packages/app").get("version").is_none(), "{}", h.read("packages/app/package.json"));
    assert_eq!(lock_version(&h, "packages/app"), "0.0.1");
}

#[test]
fn a_snap_leaves_the_manifests_alone() {
    let h = npm_workspace(true);
    h.write("packages/a/index.ts", "export function retry(id: string): boolean { return id.length > 0; }\n");
    h.bit("snap -m wip");
    assert_eq!(pj(&h, "packages/a")["version"], "1.4.2");
    assert_eq!(pj(&h, "packages/b")["dependencies"]["a"], "^1.4.2");
}

#[test]
fn cargo_crates_get_their_versions_and_the_requirements_on_them_follow() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write("crates/x/Cargo.toml", "[package]\nname = \"x\"\nversion = \"0.3.1\" # the release\nedition = \"2021\"\n");
    h.write("crates/x/src/lib.rs", "pub fn parse(s: &str) -> usize { s.len() }\npub fn old() {}\n");
    h.write("crates/y/Cargo.toml", "[package]\nname = \"y\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nx = { path = \"../x\", version = \"0.3\" }\n");
    h.write("crates/y/src/lib.rs", "pub fn y() -> usize { x::parse(\"y\") }\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    git(&h, &["tag", "x-v0.3.1"]);
    // breaking below 1.0: a minor
    h.write("crates/x/src/lib.rs", "pub fn parse(s: &str) -> usize { s.len() }\n");
    let out = h.bit("tag -m parse");
    assert!(out.contains("0.3.1 → 0.4.0"), "{out}");
    let x = h.read("crates/x/Cargo.toml");
    assert!(x.contains("version = \"0.4.0\" # the release"), "{x}");
    let y = h.read("crates/y/Cargo.toml");
    assert!(y.contains("x = { path = \"../x\", version = \"0.4\" }"), "{y}");
    assert!(y.contains("version = \"1.0.1\""), "{y}");
    assert_eq!(lock_version(&h, "crates/x"), "0.4.0");
}

/// `a` 2.3.1 tagged and exported to the remote `acme` from one clone; a second clone of the repo as it was before
/// (its bit.lock doesn't track `a`, and no git tag marks the release: what a CI runner checks out when the version
/// commit never landed) with `a`'s API changed to `api`. Returns the first clone (it owns the case's directory), the
/// second, and the second's tag output.
fn tag_after_a_release_elsewhere(api: &str) -> (Helper, Helper, String) {
    let h = Helper::with_remote("acme");
    h.remove(".bitmap");
    let files = |w: &Helper, version: &str, src: &str| {
        w.write("package.json", &pretty(&json!({ "name": "root", "private": true, "workspaces": ["packages/*"] })));
        w.write("packages/a/package.json", &pretty(&json!({ "name": "@acme/a", "version": version, "main": "index.ts" })));
        w.write("packages/a/index.ts", src);
    };
    let v1 = "export function oven(t: number): number { return t; }\nexport const other = 1;\n";
    files(&h, "2.3.1", v1);
    git(&h, &["init", "-q"]);
    let out = h.bit("tag -m first");
    assert!(out.contains("2.3.1 → 2.3.2"), "{out}");
    h.bit("export");
    let ci = h.another_workspace("ci", "acme");
    ci.remove(".bitmap");
    files(&ci, "2.3.1", api);
    git(&ci, &["init", "-q"]);
    let out = ci.bit("tag -m change");
    (h, ci, out)
}

#[test]
fn without_a_git_tag_the_api_is_compared_with_the_version_released_to_the_scope() {
    // a feature: an optional parameter added
    let (_h, ci, out) = tag_after_a_release_elsewhere("export function oven(t: number, fan?: boolean): number { return fan ? t : t; }\nexport const other = 1;\n");
    assert!(out.contains("2.3.2 → 2.4.0"), "{out}");
    assert!(!out.contains("no release to compare"), "{out}");
    assert_eq!(pj(&ci, "packages/a")["version"], "2.4.0");
    assert_eq!(lock_version(&ci, "packages/a"), "2.4.0");
    // the release's history continues: 2.4.0's parent is the scope's 2.3.2
    let log = ci.bit("log acme/a");
    assert!(log.contains("2.3.2") && log.contains("2.4.0"), "{log}");
}

#[test]
fn without_a_git_tag_a_removed_export_since_the_scopes_release_is_a_major() {
    let (_h, ci, out) = tag_after_a_release_elsewhere("export function oven(t: number): number { return t; }\n");
    assert!(out.contains("2.3.2 → 3.0.0"), "{out}");
    assert_eq!(pj(&ci, "packages/a")["version"], "3.0.0");
}

/// The dependency-resolver `packageName` the component's version `version` records in the scope.
fn recorded_package_name(h: &Helper, id: &str, version: &str) -> String {
    let hash = h.json(&format!("cat-component {id}"))["versions"][version].as_str().unwrap_or_else(|| panic!("no {id}@{version}")).to_string();
    let v: Value = serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap();
    let dr = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.dependencies/dependency-resolver").cloned().unwrap();
    dr["data"]["packageName"].as_str().unwrap_or_default().to_string()
}

/// Default scope `acme.pizza`: `oven` named `@pizza/oven` (an owner-less package name, kept as the scope's
/// component `acme.pizza/oven`) and `menu` depending on it by `workspace:^`; committed.
fn pizza_workspace() -> Helper {
    let h = Helper::new_with_scope("acme.pizza");
    h.remove(".bitmap");
    h.write("package.json", &pretty(&json!({ "name": "root", "private": true, "workspaces": ["packages/*"] })));
    h.write("packages/oven/package.json", &pretty(&json!({ "name": "@pizza/oven", "version": "1.0.0", "main": "index.ts" })));
    h.write("packages/oven/index.ts", "export const bake = (s: string) => `baked ${s}`;\n");
    h.write("packages/menu/package.json", &pretty(&json!({ "name": "@pizza/menu", "version": "1.0.0", "main": "index.ts", "dependencies": { "@pizza/oven": "workspace:^" } })));
    h.write("packages/menu/index.ts", "import { bake } from '@pizza/oven';\nexport const menu = () => bake('margherita');\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h
}

/// Renames the workspace's packages from `@pizza/<name>` to `@acme/pizza.<name>` (Bit Cloud's names for the same
/// components), in the package.json files and the import.
fn rename_to_owned_names(h: &Helper) {
    for f in ["packages/oven/package.json", "packages/menu/package.json", "packages/menu/index.ts"] {
        let renamed = h.read(f).replace("@pizza/", "@acme/pizza.");
        h.write(f, &renamed);
    }
}

#[test]
fn a_renamed_package_records_its_new_name_and_installs_under_it() {
    let h = pizza_workspace();
    h.bit("tag -m first");
    assert_eq!(recorded_package_name(&h, "acme.pizza/oven", "1.0.1"), "@pizza/oven");
    // renamed and released again: the next version records the new name (legacy computes it on every snap), never
    // the one before it
    rename_to_owned_names(&h);
    h.bit("tag -m renamed");
    let oven = pj(&h, "packages/oven")["version"].as_str().unwrap().to_string();
    assert_eq!(recorded_package_name(&h, "acme.pizza/oven", &oven), "@acme/pizza.oven");
    // installed under it, and what depends on it finds it in the workspace (not in the registry)
    h.bit("install");
    assert!(h.path("node_modules/@acme/pizza.oven/index.ts").exists(), "not linked under its new name");
    assert!(!h.path("node_modules/@pizza/oven").exists(), "still linked under its old name");
}

#[test]
fn a_renamed_package_installs_under_its_new_name_before_it_is_tagged_again() {
    let h = pizza_workspace();
    h.bit("tag -m first");
    rename_to_owned_names(&h);
    h.bit("install");
    assert!(h.path("node_modules/@acme/pizza.oven/index.ts").exists(), "not linked under its new name");
    assert!(!h.path("node_modules/@pizza").exists(), "still linked under its old name");
}

#[test]
fn an_unchanged_subpath_export_is_no_api_change_against_the_released_version() {
    let h = npm_workspace(false);
    h.write("packages/m/package.json", &pretty(&json!({ "name": "m", "version": "1.0.0", "main": "src/index.ts", "exports": { ".": "./src/index.ts", "./menu": "./src/menu.ts" } })));
    h.write("packages/m/src/index.ts", "export const pizza = () => 'margherita';\n");
    h.write("packages/m/src/menu.ts", "export function menu(): string[] { return ['margherita']; }\n");
    h.bit("tag m -m first");
    assert_eq!(pj(&h, "packages/m")["version"], "1.0.1");
    // a body change only, twice: patches - the `./menu` entry point was there in the released version too
    for (body, next) in [("'marinara'", "1.0.2"), ("'diavola'", "1.0.3")] {
        h.write("packages/m/src/index.ts", &format!("export const pizza = () => {body};\n"));
        let out = h.bit("tag m -m body");
        assert!(!out.contains("entry point added"), "{out}");
        assert_eq!(pj(&h, "packages/m")["version"], next, "{out}");
    }
}

/// A single package at the repository's root, its source in `source/` and its `types` (and `exports`) naming its own
/// build's declarations in `distribution/` (gitignored: built in the working tree, absent from the release's tag),
/// released as `v1.0.0`; then a change to a body only, committed. With `typescript`, TypeScript linked in.
fn built_declarations_package(typescript: Option<&std::path::Path>) -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &pretty(&json!({ "name": "fetchy", "version": "1.0.0", "type": "module", "exports": { "types": "./distribution/index.d.ts", "default": "./distribution/index.js" }, "main": "./distribution/index.js", "types": "./distribution/index.d.ts" })));
    h.write("tsconfig.json", &pretty(&json!({ "compilerOptions": { "strict": true, "declaration": true, "module": "nodenext", "outDir": "distribution", "rootDir": "source" }, "include": ["source"] })));
    h.write(".gitignore", "node_modules\ndistribution\n.bit/\n");
    // a class with a private field deep inside the options (compared by identity across two versions): the hooks
    h.write("source/errors.ts", "export class HTTPError extends Error {\n\t#status = 0;\n\tget status(): number {\n\t\treturn this.#status;\n\t}\n}\n");
    h.write("source/types/hooks.ts", "import type {HTTPError} from '../errors.js';\n\nexport type BeforeErrorHook = (error: HTTPError) => HTTPError | Promise<HTTPError>;\nexport type Hooks = {\n\tbeforeError?: BeforeErrorHook[];\n};\n");
    h.write("source/types/options.ts", "import type {Hooks} from './hooks.js';\n\nexport type Options = {\n\tretries?: number;\n\thooks?: Hooks;\n};\n");
    let index = |input: &str| format!("import type {{Options}} from './types/options.js';\n\nexport type {{Options}} from './types/options.js';\nexport type {{Hooks, BeforeErrorHook}} from './types/hooks.js';\nexport {{HTTPError}} from './errors.js';\n\nconst create = (defaults?: Options) => (input: string, options?: Options) => ({{input: {input}, options: {{...defaults, ...options}}}});\n\nconst fetchy = create();\n\nexport default fetchy;\n");
    h.write("source/index.ts", &index("input"));
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    git(&h, &["tag", "v1.0.0"]);
    // what tsc emits for it (the inferred types written out, the hooks named by their declarations' path)
    h.write("distribution/errors.d.ts", "export declare class HTTPError extends Error {\n    #private;\n    get status(): number;\n}\n");
    h.write("distribution/types/hooks.d.ts", "import type { HTTPError } from '../errors.js';\nexport type BeforeErrorHook = (error: HTTPError) => HTTPError | Promise<HTTPError>;\nexport type Hooks = {\n    beforeError?: BeforeErrorHook[];\n};\n");
    h.write("distribution/types/options.d.ts", "import type { Hooks } from './hooks.js';\nexport type Options = {\n    retries?: number;\n    hooks?: Hooks;\n};\n");
    h.write("distribution/index.d.ts", "import type { Options } from './types/options.js';\nexport type { Options } from './types/options.js';\nexport type { Hooks, BeforeErrorHook } from './types/hooks.js';\nexport { HTTPError } from './errors.js';\ndeclare const fetchy: (input: string, options?: Options) => {\n    input: string;\n    options: {\n        retries?: number;\n        hooks?: import(\"./types/hooks.js\").Hooks;\n    };\n};\nexport default fetchy;\n");
    if let Some(ts) = typescript {
        std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
        common::symlink(ts, h.ws.join("node_modules").join("typescript")).unwrap();
    }
    h.write("source/index.ts", &index("input.trim()"));
    git(&h, &["commit", "-qam", "trim the input"]);
    h
}

/// Its API unchanged since the release: both versions read from the source (not the working tree's built
/// declarations against the tag's source) - a patch, not "type now written out" (a minor)
#[test]
fn a_package_whose_types_name_its_build_is_compared_source_to_source() {
    let h = built_declarations_package(None);
    let out = h.bit("tag -m trim");
    assert!(out.contains("1.0.0 → 1.0.1"), "{out}");
    assert_eq!(pj(&h, ".")["version"], "1.0.1");
}

/// The same with TypeScript judging: the class inside the options' hooks is compared by identity across the two
/// versions - not "`options`: Options | undefined no longer accepted (now Options | undefined)", a major
#[test]
fn an_unchanged_type_naming_a_class_deep_inside_is_no_break() {
    let Some(ts) = common::typescript_package() else {
        common::skipped_without_typescript(module_path!());
        return;
    };
    let h = built_declarations_package(Some(&ts));
    let diff = h.bit("api --diff --base v1.0.0");
    assert!(diff.contains("no api changes"), "{diff}");
    let out = h.bit("tag -m trim");
    assert!(out.contains("1.0.0 → 1.0.1"), "{out}");
    assert_eq!(pj(&h, ".")["version"], "1.0.1");
}
