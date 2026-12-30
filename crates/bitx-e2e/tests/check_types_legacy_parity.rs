//! `bitx check-types` type-checks as legacy's does (CheckTypesCmd: TypescriptMain's tsserver, TsserverClient's
//! geterr): with Bit's own TypeScript, whatever the workspace installs, and each file in the project of the
//! tsconfig.json on disk above it, else in tsserver's inferred project - never with an env's compile options.
//!
//! The expected diagnostics are legacy Bit 2.2.164's on the same tree (its check-types --json, with more than 50 files:
//! with fewer, 2.2.164 asks tsserver for diagnostics of files it never opened, and reports none).

use crate::common;

use common::*;

/// `check-types --unmodified --json` as (file, line, column, code), in order.
fn diagnostics(h: &Helper) -> Vec<(String, u64, u64, u64)> {
    let v = h.json("check-types --unmodified");
    v.as_array()
        .unwrap_or_else(|| panic!("not a list: {v}"))
        .iter()
        .map(|d| (d["file"].as_str().unwrap_or_default().to_string(), d["line"].as_u64().unwrap_or(0), d["column"].as_u64().unwrap_or(0), d["code"].as_u64().unwrap_or(0)))
        .collect()
}

/// A workspace with nothing installed (no typescript, no @teambit packages under node_modules): checked with Bit's
/// own TypeScript, as legacy's tsserver is, not a crash looking for node_modules/@teambit/bit.
#[test]
fn checks_a_workspace_with_no_teambit_packages_installed() {
    let h = Helper::new();
    h.write("comp1/comp1.ts", "export const one: number = 'one';\n");
    h.write("comp1/index.ts", "export { one } from './comp1';\n");
    h.bit("add comp1");
    assert!(!h.path("node_modules/@teambit").exists());
    let out = h.bit("check-types comp1");
    assert!(!out.contains("type checking failed") && !out.contains("ENOENT"), "{out}");
    assert!(out.contains("comp1/comp1.ts") && out.contains("TS2322"), "{out}");
}

/// The file every component below has: one case per TS code the core envs' compile options got wrong.
const CHECKED: &str = r#"import cjsOnly from './cjs-only';

export let untyped;

export function identity(value) {
  return value;
}

export function pick({ name }) {
  return name;
}

export const maybe: string = undefined;

export const out = cjsOnly('x');
"#;

/// Components on core envs (`teambit.react/react`, `teambit.envs/env`) with no tsconfig.json: legacy checks them in
/// tsserver's inferred project (no `strict`, no `esModuleInterop`), not with the env's tsconfig (the aspect env's
/// `strict: true`, both envs' `esModuleInterop: true`). So a default import of an `export =` module is TS1259, and
/// neither the implicit any's (TS7005, TS7006, TS7031) nor `undefined` into a `string` (TS2322) is an error - before
/// `install`, and after it with workspace config writing off.
///
/// With writing on (`init`'s default), legacy's install writes each core env's tsconfig over its components (the
/// react env's at the root, the env env's - the aspect env's options - in `env-comp/tsconfig.json`), and its tsserver
/// checks them with those (#245): no TS1259 (`esModuleInterop`), and the aspect env's `strict` reports TS2322 (its
/// `noImplicitAny: false` keeps the implicit any's quiet).
#[test]
fn core_env_components_are_checked_with_legacys_options() {
    let h = Helper::new();
    for c in ["react-comp", "env-comp"] {
        h.write(&format!("{c}/{c}.ts"), CHECKED);
        h.write(&format!("{c}/cjs-only.d.ts"), "declare function cjsOnly(input: string): string;\nexport = cjsOnly;\n");
        h.write(&format!("{c}/index.ts"), &format!("export * from './{c}';\n"));
    }
    h.bit("add react-comp env-comp");
    h.bit("env set react-comp teambit.react/react");
    h.bit("env set env-comp teambit.envs/env");
    let inferred = vec![("env-comp/env-comp.ts".to_string(), 1, 8, 1259), ("react-comp/react-comp.ts".to_string(), 1, 8, 1259)];
    assert_eq!(diagnostics(&h), inferred, "nothing installed");
    h.bit("install");
    assert!(h.path("node_modules/@teambit/bit").exists());
    assert_eq!(diagnostics(&h), vec![("env-comp/env-comp.ts".to_string(), 13, 14, 2322)], "after bitx install, writing on");
    let jsonc = h.read("workspace.jsonc");
    assert!(jsonc.contains("\"enableWorkspaceConfigWrite\": true"), "{jsonc}");
    h.write("workspace.jsonc", &jsonc.replace("\"enableWorkspaceConfigWrite\": true", "\"enableWorkspaceConfigWrite\": false"));
    assert_eq!(diagnostics(&h), inferred, "after bitx install, writing off");
}

