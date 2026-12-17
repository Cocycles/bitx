//! Manifest mode builds a package with its own build script, as `npm run build` runs it: `prebuild` and `postbuild`
//! around it, in the package's folder, workspace dependencies first, then its test script (unless --skip-tests). A
//! workspace package's own `bin` (a repo's build tool kept as a package) is on PATH for the others' scripts.

use crate::common;

use common::Helper;
use serde_json::json;

fn workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    // a build tool kept as a workspace package, its bin run by the others' build scripts
    h.write("packages/builder/package.json", &json!({ "name": "@my-scope/builder", "main": "index.js", "bin": { "my-build": "./bin.js" } }).to_string());
    h.write("packages/builder/index.js", "module.exports = {};\n");
    h.write("packages/builder/bin.js", "#!/usr/bin/env node\nrequire('fs').appendFileSync(require('path').join(process.cwd(), '..', '..', 'order.txt'), require(process.cwd() + '/package.json').name + '\\n');\n");
    h.write(
        "packages/core/package.json",
        &json!({ "name": "@my-scope/core", "main": "index.js", "scripts": { "prebuild": "node -e \"require('fs').writeFileSync('pre.txt','')\"", "build": "my-build" }, "devDependencies": { "@my-scope/builder": "workspace:*" } }).to_string(),
    );
    h.write("packages/core/index.js", "module.exports = 1;\n");
    h.write(
        "packages/ui/package.json",
        &json!({ "name": "@my-scope/ui", "main": "index.js", "scripts": { "build": "my-build", "test": "node -e \"require('fs').writeFileSync('tested.txt','')\"" }, "dependencies": { "@my-scope/core": "workspace:*" }, "devDependencies": { "@my-scope/builder": "workspace:*" } }).to_string(),
    );
    h.write("packages/ui/index.js", "module.exports = require('@my-scope/core');\n");
    h
}

#[test]
fn build_runs_each_packages_own_script_dependencies_first() {
    let h = workspace();
    h.bit("install");
    let out = h.bit("build -u");
    assert!(out.contains("its own build script"), "{out}");
    // one closing line of the whole build's counts (not the env pipeline's and then the build's)
    assert!(out.contains("2 with their own build script") && out.contains(" tasks · "), "{out}");
    assert_eq!(out.lines().filter(|l| l.contains("components built")).count(), 1, "{out}");
    // core before ui (ui depends on it), each through the workspace builder's bin
    assert_eq!(h.read("order.txt"), "@my-scope/core\n@my-scope/ui\n", "{out}");
    // prebuild ran; ui's test script ran after its build
    assert!(h.ws.join("packages/core/pre.txt").is_file(), "{out}");
    assert!(h.ws.join("packages/ui/tested.txt").is_file(), "{out}");
}

/// Packages that aren't published and have no build script: nothing to build, said so - not "0 components built".
#[test]
fn nothing_to_build_says_so() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write("packages/tools/package.json", &json!({ "name": "@my-scope/tools", "private": true, "main": "index.js" }).to_string());
    h.write("packages/tools/index.js", "module.exports = {};\n");
    h.bit("install");
    let out = h.bit("build -u");
    assert!(out.lines().any(|l| l.contains("✓") && l.contains("nothing to build · ")), "{out}");
    assert!(!out.contains("0 components built"), "{out}");
}

#[test]
fn skip_tests_skips_the_test_script() {
    let h = workspace();
    h.bit("install");
    h.bit("build -u --skip-tests");
    assert!(!h.ws.join("packages/ui/tested.txt").exists());
}

#[test]
fn a_failing_script_fails_the_build_with_its_output() {
    let h = workspace();
    let mut pj: serde_json::Value = serde_json::from_str(&h.read("packages/core/package.json")).unwrap();
    pj["scripts"]["build"] = json!("node -e \"console.error('tsc found 3 errors'); process.exit(2)\"");
    h.write("packages/core/package.json", &pj.to_string());
    h.bit("install");
    let out = h.fails("build -u");
    assert!(out.contains("tsc found 3 errors") && out.contains("failed to build"), "{out}");
}

/// An app run by its own scripts (a Next.js or Vite app: a `dev` script, no app file) is an app: `bitx app list`
/// shows it and `bitx run` starts its dev script, the port asked for in PORT
#[test]
fn an_app_with_a_dev_script_runs_with_bitx_run() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.remove("workspace.jsonc");
    h.write(
        "package.json",
        &json!({ "name": "my-site", "private": true, "dependencies": { "vite": "^5.0.0" }, "scripts": { "dev": "node -e \"require('fs').writeFileSync('ran.txt', process.env.PORT || '')\"" } }).to_string(),
    );
    h.write("src/main.ts", "export const x = 1;\n");
    h.write("index.html", "<script type=\"module\" src=\"/src/main.ts\"></script>\n");
    h.bit("init --manifest");
    let list = h.bit("app list");
    assert!(list.contains("my-site") && list.contains("package-script"), "{list}");
    h.bit("run my-site --port 4567");
    assert_eq!(h.read("ran.txt"), "4567");
}

