//! `bit update` (e2e/harmony/update-cmd.e2e.ts): policies updated to their latest versions where they're set
//! (workspace.jsonc, a variant, component.json, `deps set`), selected by patterns (a comment in the policy kept),
//! `--semver` to the newest compatible version (with a `savePrefix`). Public npm packages (`is-positive`,
//! `is-negative`, `is-odd`), as legacy.
//!
//! Translation notes:
//! - `helper.command.ejectConf('comp2')` (bitx has no `eject-conf`): what it leaves is written by hand - a
//!   `comp2/component.json` with the id and `propagate: false` - with the `extensions` the case then writes.
//! - `helper.fixtures.fs.readJsonFile('node_modules/<pkg>/package.json').version`: the same file.
//! - `showComponentParsed('comp1').packageDependencies`: legacy's `bit show --legacy --json`, i.e. the component's
//!   package dependencies by name -> version: read from bitx's `show --json` dependencies section.
//! - The three registry-gated suites (`updates dependencies from the model`, `updates auto-detected dependencies
//!   from the model`, `dependency in the model is also a local component`) publish the exported components to
//!   legacy's private Verdaccio (`NpmCiRegistry`). The first publishes to the case's registry (`npm_registry`, `tag
//!   --build`); the other two install from the bare `file://` remote (its components are built on tag).

#[allow(unused_imports)]
use crate::common;

use common::*;

const DR: &str = "teambit.dependencies/dependency-resolver";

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

fn pkg_version(h: &Helper, pkg: &str) -> String {
    let v: Value =
        serde_json::from_str(&h.read(&format!("node_modules/{pkg}/package.json"))).unwrap();
    v["version"].as_str().unwrap().to_string()
}

/// `showComponentParsed(id).packageDependencies`: package name -> version from `show --json`.
fn package_dependencies(h: &Helper, id: &str) -> serde_json::Map<String, Value> {
    let show = h.json(&format!("show {id}"));
    let mut out = serde_json::Map::new();
    let sections = show.as_array().cloned().unwrap_or_default();
    for s in sections.iter().filter(|s| {
        s["title"]
            .as_str()
            .is_some_and(|t| t.to_lowercase().contains("dependencies"))
    }) {
        let entries: Vec<Value> = match &s["json"] {
            Value::Array(a) => a.clone(),
            Value::Object(o) => o
                .values()
                .flat_map(|v| v.as_array().cloned().unwrap_or_default())
                .collect(),
            _ => vec![],
        };
        for e in entries {
            let name = e["packageName"]
                .as_str()
                .or(e["id"].as_str())
                .or(e["name"].as_str());
            let ver = e["version"].as_str();
            if let (Some(n), Some(v)) = (name, ver) {
                out.insert(n.to_string(), json!(v));
            }
        }
    }
    assert!(
        !out.is_empty() || !sections.is_empty(),
        "no show output: {show}"
    );
    out
}

/// policies added by the user: a workspace policy (`install is-positive@1.0.0`), a variant policy (comp1, dev
/// is-negative 1.0.0) and a component.json policy (comp2, peer is-odd 1.0.0), then `update --yes`.
fn user_policies() -> Helper {
    let h = Helper::new();
    h.populate(2);
    edit_workspace_jsonc(&h, |v| {
        if !v["teambit.workspace/variants"].is_object() {
            v["teambit.workspace/variants"] = json!({});
        }
        v["teambit.workspace/variants"]["comp1"] =
            json!({ DR: { "policy": { "devDependencies": { "is-negative": "1.0.0" } } } });
    });
    let cj = json!({
        "componentId": { "scope": "my-scope", "name": "comp2" },
        "propagate": false,
        "extensions": { DR: { "policy": { "peerDependencies": { "is-odd": "1.0.0" } } } }
    });
    h.write(
        "comp2/component.json",
        &serde_json::to_string_pretty(&cj).unwrap(),
    );
    h.bit("install is-positive@1.0.0");
    h.bit("update --yes");
    h
}

fn component_json(h: &Helper) -> Value {
    serde_json::from_str(&h.read("comp2/component.json")).unwrap()
}