/// A root tsconfig.json (strict, esModuleInterop) whose `include` lists one component's directory: that component's
/// files are checked with it, the other's as legacy's tsserver checks a file its nearest tsconfig.json doesn't
/// include - in the inferred project (no strict, no esModuleInterop), not with the root config.
#[test]
fn a_root_tsconfig_checks_only_the_files_it_includes() {
    let h = Helper::new();
    for c in ["covered", "outside"] {
        h.write(&format!("{c}/{c}.ts"), CHECKED);
        h.write(&format!("{c}/cjs-only.d.ts"), "declare function cjsOnly(input: string): string;\nexport = cjsOnly;\n");
        h.write(&format!("{c}/index.ts"), &format!("export * from './{c}';\n"));
    }
    h.bit("add covered outside");
    h.bit("env set covered teambit.react/react");
    h.bit("env set outside teambit.react/react");
    h.write("tsconfig.json", r#"{ "compilerOptions": { "strict": true, "esModuleInterop": true, "target": "es2019", "module": "commonjs" }, "include": ["covered"] }"#);
    let found = diagnostics(&h);
    let of = |c: &str| found.iter().filter(|d| d.0.starts_with(&format!("{c}/"))).map(|d| d.3).collect::<Vec<_>>();
    // outside the include: the inferred project's TS1259 only
    assert_eq!(of("outside"), vec![1259], "{found:?}");
    // inside: the root config's strict mode (implicit any's, undefined into a string), and esModuleInterop's default import
    let covered = of("covered");
    for code in [7006, 7031, 2322] {
        assert!(covered.contains(&code), "TS{code} in covered: {found:?}");
    }
    assert!(!covered.contains(&1259), "{found:?}");

    // a component the config doesn't name in `include` but in `files` is checked with it
    h.write("tsconfig.json", r#"{ "compilerOptions": { "strict": true, "esModuleInterop": true }, "include": ["covered"], "files": ["outside/outside.ts"] }"#);
    let found = diagnostics(&h);
    let outside: Vec<u64> = found.iter().filter(|d| d.0 == "outside/outside.ts").map(|d| d.3).collect();
    assert!(outside.contains(&7006) && !outside.contains(&1259), "{found:?}");
}

/// #245: with writing on, legacy's install writes the tsconfig each core env's `workspaceConfig()` names - the React
/// env's `tsconfig.cjs.json` (`module: CommonJS`), also for node and mdx (merged with the React env): an
/// `import x = require(…)` / `export =` module isn't TS1202/TS1203 (what the compile tsconfig's `es2020` reports), and a
/// default import of an `export =` module isn't TS1259 on node and mdx either. With writing off: the inferred project's
/// TS1259 on all three.
#[test]
fn core_env_components_get_their_env_writer_s_tsconfig() {
    let h = Helper::new();
    for (c, env) in [("react-comp", "teambit.react/react"), ("node-comp", "teambit.harmony/node"), ("mdx-comp", "teambit.mdx/mdx")] {
        h.write(&format!("{c}/cjs-only.d.ts"), "declare function cjsOnly(input: string): string;\nexport = cjsOnly;\n");
        h.write(&format!("{c}/legacy-cjs.ts"), "import cjs = require('./cjs-only');\nexport = cjs;\n");
        h.write(&format!("{c}/{c}.ts"), "import cjsOnly from './cjs-only';\nexport const out = cjsOnly('x');\n");
        h.write(&format!("{c}/index.ts"), &format!("export * from './{c}';\n"));
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} {env}"));
    }
    h.bit("install");
    let found = diagnostics(&h);
    assert!(found.is_empty(), "writing on: {found:?}");
    let jsonc = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &jsonc.replace("\"enableWorkspaceConfigWrite\": true", "\"enableWorkspaceConfigWrite\": false"));
    let found = diagnostics(&h);
    for c in ["react-comp", "node-comp", "mdx-comp"] {
        assert!(codes_in(&found, c).contains(&1259), "writing off, {c}: {found:?}");
    }
}

