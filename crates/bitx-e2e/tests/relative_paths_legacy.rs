//! Components requiring each other by relative paths (e2e/harmony/relative-paths.e2e.ts): the
//! RelativeComponentsAuthored issue, `tag` blocked by it, `link --rewire` replacing the relative path by the package
//! path, then tagging, the `.bitmap` record, running the app, and importing into another workspace. Assertions are on
//! state: `status --json` issues, `.bitmap`, files, the app's output (`node app.js`), exit codes.
//!
//! Translation notes:
//! - `populateComponents(2, false)`: comp1 requires `../comp2` (not rewired), app.js requires `./comp1`, compiled.
//! - "should block bit tag" greps the console for the issue's description and `index.js -> "../comp2"
//!   (<remote>/comp2)`; here: `tag` fails, nothing is tagged, and the issue (type, file, import source, component id)
//!   is read from `status --json`.
//! - `link --rewire` (`linkAndRewire`): "should rewire successfully" asserts the rewritten file rather than the
//!   "rewired 1 components" message. The cases after it (status, tag,
//!   `.bitmap`, app, import) run with comp1's file written as the rewire writes it (`require('@<remote>/comp2')`),
//!   then `link`, so they still check everything that follows a rewire.
//! - "should allow tagging the component" ("2 component(s) tagged") is the tag's exit code and both components staged
//!   at 0.0.1.
//! - Legacy's e2e workspaces are made with `bit init --no-package-json`; bitx's `init` has no such flag and writes a
//!   `{"type": "module"}` package.json, which would make node treat the CJS fixtures (`require`, `module.exports`) as
//!   ESM. The workspaces' package.json is removed after init to match.
//! - `reInitWorkspace` + `addRemoteScope` + `importComponent('*')`: another workspace of the case, `import
//!   <remote>/*`.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote-scope";
const APP_OUTPUT: &str = "comp1 and comp2";

/// `populateComponents(2, false)` in a workspace with the remote `R`.
fn relative_setup() -> Helper {
    let h = Helper::with_remote(R);
    h.remove("package.json"); // legacy's e2e workspaces: `bit init --no-package-json`
    h.write(
        "comp1/index.js",
        "const comp2 = require('../comp2');\n\nmodule.exports = () => `comp1 and ${comp2()}`;",
    );
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    h.bit("add comp1");
    h.bit("add comp2");
    h.write(
        "app.js",
        "const comp1 = require('./comp1');\nconsole.log(comp1())",
    );
    h.bit("compile");
    h
}

/// comp1's file as `link --rewire` writes it (the relative path replaced by comp2's package), then `link`.
fn rewired_setup() -> Helper {
    let h = relative_setup();
    h.write("comp1/index.js", &format!("const comp2 = require('@{R}/comp2');\n\nmodule.exports = () => `comp1 and ${{comp2()}}`;"));
    h.bit("link");
    h
}

/// … › tagging the component: `compile` + `tagAllWithoutBuild`.
fn tagged_setup() -> Helper {
    let h = rewired_setup();
    h.bit("compile");
    h.bit("tag");
    h
}

fn node(dir: &std::path::Path, script: &str) -> String {
    let out = Command::new("node")
        .arg(script)
        .current_dir(dir)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "node {script} failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The issues `status --json` shows for `name` (any version / scope prefix).
fn issues_of(status: &Value, name: &str) -> Vec<Value> {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| {
            c["id"]
                .as_str()
                .is_some_and(|i| i.split('@').next().unwrap().rsplit('/').next() == Some(name))
        })
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .collect()
}

/// relative paths flow › adding directories and using relative-paths › bit status should show it as an invalid
/// component.
#[test]
fn status_shows_the_relative_path_issue() {
    let h = relative_setup();
    let status = h.status();
    assert_eq!(
        status["componentsWithIssues"]
            .as_array()
            .map_or(0, Vec::len),
        1,
        "{status}"
    );
    let issues = issues_of(&status, "comp1");
    assert!(
        issues
            .iter()
            .any(|i| i["type"] == "RelativeComponentsAuthored"),
        "comp1 has no RelativeComponentsAuthored: {status}"
    );
}

/// relative paths flow › adding directories and using relative-paths › should block bit tag (the tag fails and
/// nothing is tagged).
#[test]
fn tag_is_blocked_by_the_relative_path() {
    let h = relative_setup();
    h.fails("tag");
    let status = h.status();
    assert_eq!(
        status["stagedComponents"].as_array().map_or(0, Vec::len),
        0,
        "something was tagged: {status}"
    );
    assert_eq!(
        status["newComponents"].as_array().map_or(0, Vec::len),
        2,
        "{status}"
    );
}

