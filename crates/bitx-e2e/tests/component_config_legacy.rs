//! Component config files (e2e/harmony/component-config.e2e.ts): `bit eject-conf` writing a component.json
//! (componentId, propagate, extensions, --propagate, --override, variant vs model extensions), and how a
//! component.json's `propagate` stops (or not) the variants and workspace defaults from applying.
//! Assertions are on state: the component.json file, the `configuration` fragment of `show --json`, exit codes.
//!
//! Translation notes:
//! - Legacy's `it`s share the state its `before`s build up; here each test builds the state it needs.
//! - `expect to output the path of the config` (console): the component.json at that path.
//! - `showComponentParsed` (`show --json --legacy`, its `extensions`): the `configuration` fragment of
//!   `show --json` (`{id, config, data}` entries); `getExtensions` keeps the entries with a non-empty config.
//! - `copyFixtureExtensions('dummy-extension')`: legacy's excluded-fixtures/extensions/dummy-extension files.
//! - `populateExtensions(n)`: `extensions/extN` aspect components (`extN.aspect.ts` main), as legacy writes them.
//! - `tagAllWithoutBuild()`: `tag` (bitx doesn't build on tag).

use crate::common;

use common::*;

// ---------- helpers ----------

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

/// `workspaceJsonc.addToVariant(variant, key, val)` / `extensions.addExtensionToVariant(variant, ext, config)`.
fn add_to_variant(h: &Helper, variant: &str, key: &str, val: Value) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    let vs = &mut v["teambit.workspace/variants"];
    if !vs.is_object() {
        *vs = json!({});
    }
    if !vs[variant].is_object() {
        vs[variant] = json!({});
    }
    vs[variant][key] = val;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `componentJson.read(dir)`: `{}` when there is none.
fn component_json(h: &Helper, dir: &str) -> Value {
    let p = h.path(&format!("{dir}/component.json"));
    if !p.exists() {
        return json!({});
    }
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn write_component_json(h: &Helper, dir: &str, v: &Value) {
    h.write(
        &format!("{dir}/component.json"),
        &serde_json::to_string_pretty(v).unwrap(),
    );
}

/// `componentJson.setExtension` / `setPropagate` on bar/component.json.
fn set_component_json_key(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v = component_json(h, "bar");
    f(&mut v);
    write_component_json(h, "bar", &v);
}

/// `copyFixtureExtensions('dummy-extension')` + `addComponent('dummy-extension')`.
fn dummy_extension(h: &Helper) {
    h.write(
        "dummy-extension/dummy-extension.extension.ts",
        "export class DummyExtension {\n  constructor() {}\n\n  static dependencies: any = [];\n\n  static async provider() {\n    console.log('dummy extension runs');\n  }\n}\n",
    );
    h.write("dummy-extension/index.ts", "\nimport { DummyExtension } from './dummy-extension.extension';\n\nexport default DummyExtension;\nexport { DummyExtension };\n");
    h.bit("add dummy-extension");
}

/// `populateExtensions(n)`.
fn populate_extensions(h: &Helper, n: usize) {
    for i in 1..=n {
        h.write(
            &format!("extensions/ext{i}/ext{i}.aspect.ts"),
            &format!("import {{ Aspect }} from '@teambit/harmony';\n\nexport const Ext{i}Aspect = Aspect.create({{\n  id: 'my-scope/ext{i}',\n  dependencies: [],\n  defaultConfig: {{}},\n}});\nexport default Ext{i}Aspect;\n"),
        );
        h.write(
            &format!("extensions/ext{i}/ext{i}.main.runtime.ts"),
            &format!("import {{ MainRuntime }} from '@teambit/cli';\nimport {{ Ext{i}Aspect }} from './ext{i}.aspect';\n\nexport class Ext{i}Main {{\n  static runtime: any = MainRuntime;\n  static dependencies: any = [];\n\n  constructor(public config: any) {{}}\n\n  static async provider(_deps, config) {{\n    return new Ext{i}Main(config);\n  }}\n}}\nexport default Ext{i}Main;\nExt{i}Aspect.addRuntime(Ext{i}Main);\n"),
        );
        h.bit(&format!("add extensions/ext{i} -m ext{i}.aspect.ts"));
    }
}

/// `getExtensions(showComponentParsed(id).extensions)`: the configured extensions (non-empty config), without
/// `__specific`, as (id, config).
fn configured_extensions(h: &Helper, id: &str) -> Vec<(String, Value)> {
    let show = h.json(&format!("show {id}"));
    let conf = show
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null);
    conf.as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["config"].as_object().is_some_and(|o| !o.is_empty()))
        .map(|e| {
            let mut c = e["config"].clone();
            c.as_object_mut().unwrap().remove("__specific");
            (e["id"].as_str().unwrap_or_default().to_string(), c)
        })
        .collect()
}

