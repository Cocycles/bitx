//! The compile extension (e2e/harmony/compile.e2e.ts): `bit compile` writing dists (and source maps) into the
//! components' packages in node_modules, non-compilable files copied to the dists, imported components compiled,
//! compile by directory path, and a component whose env has no compiler. Assertions are on state: files in
//! node_modules, `status --json`, Version objects (`cat-component`), exit codes.
//!
//! Not covered elsewhere: install_and_compile_legacy.rs is e2e/harmony/install-and-compile.e2e.ts, a different suite.
//!
//! Translation notes:
//! - Legacy's e2e workspaces are initialized with `bit init --no-package-json`; the harness's `init --bitmap` writes a
//!   `package.json` with `"type": "module"`, which makes `node app.js` (a CommonJS fixture) fail. It's removed first.
//! - `populateComponentsTS(n)`: `compN/index.ts` (comp1 imports comp2 … by package name), added from the last one,
//!   linked, an `app.js` requiring comp1, then compiled.
//! - `bit capsule list` / `getCapsuleOfComponent`: bitx has no local capsules, so those cases are `by design`. The
//!   builder artifacts saved on tag are there: a file scope's components are built on tag (bitx's local pipeline).
//! - "N component(s) tagged" (console): the Version objects of the tagged components.
//! - compile by directory path, "1/1" / "2/2" (console): the dists written are exactly those of the components
//!   given (all dists are removed before each compile).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const EMPTY_ENV: &str = "teambit.harmony/empty-env";

// ---------------------------------------------------------------- helpers

fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// `workspaceJsonc.setVariant(undefined, variant, config)`.
fn set_variant(h: &Helper, variant: &str, config: Value) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    v["teambit.workspace/variants"][variant] = config;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `bit init --no-package-json`: the workspace without the package.json init wrote.
fn no_package_json(h: &Helper) {
    let _ = std::fs::remove_file(h.path("package.json"));
}

/// `setWorkspaceWithRemoteScope()` + `addExtensionToVariant('*', 'teambit.harmony/node')` (when `node`).
fn ws(scope: &str, node: bool) -> Helper {
    let h = if scope == R {
        Helper::with_remote(R)
    } else {
        Helper::new_with_scope(scope)
    };
    if scope != R {
        h.remote(R);
    }
    no_package_json(&h);
    if node {
        set_variant(&h, "*", json!({"teambit.harmony/node": {}}));
    }
    h
}

/// `fixtures.populateComponentsTS(n)`: the app's expected output.
fn populate_ts(h: &Helper, scope: &str, n: usize) -> String {
    for i in 1..=n {
        let body = if i == n {
            format!("export default () => 'comp{i}';")
        } else {
            let next = i + 1;
            format!("import comp{next} from '@{scope}/comp{next}';\nexport default () => 'comp{i} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.ts"), &body);
    }
    for i in (1..=n).rev() {
        h.bit(&format!("add comp{i}"));
    }
    h.bit("link");
    h.write(
        "app.js",
        &format!("const comp1 = require('@{scope}/comp1').default;\nconsole.log(comp1())"),
    );
    h.bit("compile");
    (1..=n)
        .map(|i| format!("comp{i}"))
        .collect::<Vec<_>>()
        .join(" and ")
}

fn dist(name: &str) -> String {
    format!("node_modules/@{R}/{name}/dist")
}

fn node(h: &Helper, file: &str) -> String {
    let out = std::process::Command::new("node")
        .arg(file)
        .current_dir(&h.ws)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node {file}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// `expectStatusToBeClean()`: every section of legacy's `status --json` empty.
fn assert_status_clean(h: &Helper) {
    let s = h.status();
    for k in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "unavailableOnMain",
        "importPendingComponents",
        "autoTagPendingComponents",
        "invalidComponents",
        "locallySoftRemoved",
        "remotelySoftRemoved",
        "outdatedComponents",
        "mergePendingComponents",
        "componentsDuringMergeState",
        "softTaggedComponents",
        "snappedComponents",
        "componentsWithIssues",
    ] {
        assert!(
            s[k].as_array().is_none_or(|a| a.is_empty()),
            "status {k} not empty: {s}"
        );
    }
}