/// relative paths flow › adding directories and using relative-paths › should block bit tag (the issue names the file
/// and the import: `index.js -> "../comp2" (<remote>/comp2)`). Legacy's `status --json` issue `data` is
/// `{ "index.js": [{ importSource: "../comp2", componentId: <remote>/comp2, relativePath }] }`; the tag's error prints
/// it as `index.js -> "../comp2" (<remote>/comp2)`.
#[test]
fn relative_path_issue_names_the_file_and_the_import() {
    let h = relative_setup();
    let out = h.fails("tag");
    assert!(
        out.contains(&format!("index.js -> \"../comp2\" ({R}/comp2)")),
        "tag error:\n{out}"
    );
    let status = h.status();
    let issue = issues_of(&status, "comp1")
        .into_iter()
        .find(|i| i["type"] == "RelativeComponentsAuthored")
        .unwrap_or_else(|| panic!("{status}"));
    let entries = issue["data"]["index.js"]
        .as_array()
        .unwrap_or_else(|| panic!("no index.js entry: {issue}"))
        .clone();
    assert!(
        entries
            .iter()
            .any(|e| e["importSource"] == "../comp2"
                && e["componentId"].to_string().contains("comp2")),
        "{issue}"
    );
}

/// … › replacing relative paths by module paths › should rewire successfully.
#[test]
fn link_rewire_replaces_the_relative_path() {
    let h = relative_setup();
    h.bit("link --rewire");
    let file = h.read("comp1/index.js");
    assert!(
        file.contains(&format!("require('@{R}/comp2')")),
        "not rewired:\n{file}"
    );
    assert!(!file.contains("../comp2"), "still relative:\n{file}");
    assert!(issues_of(&h.status(), "comp1").is_empty());
}

/// … › replacing relative paths by module paths › should not show the component as an invalid anymore.
#[test]
fn after_rewire_the_component_is_not_invalid() {
    let h = rewired_setup();
    let status = h.status();
    assert_eq!(
        status["invalidComponents"].as_array().map_or(0, Vec::len),
        0,
        "{status}"
    );
    assert!(
        !issues_of(&status, "comp1")
            .iter()
            .any(|i| i["type"] == "RelativeComponentsAuthored"),
        "{status}"
    );
}

/// … › tagging the component › should allow tagging the component.
#[test]
fn after_rewire_tag_succeeds() {
    let h = tagged_setup();
    let staged: Vec<String> = h.status()["stagedComponents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            e.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| e["id"].as_str().unwrap_or_default().to_string())
        })
        .collect();
    assert_eq!(staged.len(), 2, "{staged:?}");
    let bitmap = h.bitmap();
    assert_eq!(bitmap["comp1"]["version"], "0.0.1", "{bitmap}");
    assert_eq!(bitmap["comp2"]["version"], "0.0.1", "{bitmap}");
}

/// … › tagging the component › bitmap record should have rootDir and files relative to the rootDir.
#[test]
fn after_tag_the_bitmap_record_has_root_dir_and_relative_main_file() {
    let h = tagged_setup();
    let bitmap = h.bitmap();
    assert_eq!(bitmap["comp1"]["rootDir"], "comp1", "{bitmap}");
    assert_eq!(bitmap["comp1"]["mainFile"], "index.js", "{bitmap}");
}

/// … › tagging the component › app should work after rewiring.
#[test]
fn after_tag_the_app_works() {
    let h = tagged_setup();
    assert!(node(&h.ws, "app.js").contains(APP_OUTPUT));
}

/// `export`, then another workspace imports `<remote>/*`.
fn imported_setup() -> (Helper, Helper) {
    let h = tagged_setup();
    h.bit("export");
    let b = h.another_workspace("ws2", "my-scope");
    b.remove("package.json");
    b.bit(&format!("import {R}/*"));
    (h, b)
}

/// … › should work after importing to another workspace › should write the component files with the short dirs
/// (without rootDir).
#[test]
fn imported_files_are_written_in_the_short_dirs() {
    let (_h, b) = imported_setup();
    assert!(
        b.path(&format!("{R}/comp1/index.js")).is_file(),
        "no {R}/comp1/index.js; .bitmap: {}",
        b.bitmap()
    );
}

/// … › should work after importing to another workspace › should not generate link files.
#[test]
fn imported_components_have_no_link_files() {
    let (_h, b) = imported_setup();
    assert!(!b.path("components/comp1/comp2").exists());
    assert!(!b.path(&format!("{R}/comp1/comp2")).exists());
}

/// … › should work after importing to another workspace › app should work.
#[test]
fn imported_app_works() {
    let (_h, b) = imported_setup();
    b.write(
        "app.js",
        &format!("const comp1 = require('@{R}/comp1');\nconsole.log(comp1())"),
    );
    assert!(node(&b.ws, "app.js").contains(APP_OUTPUT));
}
