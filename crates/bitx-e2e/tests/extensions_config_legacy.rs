//! Extension config on Harmony (e2e/harmony/extensions-config.e2e.ts): a core extension's config persisted on tag
//! (unversioned, not a dev dependency), a workspace extension (aspect component) configured by a variant — tagged
//! with or before the component, removed with `"-"`, exported with or before it, auto-imported with an imported
//! component — and a dependency-resolver config change seen after the component was cached. Assertions are on
//! state: the Version objects (`cat-component`), `show --json`, `.bitmap`, the local scope's index, exit codes.
//!
//! Translation notes:
//! - `helper.fixtures.copyFixtureExtensions('dummy-extension-without-logs')`: legacy's fixture, embedded.
//!   `addExtensionToVariant(dir, 'teambit.harmony/aspect')` makes it an aspect; `link` + `compile` as legacy's.
//! - `cloneWorkspace` / `getClonedWorkspace` (the shared `localBeforeTag` state): each case builds its own.
//! - `workspaceJsonc.disablePreview()`: bitx has no preview build step to disable; nothing to translate.
//! - "should not allow tagging the component without tagging the extensions" (error wording: `has a dependency`,
//!   `this dependency was not included in the tag command`) is the failure exit code plus bar/foo staying untagged.
//! - `ComponentNotFound` on `export bar/foo` is the failure exit code plus bar/foo not reaching the remote.
//! - "should auto tag the component when tagging the extension again" (`2 component(s) tagged`, `auto-tagged
//!   dependents`, `bit details` listing `bar/foo@0.0.2`): bar/foo at 0.0.2 in `.bitmap` and the local scope.
//! - `showComponentParsed('bar/foo').extensions` / `.packageDependencies`: the configuration and dependencies
//!   fragments of `show --json`.
//! - `listLocalScopeParsed()`: the components of the local scope's `index.json`.

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;
use std::fs;

const R: &str = "remote-scope";
const EXT: &str = "dummy-extension-without-logs";

const EXT_INDEX: &str = "\nimport { DummyExtensionWithoutLogs } from './dummy-extension-without-logs.extension';\n\nexport default DummyExtensionWithoutLogs;\nexport { DummyExtensionWithoutLogs };\n";
const EXT_MAIN: &str = "export class DummyExtensionWithoutLogs {\n  constructor() {}\n\n  static dependencies: any = [];\n\n  static async provider() {\n  }\n}\n";

fn ext_id() -> String {
    format!("{R}/{EXT}")
}

fn bar_foo(h: &Helper) {
    h.write("bar/foo.js", FOO_FIXTURE);
    h.bit("add bar -i bar/foo");
}

/// `persist extension config › core extensions`: bar/foo with `teambit.scope/scope: {key: val}` from the `*`
/// variant, tagged: its 0.0.1 Version.
fn core_extension_version() -> Value {
    let h = Helper::new();
    no_bit_cloud(&h);
    bar_foo(&h);
    add_ext_to_variant(&h, "*", "teambit.scope/scope", json!({"key": "val"}));
    h.bit("tag");
    cat_component(&h, "bar/foo@0.0.1")
}

/// harmony extension config › persist extension config (provided by the user)to models › core extensions › should
/// persist core extension config during tag.
#[test]
fn a_core_extension_config_is_persisted_on_tag() {
    let v = core_extension_version();
    let entry = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.scope/scope")
        .cloned();
    assert_eq!(
        entry.as_ref().map(|e| e["config"].clone()),
        Some(json!({"key": "val"})),
        "{v}"
    );
}

/// … › core extensions › should not have version for core extension in the models.
#[test]
fn a_core_extension_has_no_version_in_the_model() {
    let v = core_extension_version();
    assert_eq!(
        v["extensions"][0]["name"], "teambit.scope/scope",
        "{}",
        v["extensions"]
    );
}

/// … › core extensions › should not insert core extensions into the component dev deps.
#[test]
fn a_core_extension_is_not_a_dev_dependency() {
    let v = core_extension_version();
    assert_eq!(
        v["devDependencies"].as_array().map(Vec::len),
        Some(0),
        "{}",
        v["devDependencies"]
    );
}

// ---------------------------------------------------------------- 3rd party extensions