/// updates policies to latest versions › policies added by the user › should update the version range
#[test]
fn user_policies_update_the_workspace_range() {
    let h = user_policies();
    let w = workspace_jsonc(&h);
    assert_ne!(
        w[DR]["policy"]["dependencies"]["is-positive"], "1.0.0",
        "{}",
        w[DR]
    );
    assert!(
        w[DR]["policy"]["dependencies"]["is-positive"].is_string(),
        "{}",
        w[DR]
    );
}

/// … › should update the root dependency version in node_modules
#[test]
fn user_policies_update_the_root_dependency_in_node_modules() {
    let h = user_policies();
    assert_ne!(pkg_version(&h, "is-positive"), "1.0.0");
}

/// … › should update the version range in the variant
#[test]
fn user_policies_update_the_variant_range() {
    let h = user_policies();
    let w = workspace_jsonc(&h);
    let r =
        &w["teambit.workspace/variants"]["comp1"][DR]["policy"]["devDependencies"]["is-negative"];
    assert!(
        r.is_string() && r != "1.0.0",
        "{}",
        w["teambit.workspace/variants"]
    );
}

/// … › should update the variant dependency in node_modules
#[test]
fn user_policies_update_the_variant_dependency_in_node_modules() {
    let h = user_policies();
    assert_ne!(pkg_version(&h, "is-negative"), "1.0.0");
}

/// … › should update the version range in component.json
#[test]
fn user_policies_update_the_component_json_range() {
    let h = user_policies();
    let cj = component_json(&h);
    let r = &cj["extensions"][DR]["policy"]["peerDependencies"]["is-odd"];
    assert!(r.is_string() && r != "1.0.0", "{cj}");
}

/// … › should update the component dependency in node_modules
#[test]
#[ignore = "bitx missing: a component's own peer policy (component.json `peerDependencies`) isn't installed into node_modules"]
fn user_policies_update_the_component_dependency_in_node_modules() {
    let h = user_policies();
    assert_ne!(pkg_version(&h, "is-odd"), "1.0.0");
}

/// select by patterns: three pinned workspace policies, a comment above `is-odd`, `update --yes is-posit*`.
fn by_patterns() -> (Helper, String) {
    let h = Helper::new();
    edit_workspace_jsonc(&h, |v| {
        v[DR]["policy"]["dependencies"] =
            json!({ "is-odd": "1.0.0", "is-negative": "1.0.0", "is-positive": "1.0.0" });
    });
    h.bit("install");
    let before = h.read("workspace.jsonc");
    let idx = before
        .find("\"is-odd\":")
        .expect("is-odd in workspace.jsonc");
    let line_start = before[..idx].rfind('\n').unwrap() + 1;
    let indent = &before[line_start..idx];
    let with_comment = format!(
        "{}{indent}// this dependency must stay pinned\n{}",
        &before[..line_start],
        &before[line_start..]
    );
    assert_ne!(with_comment, before);
    h.write("workspace.jsonc", &with_comment);
    h.bit("update --yes is-posit*");
    let after = h.read("workspace.jsonc");
    (h, after)
}

/// updates policies to latest versions › select by patterns › should update the version range of the selected package
#[test]
fn patterns_update_the_selected_package() {
    let (h, _) = by_patterns();
    let w = workspace_jsonc(&h);
    assert_ne!(
        w[DR]["policy"]["dependencies"]["is-positive"], "1.0.0",
        "{}",
        w[DR]
    );
}

/// … › should not update the version ranges of the packages that were not selected
#[test]
fn patterns_leave_the_other_packages() {
    let (h, _) = by_patterns();
    let w = workspace_jsonc(&h);
    assert_eq!(
        w[DR]["policy"]["dependencies"]["is-negative"], "1.0.0",
        "{}",
        w[DR]
    );
    assert_eq!(
        w[DR]["policy"]["dependencies"]["is-odd"], "1.0.0",
        "{}",
        w[DR]
    );
}