// ---------------------------------------------------------------- ci verify: each package's tests, once

/// A workspace of one published package (`@my-scope/lib`, on its default env) with the given scripts and files.
fn one_package(scripts: serde_json::Value, files: &[(&str, &str)]) -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write("packages/lib/package.json", &json!({ "name": "@my-scope/lib", "version": "1.0.0", "main": "index.js", "scripts": scripts }).to_string());
    h.write("packages/lib/index.js", "module.exports = (a, b) => a + b;\n");
    for (f, text) in files {
        h.write(&format!("packages/lib/{f}"), text);
    }
    h.bit("install");
    h
}

/// A package built by its own build script, without a test script: the build never reaches its env's tester, so
/// `ci verify` runs its env's tests after the build, as `bitx test` does - and fails on them.
#[test]
fn ci_verify_tests_a_package_built_by_its_own_script_without_a_test_script() {
    let h = one_package(json!({ "build": "node -e \"require('fs').writeFileSync('built.txt','')\"" }), &[("index.spec.js", "const add = require('./index');\nit('adds', () => { expect(add(1, 1)).toBe(3); });\n")]);
    let test = h.run("test -u");
    assert!(!test.ok, "bitx test passed:\n{}", test.out);
    let r = h.run("ci verify");
    assert!(!r.ok, "ci verify passed without running the package's tests:\n{}", r.out);
    assert!(h.ws.join("packages/lib/built.txt").is_file(), "{}", r.out);
    assert!(r.out.contains("tests failed"), "{}", r.out);
}

/// A package with its own test script and no build script goes through its env's pipeline: the script wins over the
/// env's tester (as in `bitx test`) - its tests run once, by the script, and verify passes.
#[test]
fn ci_verify_runs_a_packages_own_test_script_instead_of_the_envs_tester() {
    let h = one_package(json!({ "test": "node --test" }), &[]);
    // (every run of the spec file - by node --test in the package, or by the env's Jest in a capsule - counted in one
    // file outside the workspace)
    let runs = h.root.join("runs.txt");
    let spec = format!("const test = require('node:test');\nconst assert = require('node:assert');\nrequire('fs').appendFileSync({}, 'run\\n');\nconst add = require('./index');\ntest('adds', () => {{ assert.strictEqual(add(1, 1), 2); }});\n", serde_json::to_string(&runs).unwrap());
    h.write("packages/lib/index.test.js", &spec);
    let r = h.run_with("ci verify", &[("BITX_BUILD_OUTPUT", "all")]);
    assert!(r.ok, "ci verify failed:\n{}", r.out);
    // (the env's only component is tested by its script: its tester is reported not run, saying why - not a run on
    // no components counted as passed)
    assert!(r.out.contains("not run: its components' own test scripts run instead"), "the tester isn't reported not run:\n{}", r.out);
    assert!(!r.out.contains("[dependency] [Tester:") && !r.out.lines().any(|l| l.contains("[Tester:") && l.contains("Completed successfully")), "the tester ran:\n{}", r.out);
    let summary = r.out.lines().find(|l| l.contains("Total ") && l.contains(" skipped.")).unwrap_or_else(|| panic!("no pipeline summary:\n{}", r.out));
    assert!(summary.contains(" 0 failed. 1 skipped."), "the tester isn't counted as a task not run: {summary}\n{}", r.out);
    assert!(r.out.contains("its test script"), "the package's test script didn't run:\n{}", r.out);
    assert_eq!(std::fs::read_to_string(&runs).unwrap_or_default(), "run\n", "the package's tests didn't run exactly once:\n{}", r.out);
}


/// A package's own test script failing inside the build: `ci verify` says its tests failed, not that it failed to build.
#[test]
fn ci_verify_says_a_failing_test_script_is_a_test_failure() {
    let h = one_package(json!({ "build": "node -e \"0\"", "test": "node -e \"process.exit(1)\"" }), &[]);
    let r = h.run("ci verify");
    assert!(!r.ok, "ci verify passed:\n{}", r.out);
    assert!(r.out.contains("error: tests failed in packages/lib · its test script"), "{}", r.out);
}
