//! Extension config diff (e2e/harmony/extensions-config-diff.e2e.ts): after `bit eject-conf` writes the component's
//! config to component.json, adding, removing or changing an extension there makes the component modified and shows
//! in `bit diff`.
//!
//! Translation notes:
//! - `populateExtensions(4)`: legacy's `extensions/ext<i>` aspects (`ext<i>.aspect.ts` main, `ext<i>.main.runtime.ts`),
//!   embedded; `addExtensionToVariant('extensions', 'teambit.harmony/aspect')`, `install`, `compile`, tag, as legacy's.
//! - `reEjectAndCheckStatusBefore` (`eject-conf bar/foo --override`, then not modified) runs in each case's setup.
//! - `componentJson.setExtension(id, config)` / `removeExtension(id)`: bar/component.json's `extensions` edited.
//! - `statusComponentIsModified(id)`: the id among `status --json`'s `modifiedComponents`.
//! - `bit diff`'s output: bitx's human diff output is laid out differently, so legacy's strings are asserted on
//!   `diff --json`'s `diffOutput` texts, which carry legacy's headers verbatim (as diff_legacy.rs does).
//! - `cloneWorkspace` / `getClonedWorkspace`: each case builds its own setup.

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

fn aspect_file(i: usize) -> String {
    format!("\n      import {{ Aspect }} from '@teambit/harmony';\n\n      export const Ext{i}Aspect = Aspect.create({{\n        id: 'my-scope/ext{i}',\n        dependencies: [],\n        defaultConfig: {{}},\n      }});\n      export default Ext{i}Aspect;\n\n      ")
}

fn main_file(i: usize) -> String {
    format!("\n      import {{ MainRuntime }} from '@teambit/cli';\n      import {{ Ext{i}Aspect }} from './ext{i}.aspect';\n\n      export class Ext{i}Main {{\n        static runtime: any = MainRuntime;\n        static dependencies: any = [];\n\n        constructor(public config: any) {{}}\n\n        printName() {{\n          console.log('ext {i}');\n        }}\n        static async provider(_deps, config) {{\n        return new Ext{i}Main(config);\n      }}\n      }}\n      export default Ext{i}Main;\n      Ext{i}Aspect.addRuntime(Ext{i}Main);\n      ")
}

/// The `before` of the suite: ext1..ext4, bar/foo configured with ext1..ext3 (`{key: val-variant}`), tagged.
fn tagged() -> Helper {
    let h = Helper::new();
    no_bit_cloud(&h);
    for i in 1..=4 {
        h.write(
            &format!("extensions/ext{i}/ext{i}.aspect.ts"),
            &aspect_file(i),
        );
        h.write(
            &format!("extensions/ext{i}/ext{i}.main.runtime.ts"),
            &main_file(i),
        );
        h.bit(&format!("add extensions/ext{i} -m ext{i}.aspect.ts"));
    }
    h.write("bar/foo.js", FOO_FIXTURE);
    h.bit("add bar -i bar/foo");
    for i in 1..=3 {
        add_ext_to_variant(
            &h,
            "bar",
            &format!("my-scope/ext{i}"),
            json!({"key": "val-variant"}),
        );
    }
    add_ext_to_variant(&h, "extensions", "teambit.harmony/aspect", json!({}));
    h.bit("install");
    h.bit("compile");
    h.bit("tag");
    h
}

fn is_modified(h: &Helper, id: &str) -> bool {
    h.status()["modifiedComponents"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| m == id)
}

/// `reEjectAndCheckStatusBefore(helper)`.
fn eject_conf(h: &Helper) {
    h.bit("eject-conf bar/foo --override");
    assert!(
        !is_modified(h, "my-scope/bar/foo"),
        "modified right after eject-conf: {}",
        h.status()
    );
}

