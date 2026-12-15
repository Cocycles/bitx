//! Aspects are installed once per workspace, with peer semantics (Bit's runtime keeps one instance per aspect id):
//! - a workspace aspect is the workspace component for every dependent, whatever version it pins;
//! - any other aspect has one version in the whole install, the highest referenced (newer versions add API);
//! - a pinned version of a workspace component that isn't an aspect still comes from the registry;
//! - a Harmony app's own pinned version of an aspect is the app's, while everything else keeps the workspace's copy;
//! - `"aspectsAsPeers": false` turns the rule off (each dependent's pinned version, as legacy installs them).
//!
//! Offline: the packages are the case's own, from its local npm registry. An aspect package is a Bit component package
//! (`componentId`) whose `dist` has an `*.aspect.js`.

use crate::common;

use common::*;
use std::path::{Path, PathBuf};

fn aspect_pkg(name: &str, version: &str) -> Package {
    let file = name.rsplit(['/', '.']).next().unwrap();
    Package::new(name, version)
        .manifest(
            json!({ "componentId": { "scope": "acme.aspects", "name": file, "version": version } }),
        )
        .file(
            &format!("dist/{file}.aspect.js"),
            &format!("exports.version = '{version}';\n"),
        )
        .file("index.js", &format!("exports.version = '{version}';\n"))
}

fn pkg(name: &str, version: &str, manifest: Value) -> Package {
    Package::new(name, version).manifest(manifest)
}

/// The package name of the workspace component `name` (`node_modules/@<scope>/<name>` after an install).
fn component_package(h: &Helper, name: &str) -> String {
    h.bit("install");
    let nm = h.path("node_modules");
    let scope = std::fs::read_dir(&nm)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .find(|s| s.starts_with('@') && nm.join(s).join(name).join("package.json").exists());
    format!("{}/{name}", scope.expect("the component's package"))
}

/// `…/node_modules/<name>` → `…/node_modules`
fn node_modules_of(dir: &Path, name: &str) -> PathBuf {
    let mut d = dir.to_path_buf();
    for _ in name.split('/') {
        d = d.parent().unwrap().to_path_buf();
    }
    d
}

/// The real directory of `dep` as the root's `pkg` resolves it (its sibling in its `.pnpm` node).
fn dep_of(h: &Helper, pkg: &str, dep: &str) -> PathBuf {
    let dir = h
        .path(&format!("node_modules/{pkg}"))
        .canonicalize()
        .unwrap_or_else(|_| panic!("{pkg} isn't installed"));
    node_modules_of(&dir, pkg)
        .join(dep)
        .canonicalize()
        .unwrap_or_else(|_| panic!("{pkg} has no {dep}"))
}

fn version_at(dir: &Path) -> String {
    let pj: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap()).unwrap();
    pj["version"].as_str().unwrap().to_string()
}