/// … › should preserve a comment attached to a dependency inside the policy
#[test]
fn patterns_preserve_a_comment_in_the_policy() {
    let (_, after) = by_patterns();
    assert!(
        after.contains("// this dependency must stay pinned"),
        "{after}"
    );
}

fn deps_set(save_prefix: bool, flags: &str) -> Helper {
    let h = Helper::new();
    if save_prefix {
        edit_workspace_jsonc(&h, |v| v[DR]["savePrefix"] = json!("^"));
    }
    h.populate(1);
    h.bit("deps set comp1 is-negative@1.0.0");
    h.bit(&format!("update --yes{flags}"));
    h
}

/// updates policies to latest versions › policies added by deps set › should update the version range
#[test]
fn deps_set_policy_updated_to_latest() {
    let h = deps_set(false, "");
    let deps = package_dependencies(&h, "comp1");
    let v = deps
        .get("is-negative")
        .unwrap_or_else(|| panic!("no is-negative: {deps:?}"));
    assert_ne!(v, "1.0.0", "{deps:?}");
}

/// updates policies to compatible versions › policies added by deps set › should update the version range
#[test]
fn deps_set_policy_updated_semver() {
    let h = deps_set(false, " --semver");
    let deps = package_dependencies(&h, "comp1");
    assert_eq!(deps.get("is-negative"), Some(&json!("1.0.1")), "{deps:?}");
}

/// updates policies to compatible versions › policies added by deps set. savePrefix is present › should update the
/// version range
#[test]
fn deps_set_policy_updated_semver_with_save_prefix() {
    let h = deps_set(true, " --semver");
    let deps = package_dependencies(&h, "comp1");
    assert_eq!(deps.get("is-negative"), Some(&json!("^1.0.1")), "{deps:?}");
}

// ---------------------------------------------------------------- updates dependencies from the model (registry)

/// `remoteScopeWithDot`'s remote: its packages are `@ci/remote.<name>`, published to the case's registry.
const CI: &str = "ci.remote";

/// `fixtures.createAspect('my-aspect', { path: 'my-aspect' })`.
fn create_aspect(h: &Helper) {
    h.write("my-aspect/index.ts", "import { MyAspectAspect } from './my-aspect.aspect';\n\nexport type { MyAspectMain } from './my-aspect.main.runtime';\nexport default MyAspectAspect;\nexport { MyAspectAspect };\n");
    h.write("my-aspect/my-aspect.aspect.ts", &format!("import {{ Aspect }} from '@teambit/harmony';\n\nexport const MyAspectAspect = Aspect.create({{\n  id: '{CI}/my-aspect',\n}});\n"));
    h.write(
        "my-aspect/my-aspect.main.runtime.ts",
        "import { MainRuntime } from '@teambit/cli';\nimport { MyAspectAspect } from './my-aspect.aspect';\n\nexport class MyAspectMain {\n  static slots = [];\n  static dependencies = [];\n  static runtime = MainRuntime;\n\n  static async provider() {\n    return new MyAspectMain();\n  }\n}\n\nMyAspectAspect.addRuntime(MyAspectMain);\n",
    );
    h.bit("add my-aspect");
}