/// #245: an env component (on `teambit.envs/env`) default-importing a `module.exports` file, and a component on that
/// env, which the root tsconfig.json includes - the env's files aren't. Legacy's install also writes the env env's
/// tsconfig over the env component (writing on), so its tsserver reports no TS1259 there.
#[test]
fn an_env_component_outside_the_root_include_is_checked_with_its_core_env_s_options() {
    let h = Helper::new();
    h.write("my-env/my-env.bit-env.ts", "export class MyEnv {\n  name = 'my-env';\n}\nexport default new MyEnv();\n");
    h.write("my-env/config/eslintrc.js", "module.exports = { rules: {} };\n");
    h.write("my-env/index.ts", "import eslintConfig from './config/eslintrc';\nexport { MyEnv } from './my-env.bit-env';\nexport { eslintConfig };\n");
    h.write("widget/index.ts", "export const widget = (x: number) => x + 1;\n");
    h.bit("add my-env widget");
    h.bit("env set my-env teambit.envs/env");
    h.bit("env set widget my-scope/my-env");
    h.bit("install");
    root_including(&h, "widget");
    let found = diagnostics(&h);
    assert!(!codes_in(&found, "my-env").contains(&1259), "{found:?}");
}

/// `check-types --json` of `ids` as (file, line, column, code).
fn diagnostics_of(h: &Helper, ids: &str) -> Vec<(String, u64, u64, u64)> {
    let v = h.json(&format!("check-types {ids}"));
    v.as_array().unwrap_or_else(|| panic!("not a list: {v}")).iter().map(|d| (d["file"].as_str().unwrap_or_default().to_string(), d["line"].as_u64().unwrap_or(0), d["column"].as_u64().unwrap_or(0), d["code"].as_u64().unwrap_or(0))).collect()
}

/// The codes reported in `dir`'s files.
fn codes_in(found: &[(String, u64, u64, u64)], dir: &str) -> Vec<u64> {
    found.iter().filter(|d| d.0.starts_with(&format!("{dir}/"))).map(|d| d.3).collect()
}

