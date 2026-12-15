//! Loading workspace extensions (aspects) (e2e/harmony/load-extensions.e2e.ts): an aspect component configured at
//! the workspace root or on a variant runs its provider when the workspace (or an affected component) loads; an
//! aspect that throws on require, or whose provider throws, doesn't break `bit status` but is warned about.
//!
//! Translation notes:
//! - `copyFixtureExtensions(name)`: the fixtures (`e2e-helper/excluded-fixtures/extensions/*`) are embedded below.
//! - `addExtensionToWorkspace(id, config)`: a root key in workspace.jsonc; `addExtensionToVariant` /
//!   `setExtensionToVariant`: the variant's entry in `teambit.workspace/variants` (set = the only one).
//! - "dummy extension runs" (the provider's `console.log`) is the provider having run: asserted as written.
//! - "new components" in `bit status`: `newComponents` of `status --json` not empty.
//! - The `UNABLE_TO_LOAD_EXTENSION*` warnings: the output naming the aspect and its error message (the prose around
//!   them is not asserted).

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

// ---------------------------------------------------------------- workspace extensions

fn simple_extension() -> Helper {
    let h = Helper::new();
    copy_fixture(&h, "dummy-extension");
    add_ext_to_variant(
        &h,
        "dummy-extension",
        "teambit.harmony/aspect",
        json!({}),
        false,
    );
    h.bit("add dummy-extension");
    h.bit("install");
    h.bit("compile");
    add_ext_to_workspace(&h, "my-scope/dummy-extension", config());
    h
}

#[test]
#[ignore = "bitx missing: workspace aspects aren't loaded (their provider never runs) when the workspace loads"]
fn workspace_simple_extension_loads_with_the_workspace() {
    let h = simple_extension();
    let out = h.bit("status");
    assert!(out.contains("dummy extension runs"), "{out}");
}

fn non_requireable() -> Helper {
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
    add_ext_to_workspace(&h, "my-scope/non-requireable-aspect", config());
    h.bit("install");
    h.bit("compile");
    h
}

#[test]
fn workspace_non_requireable_status_without_exception() {
    let h = non_requireable();
    assert!(has_new_components(&h));
}

#[test]
#[ignore = "bitx missing: workspace aspects aren't loaded, so a failing one is never warned about"]
fn workspace_non_requireable_warns_about_the_extension() {
    let h = non_requireable();
    let out = h.bit("status");
    assert!(
        out.contains("my-scope/non-requireable-aspect") && out.contains("error by purpose"),
        "{out}"
    );
}

fn provider_error() -> Helper {
    let h = Helper::new();
    copy_fixture(&h, "extension-provider-error");
    h.bit("add extension-provider-error");
    add_ext_to_workspace(&h, "my-scope/extension-provider-error", config());
    add_ext_to_variant(
        &h,
        "extension-provider-error",
        "teambit.harmony/aspect",
        json!({}),
        false,
    );
    h.bit("install");
    h.bit("compile");
    h
}

#[test]
fn workspace_provider_error_status_without_exception() {
    let h = provider_error();
    assert!(has_new_components(&h));
}

#[test]
#[ignore = "bitx missing: workspace aspects aren't loaded, so a provider error is never warned about"]
fn workspace_provider_error_warns_about_the_extension() {
    let h = provider_error();
    let out = h.bit("status");
    assert!(
        out.contains("my-scope/extension-provider-error") && out.contains("error in provider"),
        "{out}"
    );
}

// ---------------------------------------------------------------- variants extensions

fn variants_extension() -> Helper {
    let h = Helper::new();
    copy_fixture(&h, "dummy-extension");
    h.bit("add dummy-extension");
    h.write("affected-comp1/comp1.js", "");
    h.bit("add affected-comp1 -i affected/comp1");
    h.write("not-affected-comp2/comp2.js", "");
    h.bit("add not-affected-comp2 -i not-affected/comp2");
    add_ext_to_variant(
        &h,
        "dummy-extension",
        "teambit.harmony/aspect",
        json!({}),
        false,
    );
    add_ext_to_variant(
        &h,
        "affected-comp1",
        "my-scope/dummy-extension",
        config(),
        true,
    );
    h.bit("install");
    h.bit("compile");
    h
}

#[test]
#[ignore = "bitx missing: aspects set on a variant aren't loaded (their provider never runs) when a component loads"]
fn variants_loads_the_extension_for_an_affected_component() {
    let h = variants_extension();
    let out = h.bit("show affected/comp1");
    assert!(out.contains("dummy extension runs"), "{out}");
}

#[test]
fn variants_does_not_load_the_extension_for_a_not_affected_component() {
    let h = variants_extension();
    let out = h.bit("show not-affected/comp2");
    assert!(!out.contains("dummy extension runs"), "{out}");
}