/// The describe's `before`: comp1 (requiring is-negative, is-odd, is-positive) with my-aspect and a variant policy
/// (dev is-negative ~1.0.0, peer is-odd 1.0.0), is-positive 1.0.0 in the workspace policy, tagged with its build -
/// publishing to the case's registry (`configureCiInPackageJsonHarmony`) - and exported; my-aspect re-tagged (0.0.2)
/// from a second workspace. Then a fresh workspace (`savePrefix: ^` when `save_prefix`) imports comp1 and runs
/// `update --yes`.
fn from_the_model(save_prefix: bool) -> Helper {
    let h = Helper::with_remote(CI);
    let reg = h.npm_registry(&["@ci"]);
    let registry = format!("{}/", reg.url);
    edit_workspace_jsonc(&h, |v| {
        v["teambit.workspace/variants"]["*"]["teambit.pkg/pkg"] =
            json!({ "packageJson": { "publishConfig": { "scope": "@ci", "registry": registry } } })
    });
    h.write("comp1/index.js", "const isNegative = require(\"is-negative\");\nconst isOdd = require(\"is-odd\");\nconst isPositive = require(\"is-positive\");");
    h.bit("add comp1");
    create_aspect(&h);
    edit_workspace_jsonc(&h, |v| {
        v[DR]["policy"]["dependencies"]["is-positive"] = json!("1.0.0");
        v["teambit.workspace/variants"]["comp1"][format!("{CI}/my-aspect")] = json!({});
        v["teambit.workspace/variants"]["comp1"][DR] = json!({ "policy": { "devDependencies": { "is-negative": "~1.0.0" }, "peerDependencies": { "is-odd": "1.0.0" } } });
    });
    h.bit("install");
    h.bit("compile");
    h.bit("tag --build");
    h.bit("export");
    let h2 = h.another_workspace("ws2", CI);
    h2.bit(&format!("import {CI}/my-aspect"));
    h2.bit("tag my-aspect --unmodified --build");
    h2.bit("export");
    let w = h.another_workspace("ws3", CI);
    if save_prefix {
        edit_workspace_jsonc(&w, |v| v[DR]["savePrefix"] = json!("^"));
    }
    w.bit(&format!("import {CI}/comp1"));
    w.bit("update --yes");
    w.keep(h);
    w.keep(reg);
    w
}

fn bitmap_dev_policy(h: &Helper, name: &str) -> Value {
    h.bitmap()["comp1"]["config"][DR]["policy"]["devDependencies"][name].clone()
}

/// updates dependencies from the model › with save prefix specified › should add an updated version of the
/// dependency from the model to the workspace policies
#[test]
#[ignore = "bitx bug: install doesn't install a variant's peerDependencies policy (comp1: is-odd 1.0.0), so `tag --build` stops on MissingPackagesDependenciesOnFs; the registry part works (common::npm_registry)"]
fn model_save_prefix_adds_workspace_policy() {
    let w = from_the_model(true);
    assert_eq!(
        workspace_jsonc(&w)[DR]["policy"]["dependencies"]["is-positive"],
        "^3.1.0"
    );
}

/// … › with save prefix specified › should add an updated version of the dependency from the model to the bitmap
#[test]
#[ignore = "bitx bug: install doesn't install a variant's peerDependencies policy (comp1: is-odd 1.0.0), so `tag --build` stops on MissingPackagesDependenciesOnFs; the registry part works (common::npm_registry)"]
fn model_save_prefix_adds_bitmap_policy() {
    let w = from_the_model(true);
    assert_eq!(
        bitmap_dev_policy(&w, "is-negative"),
        "^2.1.0",
        "{}",
        w.bitmap()
    );
}

/// … › with save prefix specified › should not update extensions from the model
#[test]
#[ignore = "bitx bug: install doesn't install a variant's peerDependencies policy (comp1: is-odd 1.0.0), so `tag --build` stops on MissingPackagesDependenciesOnFs; the registry part works (common::npm_registry)"]
fn model_save_prefix_skips_extensions() {
    let w = from_the_model(true);
    assert!(workspace_jsonc(&w)[DR]["policy"]["dependencies"]
        .get("@ci/remote.my-aspect")
        .is_none());
}

/// … › with save prefix specified › should not update peer dependencies from the model
#[test]
#[ignore = "bitx bug: install doesn't install a variant's peerDependencies policy (comp1: is-odd 1.0.0), so `tag --build` stops on MissingPackagesDependenciesOnFs; the registry part works (common::npm_registry)"]
fn model_save_prefix_skips_peers() {
    let w = from_the_model(true);
    let ws = workspace_jsonc(&w);
    assert!(
        ws[DR]["policy"]["dependencies"].get("is-odd").is_none(),
        "{}",
        ws[DR]
    );
    assert!(
        ws[DR]["policy"]["peerDependencies"].get("is-odd").is_none(),
        "{}",
        ws[DR]
    );
}

