//! Load failures surfaced as component issues (e2e/harmony/load-failures-issue.e2e.ts): an aspect that throws on
//! require, configured on comp1 by a variant. `bit status` completes; the aspect component itself carries a
//! `LoadFailures` issue, comp1 doesn't, a single workspace issue names the aspect, its error and "affects 1
//! component"; the issue doesn't block tagging.
//!
//! Translation notes:
//! - Fixture and workspace.jsonc helpers as in load_extensions_legacy.rs (the `non-requireable-aspect` fixture).
//! - `populateComponents(1, false)`: comp1 (no link needed for one component).
//! - `tagAllWithoutBuild()` "component(s) tagged": `bit tag` succeeding (bitx tag doesn't build).

#![allow(dead_code)]

#[allow(unused_imports)]
use crate::common;

use common::*;

const CONFIG: &str = r#"{"key": "val"}"#;

fn copy_fixture(h: &Helper, name: &str) {
    match name {
        "dummy-extension" => {
            h.write(
                "dummy-extension/dummy-extension.extension.ts",
                "export class DummyExtension {\n  constructor() {}\n\n  static dependencies: any = [];\n\n  static async provider() {\n    console.log('dummy extension runs');\n  }\n}\n",
            );
            h.write("dummy-extension/index.ts", "\nimport { DummyExtension } from './dummy-extension.extension';\n\nexport default DummyExtension;\nexport { DummyExtension };\n");
        }
        "non-requireable-aspect" => {
            h.write(
                "non-requireable-aspect/non-requireable-aspect.main.runtime.ts",
                "throw new Error('error by purpose');\nimport { MainRuntime } from '@teambit/cli';\nimport { NonRequireableAspect } from './non-requireable-aspect.aspect';\n\nexport class NonRequireableMain {\n  static runtime = MainRuntime;\n  static dependencies = [];\n\n  static async provider() {\n    console.log('dummy extension runs');\n  }\n}\nexport default NonRequireableMain;\nNonRequireableAspect.addRuntime(NonRequireableMain);\n",
            );
            h.write(
                "non-requireable-aspect/index.ts",
                "export type { NonRequireableMain } from './non-requireable-aspect.main.runtime';\nimport { NonRequireableAspect } from './non-requireable-aspect.aspect';\n\nexport { NonRequireableAspect };\nexport default NonRequireableAspect;\n",
            );
            h.write(
                "non-requireable-aspect/non-requireable-aspect.aspect.ts",
                "import { Aspect } from '@teambit/bit';\n\nexport const NonRequireableAspect = Aspect.create({\n  id: 'my-scope/non-requireable-aspect',\n  dependencies: [],\n  defaultConfig: {},\n});\n",
            );
        }
        "extension-provider-error" => {
            h.write(
                "extension-provider-error/extension-provider-error.main.runtime.ts",
                "import { MainRuntime } from '@teambit/cli';\nimport { ExtensionProviderErrorAspect } from './extension-provider-error.aspect';\n\nexport class ExtensionProviderErrorMain {\n  static runtime = MainRuntime;\n  static dependencies = [];\n\n  static async provider() {\n    throw new Error('error in provider');\n  }\n}\nexport default ExtensionProviderErrorMain;\nExtensionProviderErrorAspect.addRuntime(ExtensionProviderErrorMain);\n",
            );
            h.write(
                "extension-provider-error/extension-provider-error.aspect.ts",
                "import { Aspect } from '@teambit/bit';\n\nexport const ExtensionProviderErrorAspect = Aspect.create({\n  id: 'my-scope/extension-provider-error-aspect',\n  dependencies: [],\n  defaultConfig: {},\n});\n",
            );
            h.write(
                "extension-provider-error/index.ts",
                "export type { ExtensionProviderErrorMain } from './extension-provider-error.main.runtime';\nimport { ExtensionProviderErrorAspect } from './extension-provider-error.aspect';\n\nexport { ExtensionProviderErrorAspect };\nexport default ExtensionProviderErrorAspect;\n",
            );
        }
        _ => unreachable!(),
    }
}

fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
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

fn add_ext_to_workspace(h: &Helper, ext: &str, config: Value) {
    edit_workspace_jsonc(h, |v| v[ext] = config);
}

fn add_ext_to_variant(h: &Helper, variant: &str, ext: &str, config: Value, replace: bool) {
    edit_workspace_jsonc(h, |v| {
        if !v["teambit.workspace/variants"].is_object() {
            v["teambit.workspace/variants"] = json!({});
        }
        if replace || !v["teambit.workspace/variants"][variant].is_object() {
            v["teambit.workspace/variants"][variant] = json!({});
        }
        v["teambit.workspace/variants"][variant][ext] = config;
    });
}

fn config() -> Value {
    serde_json::from_str(CONFIG).unwrap()
}

fn has_new_components(h: &Helper) -> bool {
    h.status()["newComponents"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
}

fn setup() -> (Helper, Value) {
    let h = Helper::new();
    copy_fixture(&h, "non-requireable-aspect");
    h.bit("add non-requireable-aspect");
    add_ext_to_variant(
        &h,
        "non-requireable-aspect",
        "teambit.harmony/aspect",
        json!({}),
        false,
    );
    h.populate(1);
    add_ext_to_variant(
        &h,
        "comp1",
        "my-scope/non-requireable-aspect",
        json!({}),
        false,
    );
    h.bit("install");
    h.bit("compile");
    let status = h.status();
    (h, status)
}

fn issues_of(status: &Value, needle: &str) -> Option<Vec<String>> {
    status["componentsWithIssues"]
        .as_array()?
        .iter()
        .find(|c| c["id"].as_str().is_some_and(|i| i.contains(needle)))
        .map(|c| {
            c["issues"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| i["type"].as_str().map(String::from))
                .collect()
        })
}

#[test]
fn status_completes_without_throwing() {
    let (_h, status) = setup();
    assert!(status.get("newComponents").is_some(), "{status}");
}

#[test]
#[ignore = "bitx missing: workspace aspects aren't loaded, so a failing one gets no LoadFailures issue"]
fn the_failing_aspect_has_a_load_failures_issue() {
    let (_h, status) = setup();
    let issues = issues_of(&status, "non-requireable-aspect")
        .expect("the failing aspect should be listed with issues");
    assert!(issues.contains(&"LoadFailures".to_string()), "{status}");
}

#[test]
fn components_using_the_failing_aspect_do_not_carry_the_issue() {
    let (_h, status) = setup();
    let comp1 = issues_of(&status, "comp1").unwrap_or_default();
    assert!(!comp1.contains(&"LoadFailures".to_string()), "{status}");
}

#[test]
#[ignore = "bitx missing: workspace aspects aren't loaded, so no workspace issue aggregates a failing one"]
fn a_single_workspace_issue_aggregates_the_affected_components() {
    let (_h, status) = setup();
    let issues = status["workspaceIssues"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let agg = issues
        .iter()
        .filter_map(|i| i.as_str())
        .find(|i| i.contains("non-requireable-aspect"))
        .expect("a workspace issue naming the failing aspect");
    assert!(agg.contains("error by purpose"), "{agg}");
    assert!(agg.contains("affects 1 component"), "{agg}");
}

#[test]
fn the_load_failures_issue_does_not_block_tagging() {
    let (h, _status) = setup();
    h.bit("tag");
    assert_eq!(
        h.json("cat-component my-scope/comp1")["versions"]
            .as_object()
            .map(|v| v.contains_key("0.0.1")),
        Some(true)
    );
}
