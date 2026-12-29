//! `bitx build`'s capsules resolve what their components resolve, as legacy's capsules (each installed from its
//! component's own dependencies) do: a component pinning another version of a package than the root's builds with
//! its own version - the install links it in the component's dir as well as its package's, and the capsule gets it in
//! its own node_modules. And the build root links only what the install puts at the workspace's root: a stale
//! `@types/*` link an older install left (a stub without type definitions) neither leaks into the capsules' compile
//! (TS2688) nor survives the next install, and neither does a type package only another package depends on. A
//! component dependency built in the same run is type-checked through its declarations, as Ripple checks its
//! published package, never through its source under the dependent's compiler options.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";

fn version_at(h: &Helper, dir: &str) -> String {
    let pj: Value = serde_json::from_str(&h.read(&format!("{dir}/package.json"))).unwrap();
    pj["version"].as_str().unwrap_or_default().to_string()
}

/// The workspace package of the component `name` (`node_modules/@<scope>/<name>`), relative to the workspace.
fn component_package_dir(h: &Helper, name: &str) -> String {
    let nm = h.path("node_modules");
    let scope = fs::read_dir(&nm).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).find(|s| s.starts_with('@') && nm.join(s).join(name).join("package.json").exists());
    format!("node_modules/{}/{name}", scope.expect("the component's package"))
}

/// `@ci/lib@1.0.0` exports `one`, `@ci/lib@2.0.0` `one` and `two`.
fn publish_lib(h: &Helper, reg: &NpmRegistry) {
    reg.publish(h, &Package::new("@ci/lib", "1.0.0").manifest(json!({ "types": "index.d.ts" })).file("index.js", "exports.one = 1;\n").file("index.d.ts", "export declare const one: number;\n"));
    reg.publish(
        h,
        &Package::new("@ci/lib", "2.0.0")
            .manifest(json!({ "types": "index.d.ts" }))
            .file("index.js", "exports.one = 1;\nexports.two = 2;\n")
            .file("index.d.ts", "export declare const one: number;\nexport declare const two: number;\n"),
    );
}

