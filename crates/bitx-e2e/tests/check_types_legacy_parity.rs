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
/// and after `bitx install` links Bit's packages (and with them the core envs' tsconfigs) into node_modules.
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
    let legacy = vec![("env-comp/env-comp.ts".to_string(), 1, 8, 1259), ("react-comp/react-comp.ts".to_string(), 1, 8, 1259)];
    assert_eq!(diagnostics(&h), legacy, "nothing installed");
    h.bit("install");
    assert!(h.path("node_modules/@teambit/bit").exists());
    assert_eq!(diagnostics(&h), legacy, "after bitx install");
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
