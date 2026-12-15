//! A manifest-mode workspace's package names and component ids: `bit.scope` / `bit.name` first, then the
//! workspace's defaultScope when the user set one, else Bit Cloud's registry mapping (`@owner/scope.a.b` →
//! `owner.scope/a/b`, `@owner/name` → `owner.general/name`). A package Bit Cloud doesn't serve (a custom name) is
//! said so in `status`, with the registry its build publishes to, and recorded on its version.

use crate::common;

use common::*;

/// A pnpm workspace of `packages`: (dir, package.json), each with an `index.ts`; `default_scope` written to
/// workspace.jsonc (None: `bitx init`'s placeholder, which doesn't count as one).
fn workspace(default_scope: Option<&str>, packages: &[(&str, Value)]) -> Helper {
    let h = match default_scope {
        Some(s) => Helper::new_with_scope(s),
        None => Helper::new(),
    };
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true }).to_string(),
    );
    h.write("pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    for (dir, pj) in packages {
        h.write(&format!("packages/{dir}/package.json"), &pj.to_string());
        h.write(&format!("packages/{dir}/index.ts"), "export const x = 1;\n");
    }
    h
}

fn ids(h: &Helper) -> Vec<String> {
    let mut ids: Vec<String> = h.json("status")["units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

#[test]
fn with_a_default_scope_every_package_goes_there() {
    let h = workspace(
        Some("cocycles.slice"),
        &[
            ("oven", json!({ "name": "@slice/oven", "main": "index.ts" })),
            (
                "button",
                json!({ "name": "@slice/ui.button", "main": "index.ts" }),
            ),
            (
                "card",
                json!({ "name": "@cocycles/slice.ui.card", "main": "index.ts" }),
            ),
            ("tools", json!({ "name": "oven-tools", "main": "index.ts" })),
            (
                "own",
                json!({ "name": "@slice/own", "main": "index.ts", "bit": { "scope": "cocycles.kitchen", "name": "own" } }),
            ),
        ],
    );
    assert_eq!(
        ids(&h),
        [
            "cocycles.kitchen/own",
            "cocycles.slice/oven",
            "cocycles.slice/oven-tools",
            "cocycles.slice/ui/button",
            "cocycles.slice/ui/card"
        ]
    );
    // the package names stay the package.json's
    assert_eq!(
        serde_json::from_str::<Value>(&h.read("packages/oven/package.json")).unwrap()["name"],
        "@slice/oven"
    );
}

#[test]
fn without_one_ids_follow_bit_clouds_registry() {
    let h = workspace(
        None,
        &[
            (
                "button",
                json!({ "name": "@acme/billing.ui.button", "main": "index.ts" }),
            ),
            (
                "plain",
                json!({ "name": "@acme/button", "main": "index.ts" }),
            ),
            ("tools-dir", json!({ "name": "tools", "main": "index.ts" })),
        ],
    );
    assert_eq!(
        ids(&h),
        [
            "acme.billing/ui/button",
            "acme.general/button",
            "my-scope/tools-dir"
        ]
    );
}

#[test]
fn a_custom_name_is_said_with_its_registry_and_recorded_on_its_version() {
    let h = workspace(
        Some("cocycles.slice"),
        &[
            (
                "oven",
                json!({ "name": "@slice/oven", "main": "index.ts", "publishConfig": { "registry": "https://npm.slice.dev" } }),
            ),
            (
                "button",
                json!({ "name": "@slice/ui.button", "main": "index.ts" }),
            ),
            (
                "served",
                json!({ "name": "@cocycles/slice.served", "main": "index.ts" }),
            ),
        ],
    );
    h.write(".npmrc", "@slice:registry=https://ws.slice.dev/\n");
    // said with --verbose (export's summary says it too); a plain status leaves it out - a line per package in a repo
    // publishing to npm
    assert!(!h.bit("status").contains("not served by Bit Cloud"));
    let out = h.bit("status --verbose");
    assert!(out.contains("@slice/oven published to npm.slice.dev · not served by Bit Cloud: its npm scope isn't the owner cocycles"), "{out}");
    assert!(out.contains("@slice/ui.button published to ws.slice.dev · not served by Bit Cloud: its npm scope isn't the owner cocycles"), "{out}");
    assert!(
        !out.contains("@cocycles/slice.served published"),
        "a served name has nothing to say:\n{out}"
    );
    let units = h.json("status")["units"].clone();
    let oven = units
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == "cocycles.slice/oven")
        .unwrap();
    assert_eq!(oven["customPackage"]["registry"], "https://npm.slice.dev/");
    let served = units
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == "cocycles.slice/served")
        .unwrap();
    assert!(served["customPackage"].is_null(), "{served}");

    // the version records it in the pkg aspect's data, next to legacy's config (publishConfig kept for the publish task)
    h.bit("snap -m first --ignore-issues *");
    let comp: Value = {
        let o = h.bit("cat-component cocycles.slice/oven");
        serde_json::from_str(&o[o.find('{').unwrap()..]).unwrap()
    };
    let head = comp["head"].as_str().unwrap().to_string();
    let v: Value = {
        let o = h.bit(&format!("cat-object {head}"));
        serde_json::from_str(&o[o.find('{').unwrap()..]).unwrap()
    };
    let pkg = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.pkg/pkg")
        .unwrap_or_else(|| panic!("no pkg aspect: {v}"));
    assert_eq!(
        pkg["data"]["customPackage"],
        json!({ "name": "@slice/oven", "registry": "https://npm.slice.dev/" })
    );
    assert_eq!(
        pkg["config"]["packageJson"]["publishConfig"]["registry"],
        "https://npm.slice.dev"
    );
    assert_eq!(
        pkg["config"]["packageJson"]["name"], "@slice/oven",
        "a name of its own is recorded: legacy publishes it"
    );

    // the name Bit Cloud serves anyway isn't recorded in the config: legacy's publisher would send it to npm
    let comp: Value = {
        let o = h.bit("cat-component cocycles.slice/served");
        serde_json::from_str(&o[o.find('{').unwrap()..]).unwrap()
    };
    let v: Value = {
        let o = h.bit(&format!("cat-object {}", comp["head"].as_str().unwrap()));
        serde_json::from_str(&o[o.find('{').unwrap()..]).unwrap()
    };
    let pkg = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.pkg/pkg")
        .unwrap_or_else(|| panic!("no pkg aspect: {v}"));
    assert!(pkg["config"]["packageJson"]["name"].is_null(), "{pkg}");
    let dr = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.dependencies/dependency-resolver")
        .unwrap();
    assert_eq!(dr["data"]["packageName"], "@cocycles/slice.served");
}