/// The versions of `name` laid out in `node_modules/.pnpm`.
fn pnpm_versions(h: &Helper, name: &str) -> Vec<String> {
    let prefix = format!("{}@", name.replace('/', "+"));
    let mut out: Vec<String> = std::fs::read_dir(h.path("node_modules/.pnpm"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter_map(|d| {
            d.strip_prefix(&prefix)
                .map(|v| v.split('(').next().unwrap().to_string())
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn lock_ids(h: &Helper) -> Vec<String> {
    let s = h.read("bit.lock");
    let v: Value = serde_json::from_str(&s[s.find('{').unwrap()..]).unwrap();
    v["packages"]["resolved"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

/// A workspace aspect (`my-aspect`) with two published versions, and a package pinning each.
fn workspace_aspect_ws() -> (Helper, String) {
    let h = Helper::new();
    h.write(
        "my-aspect/my-aspect.aspect.ts",
        "export const MyAspect = { id: 'my-aspect' };\n",
    );
    h.write(
        "my-aspect/index.ts",
        "export { MyAspect } from './my-aspect.aspect';\n",
    );
    h.bit("add my-aspect");
    let name = component_package(&h, "my-aspect");
    let reg = h.npm_registry(&[]);
    for v in ["0.0.1", "0.0.2"] {
        reg.publish(&h, &aspect_pkg(&name, v));
    }
    reg.publish(
        &h,
        &pkg(
            "pinner-a",
            "1.0.0",
            json!({ "dependencies": { name.as_str(): "0.0.1" } }),
        ),
    );
    reg.publish(
        &h,
        &pkg(
            "pinner-b",
            "1.0.0",
            json!({ "dependencies": { name.as_str(): "0.0.2" } }),
        ),
    );
    reg.route_all(&h);
    reg.route_scope(&h, name.split('/').next().unwrap());
    h.keep(reg);
    (h, name)
}

/// Two packages pinning different published versions of a workspace aspect both get the workspace component.
#[test]
fn a_workspace_aspect_is_the_component_for_every_dependent() {
    let (h, name) = workspace_aspect_ws();
    h.bit("install pinner-a@1.0.0 pinner-b@1.0.0");
    let component = h
        .path(&format!("node_modules/{name}"))
        .canonicalize()
        .unwrap();
    assert!(
        !component.to_string_lossy().contains(".pnpm"),
        "{}",
        component.display()
    );
    assert_eq!(
        dep_of(&h, "pinner-a", &name),
        component,
        "pinner-a's pinned 0.0.1 is the workspace aspect"
    );
    assert_eq!(
        dep_of(&h, "pinner-b", &name),
        component,
        "pinner-b's pinned 0.0.2 is the workspace aspect"
    );
    assert_eq!(
        pnpm_versions(&h, &name),
        Vec::<String>::new(),
        "no registry copy of the workspace aspect"
    );
    assert!(
        !lock_ids(&h)
            .iter()
            .any(|id| id.starts_with(&format!("{name}@0.0."))),
        "{:?}",
        lock_ids(&h)
    );
}

/// `"aspectsAsPeers": false` turns the rule off: each dependent gets the version it pins, as legacy installs them - also
/// after an install with it on, without removing bit.lock.
#[test]
fn with_aspects_as_peers_off_each_dependent_gets_its_pinned_version() {
    let (h, name) = workspace_aspect_ws();
    // installed with the rule on first: bit.lock records the workspace's aspect for both
    h.bit("install pinner-a@1.0.0 pinner-b@1.0.0");
    let component = h
        .path(&format!("node_modules/{name}"))
        .canonicalize()
        .unwrap();
    assert_eq!(dep_of(&h, "pinner-a", &name), component);
    let src = h.read("workspace.jsonc");
    let dr = "\"teambit.dependencies/dependency-resolver\": {";
    assert!(
        src.contains(dr),
        "workspace.jsonc has a dependency-resolver config"
    );
    h.write(
        "workspace.jsonc",
        &src.replacen(dr, &format!("{dr}\n    \"aspectsAsPeers\": false,"), 1),
    );
    // turned off: the packages' entries are resolved again (bit.lock stays)
    h.bit("install");
    assert_eq!(version_at(&dep_of(&h, "pinner-a", &name)), "0.0.1");
    assert_eq!(version_at(&dep_of(&h, "pinner-b", &name)), "0.0.2");
    assert_eq!(pnpm_versions(&h, &name), ["0.0.1", "0.0.2"]);
}

fn aspect_x_registry(h: &Helper) {
    let reg = h.npm_registry(&[]);
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(h, &aspect_pkg("@acme/aspect-x", v));
    }
    reg.publish(
        h,
        &pkg(
            "user-1",
            "1.0.0",
            json!({ "dependencies": { "@acme/aspect-x": "1.0.0" } }),
        ),
    );
    reg.publish(
        h,
        &pkg(
            "user-2",
            "1.0.0",
            json!({ "dependencies": { "@acme/aspect-x": "2.0.0" } }),
        ),
    );
    reg.publish(
        h,
        &pkg(
            "user-3",
            "1.0.0",
            json!({ "dependencies": { "@acme/aspect-x": "2.0.0" } }),
        ),
    );
    // not an aspect: its two versions stay
    reg.publish(
        h,
        &pkg(
            "@acme/lib",
            "1.0.0",
            json!({ "componentId": { "scope": "acme.libs", "name": "lib", "version": "1.0.0" } }),
        ),
    );
    reg.publish(
        h,
        &pkg(
            "@acme/lib",
            "2.0.0",
            json!({ "componentId": { "scope": "acme.libs", "name": "lib", "version": "2.0.0" } }),
        ),
    );
    reg.publish(
        h,
        &pkg(
            "lib-user-1",
            "1.0.0",
            json!({ "dependencies": { "@acme/lib": "1.0.0" } }),
        ),
    );
    reg.publish(
        h,
        &pkg(
            "lib-user-2",
            "1.0.0",
            json!({ "dependencies": { "@acme/lib": "2.0.0" } }),
        ),
    );
    reg.route_all(h);
    h.keep(reg);
}

/// An aspect that isn't a workspace component has one version in the install: the highest referenced.
#[test]
fn an_aspect_has_one_version_in_the_install() {
    let h = Helper::new();
    aspect_x_registry(&h);
    h.bit("install user-1@1.0.0 user-2@1.0.0 user-3@1.0.0 lib-user-1@1.0.0 lib-user-2@1.0.0");
    for user in ["user-1", "user-2", "user-3"] {
        assert_eq!(
            version_at(&dep_of(&h, user, "@acme/aspect-x")),
            "2.0.0",
            "{user}'s aspect-x"
        );
    }
    assert_eq!(pnpm_versions(&h, "@acme/aspect-x"), ["2.0.0"]);
    assert!(
        !lock_ids(&h).contains(&"@acme/aspect-x@1.0.0".to_string()),
        "{:?}",
        lock_ids(&h)
    );
    // a package that isn't an aspect keeps each dependent's version
    assert_eq!(pnpm_versions(&h, "@acme/lib"), ["1.0.0", "2.0.0"]);
    assert_eq!(version_at(&dep_of(&h, "lib-user-1", "@acme/lib")), "1.0.0");
    // and the next install stays where it is
    h.remove("node_modules/.bitx-install.json");
    h.bit("install");
    assert_eq!(pnpm_versions(&h, "@acme/aspect-x"), ["2.0.0"]);
    assert_eq!(version_at(&dep_of(&h, "user-1", "@acme/aspect-x")), "2.0.0");
}

/// A Harmony app (an app file composing aspects) pinning another version of an aspect gets that version, in its own
/// node_modules; every other component and package keeps the workspace's copy.
#[test]
fn a_harmony_apps_pinned_aspect_is_its_own() {
    let h = Helper::new();
    aspect_x_registry(&h);
    h.write("my-app/my-app.bit-app.ts", "import { XAspect } from '@acme/aspect-x';\n\nexport default { name: 'my-app', aspects: [XAspect] };\n");
    h.write("my-app/index.ts", "export {};\n");
    h.write(
        "other/index.ts",
        "import { XAspect } from '@acme/aspect-x';\n\nexport const x = XAspect;\n",
    );
    h.bit("add my-app");
    h.bit("add other");
    h.bit("install user-1@1.0.0 user-2@1.0.0 user-3@1.0.0");
    h.bit("deps set my-app @acme/aspect-x@1.0.0");
    h.bit("deps set other @acme/aspect-x@1.0.0");
    h.bit("install");
    assert_eq!(
        version_at(
            &h.path("node_modules/@acme/aspect-x")
                .canonicalize()
                .unwrap()
        ),
        "2.0.0",
        "the workspace's copy"
    );
    assert_eq!(
        version_at(
            &h.path("my-app/node_modules/@acme/aspect-x")
                .canonicalize()
                .expect("the app's own aspect-x")
        ),
        "1.0.0"
    );
    // a component that isn't an app gets the workspace's copy, whatever it pins
    assert!(
        !h.path("other/node_modules/@acme/aspect-x").exists(),
        "other has no aspect-x of its own"
    );
    assert_eq!(version_at(&dep_of(&h, "user-1", "@acme/aspect-x")), "2.0.0");
}

/// A Harmony app (not snapped) pinning a published version of a workspace aspect gets that version from the registry,
/// in its own node_modules; the root and every package keep the workspace component.
#[test]
fn a_harmony_apps_pin_of_a_workspace_aspect_is_its_own() {
    let (h, name) = workspace_aspect_ws();
    h.write("my-app/my-app.bit-app.ts", &format!("import {{ MyAspect }} from '{name}';\n\nexport default {{ name: 'my-app', aspects: [MyAspect] }};\n"));
    h.write("my-app/index.ts", "export {};\n");
    h.bit("add my-app");
    h.bit("install pinner-a@1.0.0");
    h.bit(&format!("deps set my-app {name}@0.0.2"));
    let out = h.bit("install");
    assert!(
        !out.contains("couldn't resolve"),
        "the workspace aspect isn't looked up on the registry:\n{out}"
    );
    let component = h
        .path(&format!("node_modules/{name}"))
        .canonicalize()
        .unwrap();
    assert!(
        !component.to_string_lossy().contains(".pnpm"),
        "the root keeps the workspace aspect: {}",
        component.display()
    );
    assert_eq!(
        dep_of(&h, "pinner-a", &name),
        component,
        "a package keeps the workspace aspect"
    );
    let own = h
        .path(&format!("my-app/node_modules/{name}"))
        .canonicalize()
        .expect("the app's own version");
    assert!(own.to_string_lossy().contains(".pnpm"), "{}", own.display());
    assert_eq!(version_at(&own), "0.0.2");
    // and it stays on the next install, offline from what's installed
    h.remove("node_modules/.bitx-install.json");
    h.bit("install");
    assert_eq!(
        version_at(
            &h.path(&format!("my-app/node_modules/{name}"))
                .canonicalize()
                .unwrap()
        ),
        "0.0.2"
    );
}

/// Two packages pin an aspect at 1.0.0 and one at 1.1.0, which adds a function its dependent calls: every one gets 1.1.0
/// (not the version most pin - the 1.1.0 dependent would call a function 1.0.0 doesn't have), and the call works.
#[test]
fn an_aspect_gets_its_highest_version_not_the_most_pinned() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    let x = |v: &str, body: &str| {
        Package::new("@acme/aspect-y", v)
            .manifest(json!({ "componentId": { "scope": "acme.aspects", "name": "aspect-y", "version": v } }))
            .file("dist/aspect-y.aspect.js", "exports.Y = 1;\n")
            .file("index.js", body)
    };
    reg.publish(&h, &x("1.0.0", "exports.version = '1.0.0';\n"));
    reg.publish(
        &h,
        &x(
            "1.1.0",
            "exports.version = '1.1.0';\nexports.registerExtra = () => 'registered';\n",
        ),
    );
    reg.publish(
        &h,
        &pkg(
            "old-user-1",
            "1.0.0",
            json!({ "dependencies": { "@acme/aspect-y": "1.0.0" } }),
        ),
    );
    reg.publish(
        &h,
        &pkg(
            "old-user-2",
            "1.0.0",
            json!({ "dependencies": { "@acme/aspect-y": "1.0.0" } }),
        ),
    );
    reg.publish(
        &h,
        &pkg(
            "new-user",
            "1.0.0",
            json!({ "dependencies": { "@acme/aspect-y": "1.1.0" } }),
        )
        .file(
            "index.js",
            "module.exports = require('@acme/aspect-y').registerExtra();\n",
        ),
    );
    reg.route_all(&h);
    h.keep(reg);
    h.bit("install old-user-1@1.0.0 old-user-2@1.0.0 new-user@1.0.0");
    for user in ["old-user-1", "old-user-2", "new-user"] {
        assert_eq!(
            version_at(&dep_of(&h, user, "@acme/aspect-y")),
            "1.1.0",
            "{user}'s aspect-y"
        );
    }
    assert_eq!(pnpm_versions(&h, "@acme/aspect-y"), ["1.1.0"]);
    let out = std::process::Command::new("node")
        .arg("-p")
        .arg("require('new-user')")
        .current_dir(h.path(""))
        .output()
        .expect("node");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "registered",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A Harmony app without a stored graph pinning an aspect: a package it depends on that depends on the aspect gets the
/// app's version in the app's context (a variant linked in the app's node_modules); the workspace's copy of that package
/// keeps the workspace's version.
#[test]
fn a_harmony_apps_packages_get_its_pinned_aspect() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(&h, &aspect_pkg("@acme/aspect-x", v));
    }
    reg.publish(
        &h,
        &pkg(
            "user-2",
            "1.0.0",
            json!({ "dependencies": { "@acme/aspect-x": "2.0.0" } }),
        ),
    );
    reg.publish(
        &h,
        &pkg(
            "xwrap",
            "1.0.0",
            json!({ "dependencies": { "@acme/aspect-x": "^1.0.0 || ^2.0.0" } }),
        ),
    );
    reg.route_all(&h);
    h.keep(reg);
    h.write("my-app/my-app.bit-app.ts", "import { XAspect } from '@acme/aspect-x';\nimport 'xwrap';\n\nexport default { name: 'my-app', aspects: [XAspect] };\n");
    h.write("my-app/index.ts", "export {};\n");
    h.bit("add my-app");
    h.bit("install user-2@1.0.0 xwrap@1.0.0");
    h.bit("deps set my-app @acme/aspect-x@1.0.0");
    h.bit("install");
    assert_eq!(
        version_at(&dep_of(&h, "xwrap", "@acme/aspect-x")),
        "2.0.0",
        "the workspace's xwrap"
    );
    let own = h
        .path("my-app/node_modules/xwrap")
        .canonicalize()
        .expect("the app's own xwrap");
    let seen = node_modules_of(&own, "xwrap")
        .join("@acme/aspect-x")
        .canonicalize()
        .unwrap();
    assert_eq!(
        version_at(&seen),
        "1.0.0",
        "the app's xwrap sees the app's aspect-x"
    );
}

/// An app whose type only an installed aspect registers - an aspect nothing configures, so legacy never loads it: legacy
/// doesn't know the app and gives it no root (`.bit_roots/<app>`), nor does bitx, though `app list` shows the app.
#[test]
fn an_app_of_a_type_legacy_does_not_load_gets_no_root() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    let mut aspect = Package::new("@acme/edge.edge-host", "1.0.0");
    for (path, content) in edge_host_package_files() {
        aspect = if path == "package.json" {
            aspect.manifest(serde_json::from_str(&content).unwrap())
        } else {
            aspect.file(path, &content)
        };
    }
    reg.publish(&h, &aspect);
    reg.route_all(&h);
    edge_host_app_component(&h);
    // (an app of a core type, which legacy knows: it gets its root)
    h.write("gate/gate.bit-app.ts", "export default { name: 'gate' };\n");
    h.write("gate/index.ts", "export {};\n");
    h.bit("add gate");
    let src = h.read("workspace.jsonc");
    let dr = "\"teambit.dependencies/dependency-resolver\": {";
    assert!(
        src.contains(dr),
        "workspace.jsonc has a dependency-resolver config"
    );
    h.write(
        "workspace.jsonc",
        &src.replacen(
            dr,
            &format!("{dr}\n    \"rootComponents\": true,\n    \"legacyRoots\": true,"),
            1,
        ),
    );
    h.bit("install @acme/edge.edge-host@1.0.0");
    let apps = h.json("app list");
    assert_eq!(
        apps.as_array().map(|a| a.len()),
        Some(2),
        "both apps are listed: {apps}"
    );
    let roots: Vec<String> = std::fs::read_dir(h.path("node_modules/.bit_roots"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        roots.iter().any(|r| r.ends_with("_gate")),
        "no app root for gate: {roots:?}"
    );
    assert!(
        !roots.iter().any(|r| r.ends_with("_portal")),
        "an app root for portal: {roots:?}"
    );
}