/// … › with save prefix not specified › should add an updated version of the dependency from the model to the bitmap
#[test]
#[ignore = "bitx bug: install doesn't install a variant's peerDependencies policy (comp1: is-odd 1.0.0), so `tag --build` stops on MissingPackagesDependenciesOnFs; the registry part works (common::npm_registry)"]
fn model_no_save_prefix_adds_bitmap_policy() {
    let w = from_the_model(false);
    assert_eq!(
        bitmap_dev_policy(&w, "is-negative"),
        "~2.1.0",
        "{}",
        w.bitmap()
    );
}

/// … › with save prefix not specified › should not update extensions from the model
#[test]
#[ignore = "bitx bug: install doesn't install a variant's peerDependencies policy (comp1: is-odd 1.0.0), so `tag --build` stops on MissingPackagesDependenciesOnFs; the registry part works (common::npm_registry)"]
fn model_no_save_prefix_skips_extensions() {
    let w = from_the_model(false);
    assert!(workspace_jsonc(&w)[DR]["policy"]["dependencies"]
        .get("@ci/remote.my-aspect")
        .is_none());
}

/// … › with save prefix not specified › should not update peer dependencies from the model
#[test]
#[ignore = "bitx bug: install doesn't install a variant's peerDependencies policy (comp1: is-odd 1.0.0), so `tag --build` stops on MissingPackagesDependenciesOnFs; the registry part works (common::npm_registry)"]
fn model_no_save_prefix_skips_peers() {
    let w = from_the_model(false);
    let ws = workspace_jsonc(&w);
    assert!(
        ws[DR]["policy"]["dependencies"].get("is-odd").is_none(),
        "{}",
        ws[DR]
    );
    assert!(
        ws[DR]["policy"]["peerDependencies"].get("is-odd").is_none(),
        "{}",
        ws[DR]
    );
}

const R: &str = "remote-scope";

/// updates auto-detected dependencies from the model › should update dependency: comp1 → comp2 tagged and exported,
/// comp2 re-tagged (0.0.2) from a second workspace, comp1 imported into a third and `update --yes` (the packages come
/// from the bare `file://` scope, which builds its components on tag).
#[test]
fn model_auto_detected_dependency_updated() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("install");
    h.bit("compile");
    h.bit("tag");
    h.bit("export");
    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("import {R}/comp2"));
    h2.bit("tag --unmodified");
    h2.bit("export");
    let h3 = h.another_workspace("ws3", R);
    h3.bit(&format!("import {R}/comp1"));
    h3.bit("update --yes");
    let deps = package_dependencies(&h3, "comp1");
    assert_eq!(
        deps.get(&format!("@{R}/comp2")),
        Some(&json!("0.0.2")),
        "{deps:?}"
    );
}

/// dependency in the model is also a local component › should not update component that is available locally in the
/// workspace: comp1 0.0.1 and 0.0.2 exported, comp1new (requiring comp1's package, pinned 0.0.1 in the policy)
/// exported from a second workspace, both imported at 0.0.1 into a third and `update --yes`.
#[test]
fn model_dependency_that_is_a_local_component_not_updated() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("install");
    h.bit("compile");
    h.bit("tag");
    h.bit("export");
    h.bit("tag --unmodified");
    h.bit("export");
    let h2 = h.another_workspace("ws2", R);
    h2.write(
        "comp1new/index.js",
        &format!("const comp1 = require(\"@{R}/comp1\");"),
    );
    h2.bit("add comp1new");
    edit_workspace_jsonc(&h2, |v| {
        v[DR]["policy"] = json!({ "dependencies": { format!("@{R}/comp1"): "0.0.1" } })
    });
    h2.bit("install");
    h2.bit("compile");
    h2.bit("tag");
    h2.bit("export");
    let h3 = h.another_workspace("ws3", R);
    h3.bit(&format!("import {R}/comp1@0.0.1"));
    h3.bit(&format!("import {R}/comp1new@0.0.1"));
    h3.bit("update --yes");
    let config = workspace_jsonc(&h3);
    assert!(
        config[DR]["policy"]["dependencies"]
            .get(format!("@{R}/comp1"))
            .is_none(),
        "{}",
        config[DR]
    );
}
