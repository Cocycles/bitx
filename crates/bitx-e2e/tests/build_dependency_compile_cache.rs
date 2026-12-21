//! The dependencies outside the build - workspace components the build reaches but doesn't build, compiled only for
//! their declarations when there's no published package to take - had their compile run again by every build. It's
//! reused now when its inputs didn't change (bit-core's task_cache), on with the task cache: a workspace env
//! component's code and the workspace components it loads are in the key, so a change of either compiles them
//! again; `BITX_DEPENDENCY_COMPILE_CACHE=0` turns it off. Every build leaves in the capsules what an uncached one
//! does, and reports the same tasks.

#[allow(unused_imports)]
use crate::common;

use crate::multiple_compilers_legacy::{add_ext_to_variant, populate_ts, set_babel_with_ts_from, ENV_FILE};
use common::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const R: &str = "remote";
const MULTI: &str = "remote/multiple-compilers-env";
const OFF: (&str, &str) = ("BITX_DEPENDENCY_COMPILE_CACHE", "0");
const ALL: (&str, &str) = ("BITX_BUILD_OUTPUT", "all");

/// The multiple-compilers env (a workspace env component: Babel for the JavaScript, TypeScript for the
/// declarations) taking Babel's `compact` from a workspace component it imports, `env-config`.
fn env_file(marker: &str) -> String {
    let from = "const babelConfig = require('./babel.config.json');";
    assert!(ENV_FILE.contains(from));
    ENV_FILE.replace(from, &format!("import {{ compact }} from '@{R}/env-config';\nconst babelConfig = {{ ...require('./babel.config.json'), compact }};\n{marker}"))
}

const NOT_COMPACT: &str = "export const compact = false;\n";
const COMPACT: &str = "export const compact = true;\n";

/// comp1 -> comp2 -> comp3: comp1 and comp2 on the workspace env, comp3 on `teambit.harmony/node`. A build of comp1
/// compiles comp2 and comp3 (new, never exported: no published package) only for their declarations.
fn ws() -> Helper {
    let h = Helper::with_remote(R);
    h.write("env-config/index.ts", NOT_COMPACT);
    h.bit("add env-config");
    add_ext_to_variant(&h, "env-config", "teambit.harmony/node", json!({}));
    populate_ts(&h, 3);
    set_babel_with_ts_from(&h, &env_file(""));
    add_ext_to_variant(&h, "comp1", MULTI, json!({}));
    add_ext_to_variant(&h, "comp2", MULTI, json!({}));
    add_ext_to_variant(&h, "comp3", "teambit.harmony/node", json!({}));
    h.bit("compile");
    h
}

/// Every file under `dir` (relative path → bytes).
fn files_under(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let r = format!("{rel}{}", e.file_name().to_string_lossy());
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), &format!("{r}/"), out);
            } else {
                out.insert(r, fs::read(e.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, "", &mut out);
    out
}

/// The workspace's capsules root (not the preview bundle's dir beside it).
fn capsules_root(h: &Helper) -> PathBuf {
    let capsules = ["home/Library/Caches", "home/AppData/Local"].iter().map(|b| h.root.join(b).join("bitx/capsules")).find(|d| d.is_dir()).expect("no capsules root");
    fs::read_dir(&capsules).unwrap().flatten().map(|e| e.path()).find(|p| p.is_dir() && !p.file_name().unwrap().to_string_lossy().contains('.')).unwrap()
}

/// What the last build left: each compile-only dependency's dist and package.json (its copy beside the capsules),
/// and comp1's dist (its declarations read comp2's) - but the preview's link file, named for the build.
fn outputs(h: &Helper) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let deps = capsules_root(h).join(format!(".bitx-deps/@{R}"));
    for comp in ["comp2", "comp3"] {
        let dir = deps.join(comp);
        let dist = files_under(&dir.join("dist"));
        assert!(dist.contains_key("index.d.ts"), "{comp} has no declarations: {:?}", dist.keys().collect::<Vec<_>>());
        out.extend(dist.into_iter().map(|(k, v)| (format!("{comp}/dist/{k}"), v)));
        out.insert(format!("{comp}/package.json"), fs::read(dir.join("package.json")).unwrap());
    }
    out.extend(files_under(&h.path("build/comp1/dist")).into_iter().filter(|(k, _)| !k.starts_with("preview-")).map(|(k, v)| (format!("comp1/dist/{k}"), v)));
    out
}

/// The dependencies' compile reuse lines (`[dependency] bitx: <task> reused its cached results for …`).
fn dependency_reuse(out: &str) -> Vec<String> {
    out.lines().filter(|l| l.starts_with("[dependency] bitx: ") && l.contains(" reused its cached results for ")).map(|l| l.trim_start_matches("[dependency] bitx: ").to_string()).collect()
}

