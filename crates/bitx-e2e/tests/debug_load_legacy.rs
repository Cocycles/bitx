//! `bit debug-load` (e2e/harmony/debug-load.e2e.ts): how a component loads — load stages, extension sources, its
//! env and where the env came from, load issues — in human and JSON output.
//!
//! Translation notes:
//! - The cases keep legacy's assertions: the four section titles and the variants attribution in the human output
//!   (that output *is* the feature), the JSON fields. bitx's load stages are its own (`workspace.get` and what it
//!   reads); having no component cache, its `componentsCache` attribute says "none".
//! - `addExtensionToVariant('comp1', 'teambit.react/react')`: the variant in workspace.jsonc.

#[allow(unused_imports)]
use crate::common;

use common::*;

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

/// `workspaceJsonc.read()`.
fn workspace_jsonc(h: &Helper) -> Value {
    let s = h.read("workspace.jsonc");
    serde_json::from_str(&strip_jsonc(&s)).unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"))
}

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v = workspace_jsonc(h);
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `addExtensionToVariant(variant, ext, {})`.
fn add_to_variant(h: &Helper, variant: &str, ext: &str, config: Value) {
    edit_workspace_jsonc(h, |v| {
        if !v["teambit.workspace/variants"].is_object() {
            v["teambit.workspace/variants"] = json!({});
        }
        if !v["teambit.workspace/variants"][variant].is_object() {
            v["teambit.workspace/variants"][variant] = json!({});
        }
        v["teambit.workspace/variants"][variant][ext] = config;
    });
}

/// component with an env set via workspace variants (`reInitWorkspace`, `populateComponents(1)`, the react env by
/// variant, `install`).
fn setup() -> Helper {
    let h = Helper::new();
    h.populate(1);
    add_to_variant(&h, "comp1", "teambit.react/react", json!({}));
    h.bit("install");
    h
}

fn debug_load_json(h: &Helper) -> Value {
    let out = h.bit("debug-load comp1 --json");
    serde_json::from_str(&out[out.find('{').unwrap_or(0)..])
        .unwrap_or_else(|e| panic!("{e}\n{out}"))
}

/// human output › should print all four sections
#[test]
fn human_output_prints_all_four_sections() {
    let h = setup();
    let out = h.bit("debug-load comp1");
    for s in [
        "load stages",
        "extension sources",
        "environment",
        "load issues",
    ] {
        assert!(out.contains(s), "{s}: {out}");
    }
}

/// human output › should attribute the env to the variants source
#[test]
fn human_output_attributes_the_env_to_variants() {
    let h = setup();
    let out = h.bit("debug-load comp1");
    assert!(out.contains("teambit.react/react"), "{out}");
    assert!(out.contains("WorkspaceVariants"), "{out}");
}

/// human output › should show load stages with cache info
#[test]
fn human_output_shows_load_stages_with_cache_info() {
    let h = setup();
    let out = h.bit("debug-load comp1");
    assert!(out.contains("workspace.get"), "{out}");
    assert!(out.contains("componentsCache"), "{out}");
}

/// json output › should emit a valid trace tree with durations
#[test]
fn json_output_has_a_trace_tree_with_durations() {
    let h = setup();
    let v = debug_load_json(&h);
    assert_eq!(v["trace"]["name"], "debug-load", "{v}");
    assert!(v["trace"]["durationMs"].is_number(), "{v}");
    assert!(v["trace"]["children"].is_array(), "{v}");
}

/// json output › should emit extension sources, env resolution and issues
#[test]
fn json_output_has_extension_sources_env_and_issues() {
    let h = setup();
    let v = debug_load_json(&h);
    assert!(v["extensionSources"].is_array(), "{v}");
    assert!(
        v["envId"]
            .as_str()
            .unwrap_or_default()
            .contains("teambit.react/react"),
        "{v}"
    );
    assert_eq!(v["envOrigin"], "WorkspaceVariants", "{v}");
    assert!(v["issues"].is_array(), "{v}");
}

/// unknown component id › should fail with a clear error and no stack trace
#[test]
fn unknown_component_id_fails_clearly() {
    let h = setup();
    let out = h.fails("debug-load no/such-component");
    assert!(
        out.contains("unable to find \"no/such-component\" in the workspace"),
        "{out}"
    );
}