#[test]
fn a_component_pinning_another_version_than_the_root_builds_with_its_own() {
    let h = Helper::new_with_scope(R);
    let reg = h.npm_registry(&["@ci"]);
    publish_lib(&h, &reg);
    h.write("comp1/index.ts", "import { one } from '@ci/lib';\n\nexport const a = one;\n");
    h.write("comp2/index.ts", "import { two } from '@ci/lib';\n\nexport const b = two;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    // the workspace's version is 1.0.0; comp2's own config pins 2.0.0
    h.bit("install @ci/lib@1.0.0");
    h.bit("deps set comp2 @ci/lib@2.0.0");
    h.bit("install");
    assert_eq!(version_at(&h, "node_modules/@ci/lib"), "1.0.0");
    // comp2's version where its source files resolve it (its dir) and its compiled ones (its package)
    assert_eq!(version_at(&h, "comp2/node_modules/@ci/lib"), "2.0.0");
    let pkg = component_package_dir(&h, "comp2");
    assert_eq!(version_at(&h, &format!("{pkg}/node_modules/@ci/lib")), "2.0.0");
    let out = h.run("build --dir build");
    assert!(out.ok && !out.out.contains("TS2305") && !out.out.contains("TS2339"), "{}", out.out);
    let pj: Value = serde_json::from_str(&h.read("build/comp2/package.json")).unwrap();
    assert_eq!(pj["dependencies"]["@ci/lib"], "2.0.0", "{pj}");
    assert!(h.path("build/comp2/dist/index.js").exists());
    // the capsule's own node_modules stays in the build root (not copied to build/)
    assert!(!h.path("build/comp2/node_modules").exists());
}

#[test]
fn a_stale_root_types_link_leaks_neither_into_the_build_nor_past_the_next_install() {
    let h = Helper::new_with_scope(R);
    let reg = h.npm_registry(&["@ci", "@types"]);
    publish_lib(&h, &reg);
    // a package with a stub type package of its own (no type definitions): no component declares it
    reg.publish(&h, &Package::new("@types/ci-stub", "1.0.0").file("README.md", "a stub\n"));
    reg.publish(&h, &Package::new("@ci/other", "1.0.0").manifest(json!({ "dependencies": { "@types/ci-stub": "1.0.0" } })));
    // (@types routed here: the default env's own @types packages too)
    reg.publish_default_env_types(&h);
    h.write("comp1/index.ts", "import { one } from '@ci/lib';\n\nexport const a = one;\n");
    h.bit("add comp1");
    h.bit("install @ci/lib@1.0.0");
    // what an older install left at the root: a stub type package (no type definitions) in the store, linked there
    let stub = "node_modules/.pnpm/@types+stub@1.0.0/node_modules/@types/stub";
    h.write(&format!("{stub}/package.json"), "{ \"name\": \"@types/stub\", \"version\": \"1.0.0\" }\n");
    fs::create_dir_all(h.path("node_modules/@types")).unwrap();
    symlink("../.pnpm/@types+stub@1.0.0/node_modules/@types/stub", h.path("node_modules/@types/stub")).unwrap();
    let out = h.run("build --dir build");
    assert!(out.ok && !out.out.contains("TS2688"), "{}", out.out);
    // what isn't the install's own link stays: a directory, a link out of the store
    h.write("node_modules/@types/own/index.d.ts", "export {};\n");
    h.write("elsewhere/linked/package.json", "{ \"name\": \"linked\", \"version\": \"1.0.0\" }\n");
    symlink(h.path("elsewhere/linked"), h.path("node_modules/linked")).unwrap();
    // the next install that lays node_modules out removes the stale link
    h.bit("install @ci/other");
    assert!(fs::symlink_metadata(h.path("node_modules/@types/stub")).is_err(), "the stale link is still there");
    assert!(h.path("node_modules/@types/own/index.d.ts").exists() && h.path("node_modules/linked/package.json").exists());
    assert_eq!(version_at(&h, "node_modules/@ci/lib"), "1.0.0");
    // a stub type package only another package depends on is neither at the workspace's root nor at the capsules'
    // (legacy keeps undeclared @types out of the public hoist; this asserted it at the workspace's root before, when
    // the install linked every @types package there): it's in the hidden hoist, and the build passes
    assert!(fs::symlink_metadata(h.path("node_modules/@types/ci-stub")).is_err());
    assert!(h.path("node_modules/.pnpm/node_modules/@types/ci-stub/package.json").exists());
    let again = h.run("build --dir build");
    assert!(again.ok && !again.out.contains("TS2688"), "{}", again.out);
}

/// An env whose compile type-checks each of its components as TypeScript compilers before 3.0 do (their project
/// references only to their own env's capsules): a program per capsule, strict, without references - what a
/// dependency on another env resolves to (its package's `types`, else its declarations) is checked with it.
const STRICT_ENV: &str = r#"import * as path from 'path';

const ts = require(require.resolve('typescript', { paths: [path.dirname(require.resolve('@teambit/typescript'))] }));

class StrictCompile {
  readonly aspectId = 'teambit.compilation/compiler';
  readonly name = 'StrictCompile';
  readonly description = 'type-checks each component, strict';
  async execute(context: any) {
    const componentsResults = context.capsuleNetwork.seedersCapsules.map((c: any) => {
      const options = { strict: true, declaration: true, skipLibCheck: true, types: [], module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2019, moduleResolution: ts.ModuleResolutionKind.Node10, outDir: path.join(c.path, 'dist') };
      const program = ts.createProgram([path.join(c.path, 'index.ts')], options);
      program.emit();
      const errors = ts.getPreEmitDiagnostics(program).map((d: any) => new Error(`${d.file ? d.file.fileName : ''}: TS${d.code} ${ts.flattenDiagnosticMessageText(d.messageText, ' ')}`));
      return { component: c.component, errors };
    });
    return { componentsResults };
  }
}

export class StrictEnv {
  name = 'strict-env';
  build() {
    return { compute: () => [new StrictCompile()] };
  }
}

export default new StrictEnv();
"#;

/// `STRICT_ENV` reporting only the diagnostics in each component's own capsule, as typescript-compiler 5 (Bit
/// 2.2.164's core envs) leaves one in another env's capsule to that component's env. (Its file is TypeScript's name,
/// `/`-separated on Windows too, the capsule's `\`-separated: compared resolved, or every diagnostic is dropped there.)
fn own_diagnostics_env() -> String {
    STRICT_ENV.replace(
        "ts.getPreEmitDiagnostics(program).map(",
        "ts.getPreEmitDiagnostics(program).filter((d: any) => d.file && path.resolve(d.file.fileName).startsWith(path.resolve(c.path) + path.sep)).map(",
    )
}

/// A workspace with the strict env, `lib` on teambit.harmony/node (its source `lib`) and `app` on the strict env
/// importing it. The builder's queue has the strict env's compile task before node's.
fn strict_app_on(lib: &str) -> Helper {
    app_on_env(STRICT_ENV, lib)
}

/// `strict_app_on` with `env` as the strict env's source.
fn app_on_env(env: &str, lib: &str) -> Helper {
    let h = Helper::new_with_scope(R);
    h.write("strict-env/strict-env.bit-env.ts", env);
    h.write("strict-env/index.ts", "export { StrictEnv } from './strict-env.bit-env';\n");
    h.bit("add strict-env");
    h.bit("env set strict-env teambit.envs/env");
    h.write("lib/index.ts", lib);
    h.write("app/index.ts", &format!("import {{ label }} from '@{R}/lib';\n\nexport const title: string = label('x');\n"));
    h.bit("add lib");
    h.bit("add app");
    h.bit("install");
    h.bit("compile");
    h.bit("env set lib teambit.harmony/node");
    h.bit(&format!("env set app {R}/strict-env"));
    h.bit("install");
    h
}

/// A strict dependent importing a non-strict dependency whose source has an error only strict mode reports (a null
/// into a string), built together: the dependency compiles first and passes, and the dependent's compile reads the
/// dependency's dist/index.d.ts, as Ripple's build reads its published package - not its source under strict
/// options (TS2322 reported for the dependent). The dependency's capsule still says `types` after the build.
#[test]
fn a_strict_dependent_checks_a_non_strict_dependency_through_its_declarations() {
    let h = strict_app_on("export function label(name?: string): string {\n  const value: string = name === undefined ? null : name;\n  return value;\n}\n");
    let out = h.run("build --dir build app lib");
    assert!(out.ok && !out.out.contains("TS2322"), "{}", out.out);
    assert!(h.path("build/lib/dist/index.d.ts").exists() && h.path("build/app/dist/index.d.ts").exists());
    let pj: Value = serde_json::from_str(&h.read("build/lib/package.json")).unwrap();
    assert_eq!(pj["types"], "index.ts", "{pj}");
}

const FAILING_LIB: &str = "export function label(name: string): string {\n  const value: number = name;\n  return String(value);\n}\n";

/// A dependency on another env whose compile fails (a type error) doesn't stop its dependent's compile: legacy's
/// builder skips tasks depending on a failed task, never a component of another env's compile task, and its capsule
/// keeps `types: index.ts`. So the dependent compiles against the dependency's source - here a compiler reporting
/// every diagnostic of its program, the dependency's error included, fails it with that error, as in legacy.
#[test]
fn a_dependent_on_another_env_of_a_failed_dependency_compiles_against_its_source() {
    let h = strict_app_on(FAILING_LIB);
    let out = h.run("build --dir build app lib");
    assert!(!out.ok, "{}", out.out);
    assert!(!out.out.contains("not compiled"), "{}", out.out);
    // lib's error, from lib's compile and from app's, which read lib's index.ts
    assert_eq!(out.out.matches("TS2322").count(), 2, "{}", out.out);
    assert!(out.out.contains("lib/index.ts: TS2322"), "{}", out.out);
    let pj: Value = serde_json::from_str(&h.read("build/lib/package.json")).unwrap();
    assert_eq!(pj["types"], "index.ts", "{pj}");
}

/// The same with a compiler leaving a diagnostic in another component's capsule to that component's env (as
/// typescript-compiler 5 does): the dependent compiles against the failed dependency's source and passes - only the
/// dependency fails, as in legacy.
#[test]
fn a_dependent_on_another_env_of_a_failed_dependency_passes_when_its_compiler_leaves_the_error_to_it() {
    let h = app_on_env(&own_diagnostics_env(), FAILING_LIB);
    let out = h.run("build --dir build app lib");
    assert!(!out.ok, "{}", out.out);
    assert!(!out.out.contains("not compiled"), "{}", out.out);
    assert_eq!(out.out.matches("TS2322").count(), 1, "{}", out.out);
    assert!(out.out.contains("[Compiler: StrictCompile] Completed successfully"), "{}", out.out);
    assert!(h.path("build/app/dist/index.d.ts").exists(), "{}", out.out);
}

/// A failed component read through one that passed: `lib` (a type error) and `mid` (re-exporting it) on an env that
/// reports each component's own diagnostics, compiled together - `lib` fails, `mid` passes - and `app` on the strict
/// env importing `mid`. `mid`'s declarations import `lib`, which legacy's capsule resolves to its source: `app`
/// type-checks `lib`'s source and fails with its error, not with `lib`'s failed compile's declarations.
#[test]
fn a_failed_component_read_through_a_passed_one_is_read_from_its_source() {
    let h = Helper::new_with_scope(R);
    h.write("own-env/own-env.bit-env.ts", &own_diagnostics_env());
    h.write("own-env/index.ts", "export { StrictEnv } from './own-env.bit-env';\n");
    h.write("strict-env/strict-env.bit-env.ts", STRICT_ENV);
    h.write("strict-env/index.ts", "export { StrictEnv } from './strict-env.bit-env';\n");
    h.bit("add own-env");
    h.bit("add strict-env");
    h.bit("env set own-env teambit.envs/env");
    h.bit("env set strict-env teambit.envs/env");
    h.write("lib/index.ts", FAILING_LIB);
    h.write("mid/index.ts", &format!("export {{ label }} from '@{R}/lib';\n"));
    h.write("app/index.ts", &format!("import {{ label }} from '@{R}/mid';\n\nexport const title: string = label('x');\n"));
    h.bit("add lib");
    h.bit("add mid");
    h.bit("add app");
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set lib {R}/own-env"));
    h.bit(&format!("env set mid {R}/own-env"));
    h.bit(&format!("env set app {R}/strict-env"));
    h.bit("install");
    let out = h.run("build --dir build app mid lib");
    assert!(!out.ok, "{}", out.out);
    assert!(!out.out.contains("not compiled"), "{}", out.out);
    let failure = &out.out[out.out.find("Failed task").unwrap_or_else(|| panic!("{}", out.out))..];
    assert!(failure.contains(&format!("component: {R}/app")) && failure.contains("lib/index.ts: TS2322"), "{}", out.out);
    assert!(!failure.contains(&format!("component: {R}/mid")), "{}", out.out);
}

/// A typescript-compiler 2.x dependent (every diagnostic of its run on the first project built: the dependent) of
/// another env's failed dependency, read from its source: the dependency's error is on the dependent's row, and fails
/// it as legacy's builder does - even though the dependency's own compile (typescript-compiler 5) reported the same
/// text. Only a component of the dependent's own env, compiled in an earlier wave, has it left out.
#[test]
fn a_typescript_compiler_2_dependent_of_another_envs_failed_dependency_fails_with_its_error() {
    let h = Helper::new_with_scope(R);
    h.write("ts2-env/ts2-env.bit-env.ts", crate::build_ts_extension_imports::TS2_ENV);
    h.write("ts2-env/index.ts", "export { Ts2Env } from './ts2-env.bit-env';\n");
    h.bit("add ts2-env");
    h.bit("env set ts2-env teambit.envs/env");
    h.write("lib/index.ts", FAILING_LIB);
    h.write("app/index.ts", &format!("import {{ label }} from '@{R}/lib';\n\nexport const title: string = label('x');\n"));
    h.bit("add lib");
    h.bit("add app");
    h.bit("install");
    h.bit("compile");
    h.bit("env set lib teambit.harmony/node");
    h.bit(&format!("env set app {R}/ts2-env"));
    h.bit("install");
    let out = h.run_with("build --dir build app lib", &[("BITX_DEBUG_DIAGNOSTICS", "1")]);
    assert!(!out.ok, "{}", out.out);
    assert!(!out.out.contains("not compiled"), "{}", out.out);
    let failure = &out.out[out.out.find("Failed task").unwrap_or_else(|| panic!("{}", out.out))..];
    assert!(failure.contains(&format!("component: {R}/app")) && failure.contains(&format!("component: {R}/lib")), "{}", out.out);
}

/// A strict dependent importing a registry package that re-exports a workspace aspect (the package pins a published
/// version of it; the workspace's one copy of an aspect is its component), whose source has an error only strict mode
/// reports: the aspect compiles first, as a dependency would, and the dependent's compile reads its declarations
/// through the package - not its source under strict options (TS2322 reported for the dependent).
#[test]
fn a_dependent_reaching_a_workspace_aspect_through_a_package_checks_its_declarations() {
    let h = through_a_package("export function label(name?: string): string {\n  const value: string = name === undefined ? null : name;\n  return value;\n}\n");
    let out = h.run("build --dir build app lib");
    assert!(out.ok && !out.out.contains("TS2322"), "{}", out.out);
}

/// A component reached through a package whose own compile fails (an error under any options): its dependent is
/// type-checked with the declarations it wrote, or fails naming it - never with its source's errors, or TS6305.
#[test]
fn a_dependent_reaching_a_failed_workspace_aspect_through_a_package_names_it() {
    let h = through_a_package("export function label(name: string): string {\n  const value: number = name;\n  return String(value);\n}\n");
    // (the build host's account of each compile task's diagnostics - where TypeScript put each one and where it went -
    // is in the output a failure prints; its lines, `bitx-diagnostics: …`, aren't the build's own)
    let run = h.run_with("build --dir build app lib", &[("BITX_DEBUG_DIAGNOSTICS", "1")]);
    let shown: String = run.out.lines().filter(|l| !l.starts_with("bitx-diagnostics: ")).map(|l| format!("{l}\n")).collect();
    let out = Run { out: shown, ok: run.ok };
    assert!(!out.ok, "{}", run.out);
    // lib's error is reported once, for lib
    assert_eq!(out.out.matches("TS2322").count(), 1, "{}", run.out);
    assert!(!out.out.contains("TS6305"), "{}", run.out);
    // app type-checked with the declarations lib wrote (its strict compile passed), or wasn't compiled, naming lib
    let app_checked = out.out.contains("[Compiler: StrictCompile] Completed successfully");
    assert!(app_checked || out.out.contains(&format!("{R}/lib failed to compile")), "{}", run.out);
}

/// `strict_app_on(lib)` with lib an aspect, and app importing it through `@ci/wrapper`, a registry package pinning a
/// published version of it (the workspace's one copy of an aspect is its component).
fn through_a_package(lib_src: &str) -> Helper {
    let h = strict_app_on(lib_src);
    h.write("lib/lib.aspect.ts", "export const LibAspect = { id: 'lib' };\n");
    let lib = format!("@{R}/lib");
    let reg = h.npm_registry(&[]);
    reg.publish(
        &h,
        &Package::new(&lib, "0.0.1")
            .manifest(json!({ "componentId": { "scope": R, "name": "lib", "version": "0.0.1" }, "types": "index.d.ts" }))
            .file("dist/lib.aspect.js", "exports.LibAspect = { id: 'lib' };\n")
            .file("index.js", "exports.label = (n) => n;\n")
            .file("index.d.ts", "export declare function label(name?: string): string;\n"),
    );
    reg.publish(
        &h,
        &Package::new("@ci/wrapper", "1.0.0")
            .manifest(json!({ "dependencies": { lib.as_str(): "0.0.1" }, "types": "index.d.ts" }))
            .file("index.js", &format!("module.exports = require('{lib}');\n"))
            .file("index.d.ts", &format!("export {{ label }} from '{lib}';\n")),
    );
    reg.route_scope(&h, "@ci");
    reg.route_scope(&h, &format!("@{R}"));
    h.keep(reg);
    h.write("app/index.ts", "import { label } from '@ci/wrapper';\n\nexport const title: string = label('x');\n");
    h.bit("install @ci/wrapper@1.0.0");
    // the package's pinned 0.0.1 is the workspace's aspect
    let wrapper = h.path("node_modules/@ci/wrapper").canonicalize().unwrap();
    let seen = wrapper.parent().unwrap().parent().unwrap().join(&lib).canonicalize().expect("the wrapper's lib");
    assert!(!seen.to_string_lossy().contains(".pnpm"), "the wrapper got a registry copy, not the workspace aspect: {}", seen.display());
    h
}