/// The build's own tasks as it reported them (its `[Compiler: …]` lines and the totals), without durations.
fn report(out: &str) -> Vec<String> {
    out.lines()
        .filter(|l| !l.starts_with("[dependency]") && !l.trim_start().starts_with("==>") && !l.contains("reused its cached results"))
        .filter(|l| l.contains("[Compiler: ") || l.contains("Total ") || l.contains("has failed") || l.contains("error"))
        .map(|l| l.rsplit_once(" successfully in ").map(|(a, _)| a).unwrap_or(l))
        .map(|l| l.rsplit_once(" · ").map(|(a, _)| a).unwrap_or(l).trim().to_string())
        .collect()
}

fn build(h: &Helper, env: &[(&str, &str)]) -> Run {
    let r = h.run_with("build comp1 --dir build", env);
    assert!(r.ok && r.out.contains("1 component"), "{}", r.out);
    r
}

/// A second build reuses the dependencies' compile - comp2's on the workspace env, comp3's on the node env - and
/// leaves the files the first build's compile wrote, byte for byte; an uncached build (the kill switch) compiles them
/// and writes the same files.
#[test]
fn a_second_build_reuses_the_dependencies_compile_byte_for_byte() {
    let h = ws();
    let cold = build(&h, &[ALL]);
    assert!(dependency_reuse(&cold.out).is_empty(), "{}", cold.out);
    assert!(cold.out.contains("[dependency]"), "the dependencies weren't compiled: {}", cold.out);
    let cold_output = outputs(&h);
    assert!(String::from_utf8_lossy(&cold_output["comp2/dist/index.d.ts"]).contains("() => string"), "{:?}", String::from_utf8_lossy(&cold_output["comp2/dist/index.d.ts"]));

    let warm = build(&h, &[ALL]);
    let reused = dependency_reuse(&warm.out);
    assert!(reused.iter().any(|l| l.contains("1 of 1") && l.contains(MULTI)), "comp2's compile wasn't reused: {}", warm.out);
    // (comp3 and env-config, which the env imports: the env is a dependency of comp1's too, and so is what it imports)
    assert!(reused.iter().any(|l| l.contains("2 of 2") && l.contains("teambit.harmony/node")), "comp3's compile wasn't reused: {}", warm.out);
    assert_eq!(reused.len(), 5, "every compile of the dependencies (the env's own, on teambit.harmony/aspect, among them) is reused: {}", warm.out);
    assert_eq!(outputs(&h), cold_output, "the reused output is the files the first build's compile wrote");
    assert_eq!(report(&warm.out), report(&cold.out));

    let off = build(&h, &[ALL, OFF]);
    assert!(dependency_reuse(&off.out).is_empty(), "BITX_DEPENDENCY_COMPILE_CACHE=0 reused the compile: {}", off.out);
    assert_eq!(outputs(&h), cold_output, "an uncached build writes the same files");
    assert_eq!(report(&off.out), report(&cold.out));
    let no_cache = build(&h, &[ALL, ("BITX_TASK_CACHE", "0")]);
    assert!(dependency_reuse(&no_cache.out).is_empty(), "BITX_TASK_CACHE=0 reused the compile: {}", no_cache.out);
}

/// The workspace env component is in the key of the compile of the dependencies on it, and so is the workspace
/// component it imports: a change of either compiles comp2 again, with the env's new output (compact), as an
/// uncached build does; comp3's compile, on another env, is still reused. Back to the first state, everything is.
#[test]
fn a_change_of_the_workspace_env_or_what_it_imports_compiles_its_dependencies_again() {
    let h = ws();
    build(&h, &[ALL]);
    let original = outputs(&h);
    let warm = build(&h, &[ALL]);
    assert_eq!(dependency_reuse(&warm.out).len(), 5, "{}", warm.out);

    // what the env imports from the workspace: Babel's output compact
    h.write("env-config/index.ts", COMPACT);
    h.bit("compile");
    let imported = build(&h, &[ALL]);
    let reused = dependency_reuse(&imported.out);
    assert!(!reused.iter().any(|l| l.contains(MULTI)), "comp2's compile was reused though its env's import changed: {}", imported.out);
    // (comp3's: env-config itself, on the node env too, compiles again)
    assert!(reused.iter().any(|l| l.contains("1 of 2") && l.contains("teambit.harmony/node")), "comp3's compile wasn't reused: {}", imported.out);
    let changed = outputs(&h);
    assert_ne!(changed["comp2/dist/index.js"], original["comp2/dist/index.js"], "comp2 wasn't compiled with the env's new config: {}", String::from_utf8_lossy(&changed["comp2/dist/index.js"]));
    build(&h, &[ALL, OFF]);
    assert_eq!(outputs(&h), changed, "the cached build's output isn't an uncached build's");

    // the env's own code
    h.write("multiple-compilers-env/multiple-compilers-env.extension.ts", &env_file("export const marker = 1;\n"));
    h.bit("compile");
    let own = build(&h, &[ALL]);
    assert!(!dependency_reuse(&own.out).iter().any(|l| l.contains(MULTI)), "comp2's compile was reused though its env changed: {}", own.out);
    assert_eq!(outputs(&h), changed);

    // back to the first state: the first build's compile is reused
    h.write("env-config/index.ts", NOT_COMPACT);
    h.write("multiple-compilers-env/multiple-compilers-env.extension.ts", &env_file(""));
    h.bit("compile");
    let reverted = build(&h, &[ALL]);
    assert!(dependency_reuse(&reverted.out).iter().any(|l| l.contains(MULTI)), "{}", reverted.out);
    assert_eq!(outputs(&h), original);
}

