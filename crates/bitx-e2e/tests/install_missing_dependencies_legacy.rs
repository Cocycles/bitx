//! Installing missing dependencies (e2e/harmony/install-missing-dependencies.e2e.ts): `install --add-missing-deps`
//! adds the packages the workspace's components import but nobody declares to the workspace policy and installs
//! them; with `--skip-unavailable` a package the registry doesn't have is skipped. Assertions are on state:
//! node_modules and workspace.jsonc's policy.
//!
//! Translation notes:
//! - `createComponentBarFoo(content)` + `addComponentBarFoo`: `bar/foo.js` with `content`, `add bar -i bar/foo`.
//! - `tagAllWithoutBuild`: `tag` (bitx doesn't build locally). `reInitWorkspace` + `addRemoteScope`: a second
//!   workspace connected to the remote (`another_workspace`).
//! - `workspaceJsonc.read()`: workspace.jsonc parsed with comments stripped. `Object.keys(policy.dependencies)` eql
//!   `['is-even', 'is-odd']`: the policy's names, sorted (serde_json's map is ordered by key).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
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

fn policy_dep_names(h: &Helper) -> Vec<String> {
    let v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    let mut names: Vec<String> = v[DR]["policy"]["dependencies"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

// ---------------------------------------------------------------- when all packages exist

/// The describe's `before`: bar/foo (is-positive, @teambit/compiler) installed with `--add-missing-deps`, tagged,
/// exported; a new workspace imports it, adds comp1 (is-odd) and comp2 (comp1, is-even), drops node_modules and runs
/// `install --add-missing-deps`.
fn all_exist_ws() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", "const isPositive = require(\"is-positive\");const compiler = require(\"@teambit/compiler\")");
    h.bit("add bar -i bar/foo");
    h.bit("install --add-missing-deps");
    h.bit("tag");
    h.bit("export");

    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("import {R}/bar/foo"));
    h2.populate_in(R, 2);
    h2.write("comp1/index.js", "const isOdd = require(\"is-odd\")");
    h2.write(
        "comp2/index.js",
        &format!("const comp1 = require(\"@{R}/comp1\");const isEven = require(\"is-even\")"),
    );
    let _ = std::fs::remove_dir_all(h2.path("node_modules"));
    h2.bit("install --add-missing-deps");
    (h, h2)
}

/// 'install missing dependencies' > 'when all packages exist' > 'should install the missing peer dependencies to
/// node_modules'
#[test]
fn all_exist_missing_installed() {
    let (_owner, h) = all_exist_ws();
    assert!(h.path("node_modules/is-odd").exists());
    assert!(h.path("node_modules/is-even").exists());
}

/// 'install missing dependencies' > 'when all packages exist' > 'should add the missing peer dependencies to
/// workspace.jsonc'
#[test]
fn all_exist_missing_added_to_policy() {
    let (_owner, h) = all_exist_ws();
    assert_eq!(
        policy_dep_names(&h),
        vec!["is-even".to_string(), "is-odd".to_string()]
    );
}

// ---------------------------------------------------------------- skip unavailable packages

fn skip_unavailable_ws() -> Helper {
    let h = Helper::with_remote(R);
    h.write(
        "bar/foo.js",
        "const isPositive = require(\"is-positive\");const compiler = require(\"@teambit/compiler\");const bad = require(\"@teambit/i-do-not-exist\")",
    );
    h.bit("add bar -i bar/foo");
    h.bit("install --add-missing-deps --skip-unavailable");
    h
}

/// 'install missing dependencies' > 'skip unavailable packages' > 'should install the missing available
/// dependencies to node_modules'
#[test]
fn skip_unavailable_installs_available() {
    let h = skip_unavailable_ws();
    assert!(h.path("node_modules/is-positive").exists());
}

/// 'install missing dependencies' > 'skip unavailable packages' > 'should not install the unavailable packages'
#[test]
fn skip_unavailable_skips_unavailable() {
    let h = skip_unavailable_ws();
    assert!(!h.path("node_modules/@teambit/i-do-not-exist").exists());
}