/// The builder's compiler-task artifact files of `id`'s Version (`cat-component id`).
fn compiler_artifact_files(h: &Helper, id: &str) -> Vec<String> {
    let comp = h.json(&format!("cat-component {id}"));
    let builder = comp["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["name"] == "teambit.pipelines/builder")
        .cloned()
        .unwrap_or(Value::Null);
    builder["data"]["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["task"]["id"] == "teambit.compilation/compiler")
        .flat_map(|a| a["files"].as_array().cloned().unwrap_or_default())
        .filter_map(|f| f["relativePath"].as_str().map(str::to_string))
        .collect()
}

/// workspace with a new compile extension: 3 TS components, compiled.
fn compile_ws() -> (Helper, String) {
    let h = ws(R, true);
    let app = populate_ts(&h, R, 3);
    (h, app)
}

/// … tag the components › export and import to another scope.
fn exported_and_imported() -> (Helper, Helper) {
    let (a, _) = compile_ws();
    a.bit("tag");
    a.bit("export");
    let b = a.another_workspace("ws2", R);
    no_package_json(&b);
    b.bit(&format!("import {R}/*"));
    (a, b)
}

// ---------------------------------------------------------------- workspace with a new compile extension

/// … › compile from the cmd › should not create a capsule as it is not needed for development
#[test]
#[ignore = "by design: bitx has no local capsules (no `bit capsule list`)"]
fn compile_does_not_create_a_capsule() {
    let (h, _) = compile_ws();
    h.bit("compile");
    let capsules = h.json("capsule list");
    assert!(capsules["capsules"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| !c.as_str().unwrap().contains("comp1")));
}

/// … › compile from the cmd › should write the dists files inside the node-modules of the component
#[test]
fn compile_writes_dists_into_node_modules() {
    let (h, _) = compile_ws();
    h.bit("compile");
    assert!(h.path(&dist("comp1")).is_dir());
    assert!(h.path(&format!("{}/index.js", dist("comp1"))).is_file());
    assert!(
        h.path(&format!("{}/index.js.map", dist("comp1"))).is_file(),
        "the source map"
    );
}

/// (bitx) a dist file gone since the last compile (a legacy install or compile rewrote node_modules/<package>) is
/// written again: unchanged sources aren't "up to date" while their output is missing
#[test]
fn a_missing_dist_file_is_compiled_again() {
    let (h, _) = compile_ws();
    h.bit("compile");
    let out = h.path(&format!("{}/index.js", dist("comp1")));
    std::fs::remove_file(&out).unwrap();
    h.bit("compile");
    assert!(out.is_file(), "compile left comp1's dist/index.js missing");
}

/// … › compile from the cmd › the app should work
#[test]
fn compile_the_app_works() {
    let (h, app) = compile_ws();
    h.bit("compile");
    assert!(node(&h, "app.js").contains(&app));
}

/// … › tag the components › should write dists files inside the capsule as it is needed for release
#[test]
#[ignore = "by design: bitx has no local capsules (its local build runs in the workspace, not in capsules)"]
fn tag_writes_dists_into_the_capsule() {
    let (h, _) = compile_ws();
    h.bit("tag");
    h.bit("capsule list");
}

/// … › tag the components › should delete previous capsules before the tag
#[test]
#[ignore = "by design: bitx has no local capsules"]
fn tag_deletes_previous_capsules() {
    let (h, _) = compile_ws();
    h.bit("tag");
    h.bit("capsule list");
}

/// … › tag the components › should save the dists in the objects
#[test]
fn tag_saves_the_dists_in_the_objects() {
    let (h, _) = compile_ws();
    h.bit("tag");
    let files = compiler_artifact_files(&h, "comp2@latest");
    assert!(files.contains(&"dist/index.js".to_string()), "{files:?}");
    assert!(files.contains(&"dist/index.d.ts".to_string()), "{files:?}");
}

/// … › export and import to another scope › should not show the component as modified
#[test]
fn imported_components_status_is_clean() {
    let (_a, b) = exported_and_imported();
    assert_status_clean(&b);
}

/// … › export and import to another scope › should save the artifacts and package.json on node_modules
#[test]
fn imported_components_have_dists_and_package_json() {
    let (_a, b) = exported_and_imported();
    assert!(b.path(&format!("{}/index.js", dist("comp1"))).is_file());
    assert!(b
        .path(&format!("node_modules/@{R}/comp1/package.json"))
        .is_file());
}

/// … › running compile on the imported component › should generate dists also after deleting the dists
#[test]
fn compile_regenerates_deleted_dists_of_an_imported_component() {
    let (_a, b) = exported_and_imported();
    b.remove(&dist("comp1"));
    b.bit("compile");
    assert!(b.path(&dist("comp1")).is_dir());
    assert!(b.path(&format!("{}/index.js", dist("comp1"))).is_file());
}

/// add another component that does not need any compilation (`bar` with `propagate: false`, no env config).
fn with_uncompiled_bar() -> Helper {
    let (h, _) = compile_ws();
    h.write("bar/foo.js", "");
    h.bit("add bar");
    set_variant(&h, "bar", json!({"propagate": false}));
    h.bit("tag");
    h
}

/// … add another component that does not need any compilation › should be able to tag
#[test]
fn tag_with_a_component_without_compilation() {
    let h = with_uncompiled_bar();
    for name in ["comp1", "comp2", "comp3", "bar"] {
        let comp = h.json(&format!("cat-component {name}"));
        assert!(
            comp["versions"]["0.0.1"].is_string(),
            "{name} tagged: {comp}"
        );
    }
}

/// … add another component that does not need any compilation › should still save the dists on the component with
/// the compiler
#[test]
fn tag_still_saves_the_dists_of_the_compiled_component() {
    let h = with_uncompiled_bar();
    let files = compiler_artifact_files(&h, "comp3@latest");
    assert!(files.contains(&"dist/index.js".to_string()), "{files:?}");
}

// ---------------------------------------------------------------- unsupported compiler files

fn with_unsupported_files() -> Helper {
    let h = ws(R, true);
    populate_ts(&h, R, 1);
    h.write("comp1/style.css", "h1{}");
    h.write("comp1/types.d.ts", "export const myField: number");
    h.bit("compile");
    h
}

/// component with unsupported compiler files › should copy non-supported files to the dists
#[test]
fn compile_copies_non_supported_files_to_the_dists() {
    let h = with_unsupported_files();
    let d = dist("comp1");
    assert!(h.path(&d).is_dir());
    assert!(h.path(&format!("{d}/index.js")).is_file());
    assert!(h.path(&format!("{d}/style.css")).is_file());
    assert!(h.path(&format!("{d}/types.d.ts")).is_file());
    assert_eq!(h.read(&format!("{d}/style.css")), "h1{}");
}

/// component with unsupported compiler files › tag the components › should copy unsupported files inside the capsule
#[test]
#[ignore = "by design: bitx has no local capsules (its local build runs in the workspace, not in capsules)"]
fn tag_copies_unsupported_files_into_the_capsule() {
    let h = with_unsupported_files();
    h.bit("tag");
    h.bit("capsule list");
}

// ---------------------------------------------------------------- nested directories

/// component with nested directories › the sourceMap should include the path to the nested dir properly
#[test]
fn source_map_of_a_nested_file_includes_its_dir() {
    let h = ws("my-scope", false);
    populate_ts(&h, R, 1);
    h.write("comp1/nested/foo.ts", "");
    h.bit("compile");
    let map: Value =
        serde_json::from_str(&h.read("node_modules/@my-scope/comp1/dist/nested/foo.js.map"))
            .unwrap();
    assert_eq!(map["sources"], json!(["nested/foo.ts"]), "{map}");
}

// ---------------------------------------------------------------- compile by directory path

fn moved_ws() -> Helper {
    let h = ws(R, false);
    populate_ts(&h, R, 3);
    h.bit("move comp1 nested/comp1");
    h.bit("move comp2 nested/comp2");
    h
}

fn dists_after(h: &Helper, args: &str) -> Vec<String> {
    for i in 1..=3 {
        let _ = std::fs::remove_dir_all(h.path(&dist(&format!("comp{i}"))));
    }
    h.bit(&format!("compile {args}"));
    (1..=3)
        .map(|i| format!("comp{i}"))
        .filter(|c| h.path(&format!("{}/index.js", dist(c))).is_file())
        .collect()
}

/// compile by directory path › should compile a component when given its rootDir path
#[test]
fn compile_by_root_dir_path() {
    let h = moved_ws();
    assert_eq!(dists_after(&h, "nested/comp1"), ["comp1"]);
}

/// compile by directory path › should compile when mixing directory path and component id
#[test]
fn compile_by_dir_path_and_id() {
    let h = moved_ws();
    assert_eq!(
        dists_after(&h, &format!("nested/comp1 {R}/comp3")),
        ["comp1", "comp3"]
    );
}

/// compile by directory path › should compile when path has ./ prefix
#[test]
fn compile_by_dot_slash_dir_path() {
    let h = moved_ws();
    assert_eq!(dists_after(&h, "./nested/comp1"), ["comp1"]);
}

// ---------------------------------------------------------------- env without a compiler

/// a component whose env provides no compiler › should say the component was not compiled and why, and not report
/// a successful compilation
#[test]
fn env_without_a_compiler_is_reported() {
    let h = Helper::with_remote(R);
    no_package_json(&h);
    h.populate_in(R, 1);
    h.bit(&format!("env set comp1 {EMPTY_ENV}"));
    let out = h.bit("compile");
    assert!(!h.path(&dist("comp1")).exists());
    assert!(out.contains("comp1"), "{out}");
    assert!(out.contains("not compiled"), "{out}");
    assert!(out.contains(EMPTY_ENV), "{out}");
    assert!(!out.contains("compiled successfully"), "{out}");
    assert!(out.contains("nothing was compiled"), "{out}");
}