/// The multiple-compilers env with a TypeScript transformer on its declarations compiler that puts `marker` at the
/// top of every file it emits JavaScript for.
fn env_with_transformer(marker: &str) -> String {
    let at = ".setShouldCopyNonSupportedFiles(false);";
    assert!(ENV_FILE.contains(at));
    ENV_FILE.replacen(at, &format!("{at}\n      config.raw.typescriptTransformers = {{ before: [(ctx) => (sf) => ctx.factory.updateSourceFile(sf, [ctx.factory.createExpressionStatement(ctx.factory.createStringLiteral('{marker}')), ...sf.statements])] }};"), 1)
}

/// The dependencies' compile whose project references cross envs - comp1 -> comp2 -> comp3 -> comp4, alternating the
/// workspace env (marking what its TypeScript build emits) and the node env: one env's build writes the other's
/// capsules, so a part of it reused wouldn't be what the whole compile writes. It's reused as one unit: a second
/// build compiles none of it and leaves the files the first one's compile did, as an uncached build does; a change of
/// one of its components compiles all of it again.
#[test]
fn a_dependencies_compile_crossing_envs_is_reused_as_one_unit() {
    let marker = "emitted by the multiple-compilers env";
    let h = Helper::with_remote(R);
    populate_ts(&h, 4);
    set_babel_with_ts_from(&h, &env_with_transformer(marker));
    for (c, e) in [("comp1", MULTI), ("comp2", "teambit.harmony/node"), ("comp3", MULTI), ("comp4", "teambit.harmony/node")] {
        add_ext_to_variant(&h, c, e, json!({}));
    }
    h.bit("compile");
    let deps_output = |h: &Helper| -> BTreeMap<String, Vec<u8>> {
        let deps = capsules_root(h).join(format!(".bitx-deps/@{R}"));
        ["comp2", "comp3", "comp4"].iter().flat_map(|c| files_under(&deps.join(c).join("dist")).into_iter().map(move |(k, v)| (format!("{c}/dist/{k}"), v))).collect()
    };
    let log = || fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();

    let cold = build(&h, &[ALL]);
    let cold_output = deps_output(&h);
    assert!(log().contains("so it's cached as one unit: not every component hit"), "the case's premise: the dependencies' references cross envs\n{}", log());

    let warm = build(&h, &[ALL]);
    assert!(log().contains("so it's cached as one unit: every component hit"), "{}", log());
    let reused = dependency_reuse(&warm.out);
    assert!(!reused.is_empty() && reused.iter().all(|l| l.contains("reused its cached results for") && { let n = l.split(" for ").nth(1).unwrap(); let (a, b) = n.split_once(" of ").unwrap(); a == b.split(' ').next().unwrap() }), "every compile of the dependencies is reused, all of each: {}", warm.out);
    assert_eq!(deps_output(&h), cold_output, "the reused output is the files the first build's compile wrote");
    assert_eq!(report(&warm.out), report(&cold.out));

    let off = build(&h, &[ALL, OFF]);
    assert!(dependency_reuse(&off.out).is_empty(), "{}", off.out);
    assert_eq!(deps_output(&h), cold_output, "an uncached build writes the same files");

    // a change of one of them: all of it compiles again, as uncached
    h.write("comp4/index.ts", "export default () => 'comp4 changed';\n");
    let changed = build(&h, &[ALL]);
    assert!(dependency_reuse(&changed.out).is_empty(), "a part of a unit was reused: {}", changed.out);
    let changed_output = deps_output(&h);
    assert!(String::from_utf8_lossy(&changed_output["comp4/dist/index.js"]).contains("comp4 changed"));
    build(&h, &[ALL, OFF]);
    assert_eq!(deps_output(&h), changed_output, "the cached build's output isn't an uncached build's");
    let again = build(&h, &[ALL]);
    assert!(!dependency_reuse(&again.out).is_empty(), "{}", again.out);
    assert_eq!(deps_output(&h), changed_output);
}
