//! Helpers shared by the ported `e2e/harmony/*` suites that edit workspace.jsonc and read `show --json` (each such
//! tests/<suite>_legacy.rs has `mod common; mod harmony_helpers;`).
#![allow(dead_code)]

use crate::common::*;

/// JSONC without `//` and `/* */` comments (strings kept).
pub fn strip_jsonc(s: &str) -> String {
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

/// workspace.jsonc parsed.
pub fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

pub fn write_workspace_jsonc(h: &Helper, v: &Value) {
    h.write("workspace.jsonc", &serde_json::to_string_pretty(v).unwrap());
}

/// `extensions.addExtensionToVariant(variant, ext, config)` (merged into an existing variant).
pub fn add_ext_to_variant(h: &Helper, variant: &str, ext: &str, config: Value) {
    let mut v = workspace_jsonc(h);
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][ext] = config;
    write_workspace_jsonc(h, &v);
}

/// `workspaceJsonc.addKeyValToDependencyResolver(key, val)`.
pub fn set_dependency_resolver(h: &Helper, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    v["teambit.dependencies/dependency-resolver"][key] = val;
    write_workspace_jsonc(h, &v);
}

/// The json of the `show --json` fragment titled `title` (Null when absent).
pub fn show_fragment(h: &Helper, id: &str, title: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == title)
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null)
}

/// `showAspectConfig(id, aspect)`: the aspect's entry in `show --json`'s configuration (Null when absent).
pub fn show_aspect_config(h: &Helper, id: &str, aspect: &str) -> Value {
    show_fragment(h, id, "configuration")
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == aspect)
        .cloned()
        .unwrap_or(Value::Null)
}

/// `bit cat-component <id>` parsed.
pub fn cat_component(h: &Helper, id: &str) -> Value {
    let out = h.bit(&format!("cat-component {id}"));
    serde_json::from_str(&out[out.find('{').unwrap()..])
        .unwrap_or_else(|e| panic!("cat-component {id}: {e}\n{out}"))
}

/// Every issue type in `status --json`.
pub fn issue_types(h: &Helper) -> Vec<String> {
    h.status()["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// `fixtures.populateComponents(n)` (rewired, compiled): comp1 -> … -> compN by package name, added, linked and
/// compiled.
pub fn populate_compiled(h: &Helper, scope: &str, n: usize) {
    h.populate_in(scope, n);
    h.bit("compile");
}

/// `installFromBitDevRegistry: false`: installs go to npm's registry directly, never through bit.cloud's (the e2e cases
/// must not contact bit.cloud).
pub fn no_bit_cloud(h: &Helper) {
    set_dependency_resolver(h, "installFromBitDevRegistry", json!(false));
}
