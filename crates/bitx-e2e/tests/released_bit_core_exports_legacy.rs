//! Released binary: bit-core aspects type-check from dist, not source (e2e/harmony/released-bit-core-exports.e2e.ts):
//! a component importing `@teambit/application`, with the `bitdev.react/react-env@6.0.20` env, builds (compiler
//! task) without TypeScript errors from bit's own sources.
//!
//! Translation notes: legacy runs this only against a released binary (`E2E_RELEASED_BINARY`). The env and Bit's
//! core aspect packages come from the bit.cloud registry, which these tests never contact: ignored "needs". Legacy's
//! `build comp1 --tasks teambit.compilation/compiler` = `bitx build comp1` (bitx's build is the compile, isolated);
//! "not 'has failed' / 'error TS'" = the build exits 0 and prints no `error TS`. Not run with `--ignored` (it would
//! contact bit.cloud).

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

/// 'bit build (TypescriptCompile) should not fail from type-checking @teambit/application'
#[test]
#[ignore = "needs: bit.cloud registry (bitdev.react/react-env@6.0.20 and @teambit/application); legacy gates it to released binaries"]
fn build_does_not_fail_type_checking_a_bit_core_aspect() {
    let h = Helper::with_remote(R);
    edit_workspace_jsonc(&h, |v| {
        v["teambit.workspace/workspace"]["resolveAspectsFromNodeModules"] = json!(true);
        v["teambit.workspace/workspace"]["resolveEnvsFromRoots"] = json!(true);
        v[DR]["rootComponents"] = json!(true);
    });
    h.write(
        "comp1/index.ts",
        "import { ApplicationAspect } from '@teambit/application';\n\nexport function comp1(): string {\n  return ApplicationAspect.id;\n}\n",
    );
    h.bit("add comp1");
    h.bit("env set comp1 bitdev.react/react-env@6.0.20");
    h.bit("install");
    let r = h.run("build comp1");
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("error TS"), "{}", r.out);
}
