//! `*.preview.{ts,tsx,js,jsx}`: bitx's name for a composition file, next to legacy's `*.composition(s).*`, in both
//! workspace modes (the compositions aspect's dev files and its recorded compositions). A component without a
//! preview file records the dev patterns legacy does.
//!
//! A component's README.md is its docs when it has no `*.docs.*` file, in both modes too; a component with a docs
//! file, or without a README, records what legacy does.

use crate::common;

use common::Helper;
use serde_json::{json, Value};

const PREVIEW: &str = "import { menu } from './index';\nexport const FullMenu = () => menu();\n";

fn compositions_of(h: &Helper, id: &str) -> (Value, Value) {
    let show = h.json(&format!("show {id}"));
    let mut dev = Value::Null;
    let mut recorded = Value::Null;
    fn walk(v: &Value, dev: &mut Value, recorded: &mut Value) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if k == "devFiles" {
                        *dev = x["teambit.compositions/compositions"].clone();
                    }
                    if k == "compositions" && x.is_array() {
                        *recorded = x.clone();
                    }
                    walk(x, dev, recorded);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, dev, recorded)),
            _ => {}
        }
    }
    walk(&show, &mut dev, &mut recorded);
    (dev, recorded)
}

#[test]
fn manifest_mode_records_preview_files_as_compositions() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", r#"{ "name": "root", "private": true, "workspaces": ["packages/*"] }"#);
    h.write("packages/menu/package.json", r#"{ "name": "menu", "version": "1.0.0", "main": "index.ts" }"#);
    h.write("packages/menu/index.ts", "export const menu = () => 'cheese';\n");
    h.write("packages/menu/menu.preview.tsx", PREVIEW);
    // a Bit aspect's runtime file, not a preview
    h.write("packages/menu/menu.preview.runtime.tsx", "export const runtime = 1;\n");
    let (dev, recorded) = compositions_of(&h, "menu");
    assert_eq!(dev, json!(["menu.preview.tsx"]), "{dev}");
    assert_eq!(recorded, json!([{ "identifier": "FullMenu", "filepath": "menu.preview.tsx" }]), "{recorded}");
}

#[test]
fn bitmap_mode_records_preview_and_composition_files() {
    let h = Helper::new();
    h.write("menu/index.ts", "export const menu = () => 'cheese';\n");
    h.write("menu/menu.preview.tsx", PREVIEW);
    h.write("menu/menu.composition.tsx", "import { menu } from './index';\nexport const Plain = () => menu();\n");
    h.bit("add menu");
    let (dev, recorded) = compositions_of(&h, "menu");
    let mut dev: Vec<String> = serde_json::from_value(dev).unwrap();
    dev.sort();
    assert_eq!(dev, vec!["menu.composition.tsx", "menu.preview.tsx"]);
    let ids: Vec<&str> = recorded.as_array().unwrap().iter().filter_map(|c| c["identifier"].as_str()).collect();
    assert!(ids.contains(&"FullMenu") && ids.contains(&"Plain"), "{recorded}");
}

/// #240: compositions re-exported from another file are recorded in the tagged Version, under the composition file
/// that re-exports them, as legacy records them (its TypeScriptParser lists `export { X } from` and `export { X }`).
#[test]
fn re_exported_compositions_are_recorded_on_tag() {
    let h = Helper::new();
    h.write("demo/index.ts", "export const demo = 1;\n");
    h.write("demo/demo.composition.tsx", "export { Basic } from './basic-composition';\nimport { Other as Local } from './basic-composition';\nexport { Local as Renamed };\nexport * from './basic-composition';\n");
    h.write("demo/basic-composition.tsx", "export const Basic = () => 'demo';\nexport const Other = () => 'other';\n");
    h.bit("add demo");
    h.bit("tag -m demo");
    let cat = h.json("cat-component demo@latest");
    let mut recorded = Value::Null;
    fn walk(v: &Value, recorded: &mut Value) {
        match v {
            Value::Object(m) => m.iter().for_each(|(k, x)| {
                if k == "compositions" && x.is_array() {
                    *recorded = x.clone();
                }
                walk(x, recorded)
            }),
            Value::Array(a) => a.iter().for_each(|x| walk(x, recorded)),
            _ => {}
        }
    }
    walk(&cat, &mut recorded);
    assert_eq!(recorded, json!([{ "identifier": "Basic", "filepath": "demo.composition.tsx" }, { "identifier": "Renamed", "filepath": "demo.composition.tsx" }]), "{cat}");
}

/// a component with no preview file records legacy's compositions dev pattern only (its version matches legacy's)
#[test]
fn a_component_without_preview_files_records_legacys_patterns() {
    let h = Helper::new();
    h.write("menu/index.ts", "export const menu = () => 'cheese';\n");
    h.write("menu/menu.composition.tsx", PREVIEW);
    h.bit("add menu");
    let show = h.json("show menu");
    let text = show.to_string();
    assert!(!text.contains("*.preview."), "{text}");
    assert!(text.contains("**/*.composition?(s).*"), "{text}");
}

fn docs_of(h: &Helper, id: &str) -> (Value, Value) {
    let show = h.json(&format!("show {id}"));
    let text = show.to_string();
    let mut dev = Value::Null;
    let mut doc = Value::Null;
    fn walk(v: &Value, dev: &mut Value, doc: &mut Value) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if k == "devFiles" {
                        *dev = x["teambit.docs/docs"].clone();
                    }
                    if k == "doc" && x.is_object() {
                        *doc = x["filePath"].clone();
                    }
                    walk(x, dev, doc);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, dev, doc)),
            _ => {}
        }
    }
    walk(&show, &mut dev, &mut doc);
    assert!(!dev.is_null(), "{text}");
    (dev, doc)
}

const README: &str = "# menu\n\n<!-- badges -->\nThe menu, one line per topping. Use {flour} wisely.\n";

#[test]
fn a_readme_is_the_docs_of_a_package_without_a_docs_file() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", r#"{ "name": "root", "private": true, "workspaces": ["packages/*"] }"#);
    h.write("packages/menu/package.json", r#"{ "name": "menu", "version": "1.0.0", "main": "index.ts" }"#);
    h.write("packages/menu/index.ts", "export const menu = () => 'cheese';\n");
    h.write("packages/menu/README.md", README);
    let (dev, doc) = docs_of(&h, "menu");
    assert_eq!(dev, json!(["README.md"]));
    assert_eq!(doc, json!("README.md"));
}

#[test]
fn a_docs_file_wins_over_the_readme() {
    let h = Helper::new();
    h.write("menu/index.ts", "export const menu = () => 'cheese';\n");
    h.write("menu/README.md", README);
    h.write("menu/menu.docs.mdx", "---\ndescription: the menu\n---\n\n# Menu\n");
    h.bit("add menu");
    let (dev, doc) = docs_of(&h, "menu");
    assert_eq!(dev, json!(["menu.docs.mdx"]));
    assert_eq!(doc, json!("menu.docs.mdx"));
    assert!(!h.json("show menu").to_string().contains("\"README.md\"]"));
}

#[test]
fn bitmap_mode_uses_the_readme_as_docs_too() {
    let h = Helper::new();
    h.write("menu/index.ts", "export const menu = () => 'cheese';\n");
    h.write("menu/README.md", README);
    h.bit("add menu");
    let (dev, doc) = docs_of(&h, "menu");
    assert_eq!(dev, json!(["README.md"]));
    assert_eq!(doc, json!("README.md"));
}