/// `bit diff`'s text: every `diffOutput` of `diff --json`.
fn diff_text(h: &Helper) -> String {
    let v = h.json("diff");
    let mut out = String::new();
    for c in v.as_array().into_iter().flatten() {
        for f in c["filesDiff"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(c["fieldsDiff"].as_array().into_iter().flatten())
        {
            out.push_str(f["diffOutput"].as_str().unwrap_or_default());
            out.push('\n');
        }
    }
    out
}

fn component_json(h: &Helper) -> Value {
    serde_json::from_str(&h.read("bar/component.json")).unwrap()
}

/// `componentJson.setExtension(id, config)`.
fn set_extension(h: &Helper, id: &str, config: Value) {
    let mut cj = component_json(h);
    cj["extensions"][id] = config;
    h.write(
        "bar/component.json",
        &serde_json::to_string_pretty(&cj).unwrap(),
    );
}

/// `componentJson.removeExtension(id)`.
fn remove_extension(h: &Helper, id: &str) {
    let mut cj = component_json(h);
    cj["extensions"].as_object_mut().unwrap().remove(id);
    h.write(
        "bar/component.json",
        &serde_json::to_string_pretty(&cj).unwrap(),
    );
}

fn added() -> Helper {
    let h = tagged();
    eject_conf(&h);
    set_extension(&h, "my-scope/ext4", json!({"key": "val-component-json"}));
    h
}

/// extensions config diff › component status and diff › add new extension › should make the component modified.
#[test]
fn adding_an_extension_modifies_the_component() {
    let h = added();
    assert!(is_modified(&h, "my-scope/bar/foo"), "{}", h.status());
}

/// … › add new extension › should show it in bit diff.
#[test]
fn adding_an_extension_shows_in_diff() {
    let h = added();
    let out = diff_text(&h);
    for s in [
        "--- Extensions (0.0.1 original)",
        "+++ Extensions (0.0.1 modified)",
        "- [ my-scope/ext1@0.0.1, my-scope/ext2@0.0.1, my-scope/ext3@0.0.1 ]",
        "+ [ my-scope/ext1@0.0.1, my-scope/ext2@0.0.1, my-scope/ext3@0.0.1, my-scope/ext4@0.0.1 ]",
        "--- my-scope/ext4@0.0.1 configuration (0.0.1 original)",
        "+++ my-scope/ext4@0.0.1 configuration (0.0.1 modified)",
        "+  \"key\": \"val-component-json\"",
    ] {
        assert!(out.contains(s), "{s:?} not in:\n{out}");
    }
}

/// … › add new extension › bit diff should not show internal config fields.
#[test]
fn diff_has_no_internal_config_fields() {
    let h = added();
    let out = diff_text(&h);
    assert!(!out.contains("__specific"), "{out}");
}

fn removed() -> Helper {
    let h = tagged();
    eject_conf(&h);
    remove_extension(&h, "my-scope/ext3@0.0.1");
    h
}

/// … › remove extension › should make the component modified.
#[test]
fn removing_an_extension_modifies_the_component() {
    let h = removed();
    assert!(is_modified(&h, "my-scope/bar/foo"), "{}", h.status());
}

/// … › remove extension › should show it in bit diff.
#[test]
fn removing_an_extension_shows_in_diff() {
    let h = removed();
    let out = diff_text(&h);
    for s in [
        "--- Extensions (0.0.1 original)",
        "+++ Extensions (0.0.1 modified)",
        "- [ my-scope/ext1@0.0.1, my-scope/ext2@0.0.1, my-scope/ext3@0.0.1 ]",
        "+ [ my-scope/ext1@0.0.1, my-scope/ext2@0.0.1 ]",
        "--- my-scope/ext3@0.0.1 configuration (0.0.1 original)",
        "+++ my-scope/ext3@0.0.1 configuration (0.0.1 modified)",
        "-  \"key\": \"val-variant\"",
    ] {
        assert!(out.contains(s), "{s:?} not in:\n{out}");
    }
}

fn changed() -> Helper {
    let h = tagged();
    eject_conf(&h);
    set_extension(&h, "my-scope/ext2@0.0.1", json!({"newKey": "newVal"}));
    h
}

/// … › change extension config › should make the component modified.
#[test]
fn changing_an_extension_config_modifies_the_component() {
    let h = changed();
    assert!(is_modified(&h, "my-scope/bar/foo"), "{}", h.status());
}

/// … › change extension config › should show it in bit diff.
#[test]
fn changing_an_extension_config_shows_in_diff() {
    let h = changed();
    let out = diff_text(&h);
    for s in [
        "--- my-scope/ext2@0.0.1 configuration (0.0.1 original)",
        "+++ my-scope/ext2@0.0.1 configuration (0.0.1 modified)",
        "-  \"key\": \"val-variant\"",
        "+  \"newKey\": \"newVal\"",
    ] {
        assert!(out.contains(s), "{s:?} not in:\n{out}");
    }
}
