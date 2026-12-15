//! The pkg aspect (e2e/harmony/pkg.e2e.ts): `teambit.pkg/pkg` `packageJson` props, set by the user in a variant or
//! registered by an extension, end up in the configured component's package.json, and only there.
//!
//! Translation notes:
//! - Legacy reads the package.json of the component's capsule (`createCapsuleHarmony` + `getCapsuleOfComponent`).
//!   bitx has no capsules by design; its equivalent is `bitx build`, which builds each component on its own under
//!   `build/<dir>` the way CI does, with the package.json that would be published. The build's package.json is
//!   found by its `name` (`@<scope>/bar.foo`).
//! - `createComponentUtilsIsType` + `fixtures.isType` = `utils/is-type.js` with legacy's is-type fixture body.
//! - `addExtensionToVariant` writes into the parsed workspace.jsonc. `copyFixtureExtensions('extension-add-config/
//!   simple-config')` = the fixture's two files embedded (an aspect calling `pkg.registerPackageJsonNewProps`).

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";
const IS_TYPE: &str = "module.exports = function isType() { return 'got is-type'; };";
const SIMPLE_CONFIG_INDEX: &str = "import { SimpleConfig } from './simple-config.extension';\n\nexport default SimpleConfig;\nexport { SimpleConfig };\n";
const SIMPLE_CONFIG_EXT: &str = "import { PkgAspect, PkgMain } from '@teambit/pkg';\n\nexport class SimpleConfig {\n  constructor() {}\n\n  static dependencies: any = [PkgAspect];\n\n  static async provider([pkg]: [PkgMain]) {\n    pkg.registerPackageJsonNewProps({ 'my-custom-key': 'my-custom-val' });\n  }\n}\n";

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

/// bar/foo and utils/is-type.
fn two_components(h: &Helper) {
    h.bar_foo();
    h.write("utils/is-type.js", IS_TYPE);
    h.bit("add utils -i utils/is-type");
}

/// The package.json `bitx build` wrote for the component whose package name ends with `pkg_suffix` (the capsule's).
fn built_package_json(h: &Helper, pkg_suffix: &str) -> Value {
    let build = h.path("build");
    for e in fs::read_dir(&build)
        .unwrap_or_else(|e| panic!("{}: {e}", build.display()))
        .flatten()
    {
        let Ok(s) = fs::read_to_string(e.path().join("package.json")) else {
            continue;
        };
        let v: Value = serde_json::from_str(&s).unwrap();
        if v["name"].as_str().is_some_and(|n| n.ends_with(pkg_suffix)) {
            return v;
        }
    }
    panic!("no build/*/package.json named *{pkg_suffix}");
}

/// 'config added by the user' before.
fn user_config() -> Helper {
    let h = Helper::with_remote(R);
    two_components(&h);
    add_to_variant(
        &h,
        "bar",
        "teambit.pkg/pkg",
        json!({ "packageJson": { "some-key": "some-val" } }),
    );
    h.bit("install");
    h.bit("build --dir build");
    h
}

/// 'config added by the user' > 'should have the updated config in the package.json of the configured component in capsule'
#[test]
fn user_config_is_in_the_configured_components_package_json() {
    let h = user_config();
    assert_eq!(built_package_json(&h, "bar.foo")["some-key"], "some-val");
}

/// 'config added by the user' > 'should not have the updated config in the package.json of another component in capsule'
#[test]
fn user_config_is_not_in_another_components_package_json() {
    let h = user_config();
    assert!(built_package_json(&h, "utils.is-type")
        .get("some-key")
        .is_none());
}

/// 'config added by the user' > 'after import' > 'should have the updated config in the package.json of the configured component in capsule'
#[test]
fn user_config_after_import_is_in_the_configured_components_package_json() {
    let h = user_config();
    h.bit("tag");
    h.bit("export");
    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("import {R}/bar/foo"));
    // (an imported, unmodified component isn't in `build`'s default selection: named, like legacy's capsule of it)
    h2.bit("build --dir build bar/foo");
    assert_eq!(built_package_json(&h2, "bar.foo")["some-key"], "some-val");
}

/// 'config added by extension' > 'extension that add simple config' before.
fn extension_config() -> Helper {
    let h = Helper::new();
    two_components(&h);
    let dir = "extension-add-config/simple-config";
    h.write(&format!("{dir}/index.ts"), SIMPLE_CONFIG_INDEX);
    h.write(
        &format!("{dir}/simple-config.extension.ts"),
        SIMPLE_CONFIG_EXT,
    );
    h.bit(&format!("add {dir}"));
    add_to_variant(&h, dir, "teambit.harmony/aspect", json!({}));
    add_to_variant(&h, "bar", "my-scope/simple-config", json!({ "key": "val" }));
    h.bit("install");
    h.bit("compile");
    // legacy creates the two components' capsules only (createCapsuleHarmony bar/foo, utils/is-type)
    h.bit("build --dir build bar/foo utils/is-type");
    h
}

/// 'config added by extension' > 'extension that add simple config' > 'should have the updated config in the package.json of the component with the defined extension in capsule'
#[test]
#[ignore = "bitx missing: a workspace aspect's provider (pkg.registerPackageJsonNewProps) isn't run; its props aren't in the built package.json"]
fn extension_config_is_in_the_package_json_of_the_component_with_the_extension() {
    let h = extension_config();
    assert_eq!(
        built_package_json(&h, "bar.foo")["my-custom-key"],
        "my-custom-val"
    );
}

/// 'config added by extension' > 'extension that add simple config' > 'should not have the updated config in the package.json of another component without the defined extension in capsule'
#[test]
fn extension_config_is_not_in_another_components_package_json() {
    let h = extension_config();
    assert!(built_package_json(&h, "utils.is-type")
        .get("my-custom-key")
        .is_none());
}