fn has_ext(exts: &[(String, Value)], name: &str, key: &str) -> bool {
    exts.iter()
        .any(|(id, c)| id == &format!("my-scope/{name}") && *c == json!({ "key": key }))
}

// ---------- eject config: eject for new component ----------

/// `reInitWorkspace({ addRemoteScopeAsDefaultScope: false })` + bar/foo.
fn bar_foo_ws() -> Helper {
    let h = Helper::new();
    h.bar_foo();
    h
}

fn ejected_new() -> Helper {
    let h = bar_foo_ws();
    h.bit("eject-conf bar/foo");
    h
}

#[test]
fn eject_writes_the_config_at_the_component_dir() {
    let h = ejected_new();
    assert!(h.path("bar/component.json").is_file());
}

#[test]
fn ejected_config_has_the_component_id() {
    let h = ejected_new();
    assert_eq!(
        component_json(&h, "bar")["componentId"],
        json!({ "scope": "my-scope", "name": "bar/foo" })
    );
}

#[test]
fn ejected_config_has_propagate_false_by_default() {
    let h = ejected_new();
    assert_eq!(component_json(&h, "bar")["propagate"], false);
}

#[test]
fn ejected_config_has_no_extensions() {
    let h = ejected_new();
    let exts = &component_json(&h, "bar")["extensions"];
    assert!(exts.as_object().is_some_and(|o| o.is_empty()), "{exts}");
}

#[test]
fn eject_with_propagate_flag() {
    let h = bar_foo_ws();
    h.bit("eject-conf bar/foo --propagate");
    assert_eq!(component_json(&h, "bar")["propagate"], true);
}

#[test]
fn eject_over_an_existing_file_fails_without_override() {
    let h = ejected_new();
    let before = h.read("bar/component.json");
    h.fails("eject-conf bar/foo");
    assert_eq!(h.read("bar/component.json"), before);
}

#[test]
fn eject_over_an_existing_file_with_override() {
    let h = ejected_new();
    h.bit("eject-conf bar/foo --override");
    assert!(h.path("bar/component.json").is_file());
}

#[test]
fn eject_new_component_leaves_variant_extensions_out() {
    let h = bar_foo_ws();
    dummy_extension(&h);
    add_to_variant(
        &h,
        "bar",
        "default-scope/dummy-extension",
        json!({ "key": "val" }),
    );
    h.bit("eject-conf bar/foo");
    let exts = &component_json(&h, "bar")["extensions"];
    assert!(exts.as_object().is_some_and(|o| o.is_empty()), "{exts}");
}

// ---------- eject config: eject for tagged component ----------

#[test]
fn eject_tagged_component_writes_model_extensions() {
    let h = bar_foo_ws();
    dummy_extension(&h);
    let config = json!({ "key": "val" });
    add_to_variant(&h, "bar", "my-scope/dummy-extension", config.clone());
    add_to_variant(&h, "dummy-extension", "teambit.harmony/aspect", json!({}));
    h.bit("install");
    h.bit("compile");
    h.bit("tag");
    h.bit("eject-conf bar/foo");
    let cj = component_json(&h, "bar");
    assert_eq!(
        cj["extensions"]["my-scope/dummy-extension@0.0.1"], config,
        "{cj}"
    );
}

// ---------- propagation ----------