/// A root tsconfig.json whose `include` names one component (and the global types Bit generates).
fn root_including(h: &Helper, include: &str) {
    h.write("tsconfig.json", &format!(r#"{{ "compilerOptions": {{ "strict": true, "esModuleInterop": true, "target": "es2019", "module": "commonjs", "moduleResolution": "node" }}, "include": ["{include}", "node_modules/.cache/global-types/**/*"] }}"#));
}

const STYLE_DECLARATIONS: &str = "declare module '*.module.scss' {\n  const classes: { readonly [key: string]: string };\n  export default classes;\n}\n";

/// A file outside the root tsconfig's `include` is in its own inferred project for tsserver: an env's own global
/// declarations (`declare module '*.module.scss'` in its types/style.d.ts) aren't declared twice next to the global
/// types Bit generates (TS2300), and another loose file doesn't see them.
#[test]
fn a_loose_files_inferred_project_has_no_other_files_global_declarations() {
    let h = Helper::new();
    h.write("covered/covered.ts", "export const covered: string = 'covered';\n");
    h.write("covered/index.ts", "export * from './covered';\n");
    h.write("my-env/types/style.d.ts", STYLE_DECLARATIONS);
    h.write("my-env/index.ts", "export const env = 'env';\n");
    h.write("user/user.ts", "import styles from './user.module.scss';\n\nexport const width: number = styles.width;\n");
    h.write("user/index.ts", "export * from './user';\n");
    h.bit("add covered my-env user");
    h.write("node_modules/.cache/global-types/style.d.ts", STYLE_DECLARATIONS);
    root_including(&h, "covered");
    let found = diagnostics(&h);
    assert_eq!(codes_in(&found, "my-env"), Vec::<u64>::new(), "{found:?}");
    // no declaration of *.module.scss in user's project: not the env's (`string` into `number`, TS2322)
    assert!(!codes_in(&found, "user").contains(&2322), "{found:?}");
}

/// A file outside the root tsconfig's `include` that an included file imports is in the root project for tsserver:
/// checked with the root config (strict: TS7006, TS7031; esModuleInterop: no TS1259), also when it's the only
/// component checked. A loose file nothing included imports stays in its inferred project.
#[test]
fn a_file_an_included_file_imports_is_checked_with_the_root_tsconfig() {
    let h = Helper::new();
    h.write("app/app.ts", "import { pick } from '../lib/lib';\n\nexport const name = pick({ name: 'a' });\n");
    h.write("app/index.ts", "export * from './app';\n");
    for c in ["lib", "alone"] {
        h.write(&format!("{c}/{c}.ts"), CHECKED);
        h.write(&format!("{c}/cjs-only.d.ts"), "declare function cjsOnly(input: string): string;\nexport = cjsOnly;\n");
        h.write(&format!("{c}/index.ts"), &format!("export * from './{c}';\n"));
    }
    h.bit("add app lib alone");
    root_including(&h, "app");
    let found = diagnostics(&h);
    let lib = codes_in(&found, "lib");
    for code in [7006, 7031, 2322] {
        assert!(lib.contains(&code), "TS{code} in lib: {found:?}");
    }
    assert!(!lib.contains(&1259), "{found:?}");
    assert_eq!(codes_in(&found, "alone"), vec![1259], "{found:?}");
    // lib alone: the root project still reaches it
    let only = diagnostics_of(&h, "lib");
    assert_eq!(codes_in(&only, "lib"), lib, "{only:?}");
    // and from the cache
    assert_eq!(codes_in(&diagnostics(&h), "lib"), lib);
    // no longer imported: back in its inferred project
    h.write("app/app.ts", "export const name = 'a';\n");
    assert_eq!(codes_in(&diagnostics(&h), "lib"), vec![1259]);
}

/// A file outside the root tsconfig's `include` resolves `react` (and gets its automatic types) from the nearest
/// node_modules, its component's own, as tsserver's inferred project does from the file's directory - not the
/// workspace root's.
#[test]
fn a_loose_file_resolves_react_from_its_nearest_node_modules() {
    let h = Helper::new();
    h.write("covered/covered.ts", "export const covered: string = 'covered';\n");
    h.write("covered/index.ts", "export * from './covered';\n");
    h.write("own/own.ts", "import { version } from 'react';\n\nexport const v: '19' = version;\n");
    h.write("own/index.ts", "export * from './own';\n");
    h.write("plain/plain.ts", "import { version } from 'react';\n\nexport const v: '18' = version;\n");
    h.write("plain/index.ts", "export * from './plain';\n");
    h.bit("add covered own plain");
    for (dir, ver) in [("node_modules/@types/react", "18"), ("own/node_modules/@types/react", "19")] {
        h.write(&format!("{dir}/package.json"), &format!(r#"{{ "name": "@types/react", "version": "{ver}.0.0", "types": "index.d.ts" }}"#));
        h.write(&format!("{dir}/index.d.ts"), &format!("export declare const version: '{ver}';\n"));
    }
    root_including(&h, "covered");
    let found = diagnostics(&h);
    assert_eq!(codes_in(&found, "own"), Vec::<u64>::new(), "{found:?}");
    assert_eq!(codes_in(&found, "plain"), Vec::<u64>::new(), "{found:?}");
}
