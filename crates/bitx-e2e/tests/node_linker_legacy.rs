//! Installing with a non-default pnpm nodeLinker (e2e/harmony/node-linker.e2e.ts): `nodeLinker: "hoisted"` gives a
//! flat `node_modules` (the package is a real directory there), `"isolated"` symlinks it into a virtual store.
//!
//! Translation notes: `addKeyValToDependencyResolver('nodeLinker', …)` writes the key into the parsed
//! workspace.jsonc. The isolated case's realpath is matched like legacy: a `.pnpm` or `links` path segment (a
//! project-local or a global virtual store). Pnpm-with-hoisted-linker and workspace components is covered by
//! hoisting_legacy.rs.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;

const DR: &str = "teambit.dependencies/dependency-resolver";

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

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

fn install_with_linker(linker: &str) -> Helper {
    let h = Helper::new();
    edit_workspace_jsonc(&h, |v| v[DR]["nodeLinker"] = json!(linker));
    h.bit("install is-positive");
    h
}

/// 'setting nodeLinker to "hoisted"' > 'should create a hoisted node_modules'
#[test]
fn hoisted_creates_a_hoisted_node_modules() {
    let h = install_with_linker("hoisted");
    let dep = h.path("node_modules/is-positive");
    assert_eq!(
        fs::canonicalize(&dep).unwrap(),
        fs::canonicalize(&h.ws)
            .unwrap()
            .join("node_modules/is-positive")
    );
    assert!(!fs::symlink_metadata(&dep).unwrap().file_type().is_symlink());
}

/// 'setting nodeLinker to "isolated"' > 'should symlink into the virtual store rather than hoisting'
#[test]
fn isolated_symlinks_into_the_virtual_store() {
    let h = install_with_linker("isolated");
    let real = fs::canonicalize(h.path("node_modules/is-positive")).unwrap();
    let segs: Vec<String> = real
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    assert!(
        segs.iter().any(|s| s == ".pnpm" || s == "links"),
        "not in a virtual store: {}",
        real.display()
    );
}