fn propagation() -> Helper {
    let h = Helper::new();
    populate_extensions(&h, 5);
    h.bar_foo();
    add_to_variant(
        &h,
        "*",
        "my-scope/ext1",
        json!({ "key": "val-ws-defaults" }),
    );
    add_to_variant(
        &h,
        "*",
        "my-scope/ext2",
        json!({ "key": "val-ws-defaults" }),
    );
    add_to_variant(
        &h,
        "*",
        "my-scope/ext5",
        json!({ "key": "val-ws-defaults" }),
    );
    add_to_variant(&h, "extensions", "teambit.harmony/aspect", json!({}));
    add_to_variant(&h, "extensions", "propagate", json!(false));
    h.bit("install");
    h.bit("compile");
    add_to_variant(&h, "bar", "my-scope/ext2", json!({ "key": "val-variant" }));
    add_to_variant(&h, "bar", "my-scope/ext3", json!({ "key": "val-variant" }));
    add_to_variant(&h, "bar", "my-scope/ext4", json!({ "key": "val-variant" }));
    h.bit("eject-conf bar/foo");
    set_component_json_key(&h, |v| {
        v["extensions"]["my-scope/ext4"] = json!({ "key": "val-component-json" })
    });
    set_component_json_key(&h, |v| {
        v["extensions"]["my-scope/ext5"] = json!({ "key": "val-component-json" })
    });
    h
}

#[test]
fn component_json_propagate_false_keeps_only_its_extensions() {
    let h = propagation();
    set_component_json_key(&h, |v| v["propagate"] = json!(false));
    let exts = configured_extensions(&h, "bar/foo");
    assert_eq!(exts.len(), 2, "{exts:?}");
    assert!(has_ext(&exts, "ext4", "val-component-json"), "{exts:?}");
    assert!(has_ext(&exts, "ext5", "val-component-json"), "{exts:?}");
}

/// component.json propagate true, the `bar` variant `propagate` = `variant_propagate`.
fn propagation_with(variant_propagate: bool) -> (Helper, Vec<(String, Value)>) {
    let h = propagation();
    set_component_json_key(&h, |v| v["propagate"] = json!(true));
    add_to_variant(&h, "bar", "propagate", json!(variant_propagate));
    let exts = configured_extensions(&h, "bar/foo");
    (h, exts)
}

#[test]
fn variant_propagate_false_stops_workspace_defaults() {
    let (_h, exts) = propagation_with(false);
    assert_eq!(exts.len(), 4, "{exts:?}");
}

#[test]
fn variant_propagate_false_prefers_component_json() {
    let (_h, exts) = propagation_with(false);
    assert!(has_ext(&exts, "ext4", "val-component-json"), "{exts:?}");
    assert!(has_ext(&exts, "ext5", "val-component-json"), "{exts:?}");
}

#[test]
fn variant_propagate_false_has_the_variant_extensions() {
    let (_h, exts) = propagation_with(false);
    assert!(has_ext(&exts, "ext2", "val-variant"), "{exts:?}");
    assert!(has_ext(&exts, "ext3", "val-variant"), "{exts:?}");
}

#[test]
fn propagate_all_the_way_has_every_source() {
    let (_h, exts) = propagation_with(true);
    assert_eq!(exts.len(), 5, "{exts:?}");
}

#[test]
fn propagate_all_the_way_prefers_component_json() {
    let (_h, exts) = propagation_with(true);
    assert!(has_ext(&exts, "ext4", "val-component-json"), "{exts:?}");
    assert!(has_ext(&exts, "ext5", "val-component-json"), "{exts:?}");
}

#[test]
fn propagate_all_the_way_prefers_variant_over_defaults() {
    let (_h, exts) = propagation_with(true);
    assert!(has_ext(&exts, "ext2", "val-variant"), "{exts:?}");
    assert!(has_ext(&exts, "ext3", "val-variant"), "{exts:?}");
}

#[test]
fn propagate_all_the_way_has_workspace_defaults() {
    let (_h, exts) = propagation_with(true);
    assert!(has_ext(&exts, "ext1", "val-ws-defaults"), "{exts:?}");
}