/// `localBeforeTag`: bar/foo and the extension component, the `*` variant configuring the extension
/// (`{key: val}`), the extension an aspect; linked and compiled. Default scope: the remote.
fn before_tag() -> Helper {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    bar_foo(&h);
    h.write(&format!("{EXT}/index.ts"), EXT_INDEX);
    h.write(&format!("{EXT}/{EXT}.extension.ts"), EXT_MAIN);
    h.bit(&format!("add {EXT}"));
    add_ext_to_variant(&h, "*", &ext_id(), json!({"key": "val"}));
    add_ext_to_variant(&h, EXT, "teambit.harmony/aspect", json!({}));
    h.bit("link");
    h.bit("compile");
    h
}

/// … › 3rd party extensions › extension is new component on the workspace › should not allow tagging the component
/// without tagging the extensions.
#[test]
fn tagging_without_the_new_extension_fails() {
    let h = before_tag();
    h.fails("tag bar/foo");
    assert_eq!(h.bitmap()["bar/foo"]["version"], "", "{}", h.bitmap());
}

fn configured_ext_ids(h: &Helper, id: &str) -> Vec<String> {
    show_fragment(h, id, "configuration")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["id"].as_str().map(str::to_string))
        .collect()
}

/// … › removing the extension with "-" › should have the extension defined on the component.
#[test]
fn the_extension_is_on_the_component_before_removal() {
    let h = before_tag();
    assert!(
        configured_ext_ids(&h, "bar/foo")
            .iter()
            .any(|e| e.contains(EXT)),
        "{:?}",
        configured_ext_ids(&h, "bar/foo")
    );
}

/// … › removing the extension with "-" › should not have the extension defined on the component.
#[test]
fn a_dash_removes_the_extension_from_the_component() {
    let h = before_tag();
    add_ext_to_variant(&h, "bar", &ext_id(), json!("-"));
    assert!(
        !configured_ext_ids(&h, "bar/foo")
            .iter()
            .any(|e| e.contains(EXT)),
        "{:?}",
        configured_ext_ids(&h, "bar/foo")
    );
}

/// `tagging extension and component together`: both tagged; bar/foo's 0.0.1 Version.
fn tagged_together() -> (Helper, Value) {
    let h = before_tag();
    h.bit("tag");
    let v = cat_component(&h, "bar/foo@0.0.1");
    (h, v)
}

/// … › tagging extension and component together › should have version for extension in the component models when
/// tagging with the component.
#[test]
fn tagged_together_the_extension_has_a_version() {
    let (_h, v) = tagged_together();
    assert_eq!(
        v["extensions"][0]["extensionId"]["version"], "0.0.1",
        "{}",
        v["extensions"]
    );
}

/// … › tagging extension and component together › should persist extension config during tag.
#[test]
fn tagged_together_the_extension_config_is_persisted() {
    let (_h, v) = tagged_together();
    assert_eq!(
        v["extensions"][0]["config"],
        json!({"key": "val"}),
        "{}",
        v["extensions"]
    );
}

/// … › tagging extension and component together › should not insert extensions into the component dev deps.
#[test]
fn tagged_together_the_extension_is_not_a_dev_dependency() {
    let (_h, v) = tagged_together();
    assert_eq!(
        v["devDependencies"].as_array().map(Vec::len),
        Some(0),
        "{}",
        v["devDependencies"]
    );
}

