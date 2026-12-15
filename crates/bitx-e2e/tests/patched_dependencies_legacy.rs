//! Patched dependencies (e2e/harmony/patched-dependencies.e2e.ts): `patchedDependencies` paths are relative to the
//! workspace root; the patch is applied in the workspace install and must survive the capsule install of a build,
//! which runs from another root. Assertions are on the installed package's files.
//!
//! Translation notes:
//! - `addKeyValToDependencyResolver('patchedDependencies', ..)`: the key written into workspace.jsonc (parsed with
//!   comments stripped).
//! - `command.build()` + `getCapsuleOfComponent('comp1')`: `bitx build` builds each component in its own directory
//!   under `build/` (`build/comp1`, the capsule; `build/`, the capsules root). Legacy asserts on
//!   `<capsules root>/node_modules/is-positive` because that is what the capsule resolves ("the component capsule
//!   reaches them by walking up"); here the asserted file is the `is-positive` the capsule resolves the same way, by
//!   Node's lookup from `build/comp1` up (`build/comp1/node_modules`, then `build/node_modules`).

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::path::PathBuf;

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

/// The patch of `is-positive`'s index.js (a `// patched` line after the first), built from the installed file.
fn patch_for(contents: &str) -> String {
    let trailing = contents.ends_with('\n');
    let body = if trailing {
        &contents[..contents.len() - 1]
    } else {
        contents
    };
    let lines: Vec<&str> = body.split('\n').collect();
    let mut out = vec![
        "diff --git a/index.js b/index.js".to_string(),
        "--- a/index.js".to_string(),
        "+++ b/index.js".to_string(),
        format!("@@ -1,{} +1,{} @@", lines.len(), lines.len() + 1),
        format!(" {}", lines[0]),
        "+// patched".to_string(),
    ];
    out.extend(lines[1..].iter().map(|l| format!(" {l}")));
    out.push(if trailing {
        String::new()
    } else {
        "\\ No newline at end of file".to_string()
    });
    out.join("\n")
}

/// The describe's `before`: comp1 requires is-positive, `install is-positive@1.0.0`, a patch for it configured by a
/// workspace-relative path, `install`.
fn patched_ws() -> Helper {
    let h = Helper::new();
    h.populate(1);
    // the capsule only installs what the component depends on
    h.write(
        "comp1/index.js",
        "const isPositive = require('is-positive');\nmodule.exports = isPositive;\n",
    );
    h.bit("install is-positive@1.0.0");
    let contents = h.read("node_modules/is-positive/index.js");
    h.write("patches/is-positive.patch", &patch_for(&contents));
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    v[DR]["patchedDependencies"] = json!({ "is-positive@1.0.0": "patches/is-positive.patch" });
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
    h.bit("install");
    h
}

/// 'patched dependencies' > 'a patch configured with a workspace-relative path' > 'should apply the patch in the
/// workspace'
#[test]
#[ignore = "bitx missing: patchedDependencies (install ignores it: \"already up to date\", and with --force node_modules/is-positive/index.js stays unpatched)"]
fn patch_applied_in_workspace() {
    let h = patched_ws();
    assert!(h
        .read("node_modules/is-positive/index.js")
        .contains("// patched"));
}

/// 'patched dependencies' > 'a patch configured with a workspace-relative path' > 'should apply the patch in the
/// capsule too'
#[test]
#[ignore = "bitx missing: patchedDependencies (neither the workspace install nor the build's capsule install applies it)"]
fn patch_applied_in_capsule() {
    let h = patched_ws();
    h.bit("build --dir build");
    let capsule = h.path("build/comp1");
    let resolved: Option<PathBuf> = capsule
        .ancestors()
        .take_while(|d| d.starts_with(&h.ws))
        .map(|d| d.join("node_modules/is-positive/index.js"))
        .find(|p| p.is_file());
    let resolved = resolved
        .unwrap_or_else(|| panic!("is-positive isn't resolvable from {}", capsule.display()));
    assert!(
        std::fs::read_to_string(&resolved)
            .unwrap()
            .contains("// patched"),
        "{}",
        resolved.display()
    );
}
