//! `.bitignore` / `.gitignore` / `ignoredFiles` (e2e/harmony/bit-ignore.e2e.ts): which files of a component's
//! directory are part of the component.
//!
//! Translation notes:
//! - `getComponentFiles(id)`: the `files` fragment of `bit show <id> --json`.
//! - `workspaceJsonc.addKeyValToWorkspace('ignoredFiles', [...])`: the key under `teambit.workspace/workspace`.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn files(h: &Helper, id: &str) -> Vec<String> {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "files")
        .and_then(|f| f["json"].as_array().cloned())
        .unwrap_or_else(|| panic!("no files fragment: {show}"))
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

fn setup() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h
}

fn has(files: &[String], f: &str) -> bool {
    files.iter().any(|x| x == f)
}

/// adding .bitignore in a comp dir › should respect the .bitignore file and ignore according to the pattern
#[test]
fn bitignore_in_the_component_dir() {
    let h = setup();
    h.write("comp1/.bitignore", "*.json");
    h.write("comp1/hello.json", r#"{"hello": "world"}"#);
    let f = files(&h, "comp1");
    assert!(has(&f, ".bitignore"), "{f:?}");
    assert!(!has(&f, "hello.json"), "{f:?}");
    assert!(has(&f, "index.js"), "{f:?}");
}

/// adding .bitignore in the root dir › should respect the .bitignore file and ignore according to the pattern
#[test]
fn bitignore_in_the_root_dir() {
    let h = setup();
    h.write(".bitignore", "*.json");
    h.write("comp1/hello.json", r#"{"hello": "world"}"#);
    let f = files(&h, "comp1");
    assert!(!has(&f, "hello.json"), "{f:?}");
    assert!(has(&f, "index.js"), "{f:?}");
}

/// adding .gitignore and an empty .bitignore in the root dir › should only consider the .bitignore and ignore the
/// .gitignore file
#[test]
fn an_empty_root_bitignore_overrides_the_root_gitignore() {
    let h = setup();
    h.write(".gitignore", "*.json");
    h.write(".bitignore", "");
    h.write("comp1/hello.json", r#"{"hello": "world"}"#);
    let f = files(&h, "comp1");
    assert!(has(&f, "hello.json"), "{f:?}");
}

/// adding only .gitignore in the component dir › should consider the .gitignore, ignore the patterns in it, but
/// track this .gitignore file
#[test]
fn gitignore_in_the_component_dir() {
    let h = setup();
    h.write("comp1/.gitignore", "*.json");
    h.write("comp1/hello.json", r#"{"hello": "world"}"#);
    let f = files(&h, "comp1");
    assert!(has(&f, ".gitignore"), "{f:?}");
    assert!(!has(&f, "hello.json"), "{f:?}");
}

/// using ignoredFiles config in workspace.jsonc › should ignore files matching the configured patterns
#[test]
fn ignored_files_in_workspace_jsonc() {
    let h = setup();
    let p = "workspace.jsonc";
    let text = h.read(p);
    let marker = "\"teambit.workspace/workspace\": {";
    assert!(text.contains(marker), "{text}");
    h.write(
        p,
        &text.replacen(
            marker,
            &format!("{marker}\n    \"ignoredFiles\": [\"hello.json\"],"),
            1,
        ),
    );
    h.write("comp1/hello.json", r#"{"hello": "world"}"#);
    let f = files(&h, "comp1");
    assert!(!has(&f, "hello.json"), "{f:?}");
    assert!(has(&f, "index.js"), "{f:?}");
}

/// adding .gitignore and .bitignore in the component dir › .bitignore should take precedence
#[test]
fn component_bitignore_takes_precedence_over_its_gitignore() {
    let h = setup();
    h.write("comp1/.bitignore", "");
    h.write("comp1/.gitignore", "*.json");
    h.write("comp1/hello.json", r#"{"hello": "world"}"#);
    let f = files(&h, "comp1");
    assert!(has(&f, ".gitignore"), "{f:?}");
    assert!(has(&f, "hello.json"), "{f:?}");
}