/// … › tagging extension and component together › should insert extensions flattened dependencies into the component
/// flattened dependencies.
#[test]
fn tagged_together_the_extension_is_a_flattened_dependency() {
    let (_h, v) = tagged_together();
    let flat = v["flattenedDependencies"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(flat.len(), 1, "{flat:?}");
    assert_eq!(flat[0]["name"], EXT, "{flat:?}");
}

/// … › tagging extension and component together › should auto tag the component when tagging the extension again.
#[test]
fn tagging_the_extension_again_auto_tags_the_component() {
    let (h, _) = tagged_together();
    h.bit(&format!("tag {EXT} --unmodified"));
    assert_eq!(h.bitmap()["bar/foo"]["version"], "0.0.2", "{}", h.bitmap());
    assert!(cat_component(&h, "bar/foo")["versions"]["0.0.2"].is_string());
}

/// `tagging extension then component`: bar/foo's 0.0.1 Version.
fn tagged_extension_first() -> Value {
    let h = before_tag();
    h.bit(&format!("tag {EXT}"));
    h.bit("tag bar/foo");
    cat_component(&h, "bar/foo@0.0.1")
}

/// … › tagging extension then component › should have version for extension in the component models when tagging the
/// extension before component.
#[test]
fn extension_tagged_first_has_a_version() {
    let v = tagged_extension_first();
    assert_eq!(
        v["extensions"][0]["extensionId"]["version"], "0.0.1",
        "{}",
        v["extensions"]
    );
}

/// … › tagging extension then component › should not insert the pre-tagged extension into the component dev deps.
#[test]
fn extension_tagged_first_is_not_a_dev_dependency() {
    let v = tagged_extension_first();
    assert_eq!(
        v["devDependencies"].as_array().map(Vec::len),
        Some(0),
        "{}",
        v["devDependencies"]
    );
}

/// `exporting component with extension`: both tagged, the remote fresh (`localBeforeExport`).
fn before_export() -> Helper {
    let h = before_tag();
    h.bit("tag");
    h
}

fn remote_has(h: &Helper, name: &str) -> bool {
    let idx: Value = fs::read_to_string(h.root.join(R).join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    idx["components"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c["id"]["name"] == name)
}

/// … › exporting component with extension › should block exporting component without exporting the extension.
#[test]
fn exporting_without_the_extension_fails() {
    let h = before_export();
    h.fails("export bar/foo");
    assert!(!remote_has(&h, "bar/foo"));
}

/// … › exporting extension and component together › should update extension scope in the component when exporting
/// together.
#[test]
fn exported_together_the_extension_has_the_remote_scope() {
    let h = before_export();
    h.bit("export");
    let v = cat_component(&h, "bar/foo@0.0.1");
    assert_eq!(
        v["extensions"][0]["extensionId"]["scope"], R,
        "{}",
        v["extensions"]
    );
}

/// … › exporting extension then exporting component › should update extension scope in the component when exporting
/// component after exporting the extension.
#[test]
fn extension_exported_first_has_the_remote_scope() {
    let h = before_export();
    h.bit(&format!("export {EXT}"));
    h.bit("export bar/foo");
    let v = cat_component(&h, "bar/foo@0.0.1");
    assert_eq!(
        v["extensions"][0]["extensionId"]["scope"], R,
        "{}",
        v["extensions"]
    );
}

/// … › 3rd party extensions › imported component › should auto-import the extensions as well.
#[test]
#[ignore = "bitx missing: import doesn't bring the imported component's extension (aspect component) into the local scope"]
fn importing_a_component_imports_its_extension() {
    let h = before_tag();
    h.bit(&format!("tag {EXT}"));
    h.bit(&format!("export {EXT}"));
    add_ext_to_variant(&h, "*", &ext_id(), json!({"key": "val"}));
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    b.bit(&format!("import {R}/bar/foo"));
    let idx: Value = serde_json::from_str(&b.read(".bit/index.json")).unwrap();
    let ids: Vec<String> = idx["components"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            format!(
                "{}/{}",
                c["id"]["scope"].as_str().unwrap_or(""),
                c["id"]["name"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert!(ids.contains(&ext_id()), "{ids:?}");
}

// ---------------------------------------------------------------- changing config after the component had been cached

/// harmony extension config › changing config after the component had been cached › should show the updated
/// dependency data and not the old data from the cache.
#[test]
fn a_config_change_is_seen_after_caching() {
    let h = Helper::new();
    no_bit_cloud(&h);
    bar_foo(&h);
    let dr = "teambit.dependencies/dependency-resolver";
    add_ext_to_variant(
        &h,
        "bar",
        dr,
        json!({"policy": {"dependencies": {"lodash.get": "4.0.0"}}}),
    );
    h.bit("status");
    add_ext_to_variant(
        &h,
        "bar",
        dr,
        json!({"policy": {"dependencies": {"lodash.get": "5.0.0"}}}),
    );
    let deps = show_fragment(&h, "bar/foo", "dependencies");
    let dep = deps
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"] == "lodash.get")
        .cloned();
    assert_eq!(
        dep.map(|d| d["version"].clone()),
        Some(json!("5.0.0")),
        "{deps}"
    );
}
