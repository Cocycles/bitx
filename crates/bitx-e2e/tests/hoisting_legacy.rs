//! Hoisting with pnpm's hoisted node linker (e2e/harmony/dependencies/hoisting.e2e.ts): a workspace component whose
//! package is named like a registry package (`once`) that a dependency (`map-limit`) depends on. Assertions are on
//! node_modules.
//!
//! Translation notes:
//! - `addKeyValToDependencyResolver(key, val)` / `workspaceJsonc.addKeyValToDependencyResolver('policy', ..)`: the key
//!   written into workspace.jsonc (parsed with comments stripped); `policy` is replaced whole, as legacy's helper does.
//! - `addExtensionToVariant('comp1', 'teambit.pkg/pkg', { packageJson: { name: 'once' } })`: the variant entry.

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

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// The describe's `before`.
fn hoisted_ws() -> Helper {
    let h = Helper::with_remote(R);
    edit_workspace_jsonc(&h, |v| v[DR]["rootComponents"] = json!(true));
    edit_workspace_jsonc(&h, |v| v[DR]["nodeLinker"] = json!("hoisted"));
    h.populate_in(R, 1);
    edit_workspace_jsonc(
        &h,
        |v| {
            v["teambit.workspace/variants"] =
                json!({ "comp1": { "teambit.pkg/pkg": { "packageJson": { "name": "once" } } } })
        },
    );
    // map-limit has "once" in its dependencies
    edit_workspace_jsonc(&h, |v| {
        v[DR]["policy"] = json!({ "dependencies": { "map-limit": "0.0.1" } })
    });
    h.bit("install");
    h
}

/// 'pnpm with hoisted node linker, when there is a dependency that has the same name as a workspace component' >
/// 'should not override the linked local component with a dependency from the registry'
#[test]
fn local_component_not_overridden_by_registry_package() {
    let h = hoisted_ws();
    // the "once" from the registry doesn't have a dist directory
    assert!(h.path("node_modules/once/dist").exists());
}

/// … > "should nest the dependency from the registry into the dependent package's node_modules"
#[test]
fn registry_package_nested_under_dependent() {
    let h = hoisted_ws();
    assert!(h
        .path("node_modules/map-limit/node_modules/once/package.json")
        .exists());
}
