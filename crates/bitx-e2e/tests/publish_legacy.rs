//! Publish (e2e/harmony/publish.e2e.ts): `bit publish`, publishing by the tag/snap pipeline to npm, custom package
//! names, `avoidPublishToNPM`.
//!
//! Translation notes:
//! - legacy's local registry (`NpmCiRegistry`, Verdaccio) is the case's own (`npm_registry`: `bitx scope serve
//!   --allow-publish`), `@ci` routed to it in the case's `~/.npmrc`. The components publish there as legacy's do:
//!   legacy's PublishComponents task runs `npm publish` from the tag/snap pipeline.
//! - bitx's `tag`/`snap` build only when asked (the build runs on Ripple CI after export by default), so the
//!   publishing cases tag and snap with `--build`. bitx has no `publish` command: that case stays ignored, by design.
//! - `remoteScopeWithDot`: the remote is `ci.remote`, its packages `@ci/remote.<name>`. `npm dist-tags ls` is the
//!   registry's packument `dist-tags`. Consuming a package is `npm install` in a fresh directory, then `node app.js`.
//! - 'with custom package name' > 'requiring the package from another component': the `npm install` of the
//!   published package from the local registry is stood in for by its package written into `node_modules`
//!   (`package.json` with the custom name and its `componentId`, as published). `showComponentParsed(…)
//!   .dependencies` = the runtime component dependencies in `show --json`'s dependency-resolver data.
//! - 'prevent publishing to npm when custom-package-name is needed': "tag doesn't throw" = `tag` exits 0 and the
//!   component is at 0.0.1.
//! - `setPackageManager('teambit.dependencies/pnpm')`: dropped (one package manager).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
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

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// 'workspace with TS components' > 'publishing before tag' > 'should throw an error'
#[test]
#[ignore = "by design: no `publish` command, publishing runs on Ripple CI after export"]
fn publishing_before_tag_throws() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    let out = h.fails("publish comp1");
    assert!(
        out.contains(
            "unable to publish the following component(s), please make sure they are exported"
        ),
        "{out}"
    );
    assert!(out.contains("comp1"), "{out}");
}

/// `remoteScopeWithDot`'s remote (`ci.<random>`): its components' packages are `@ci/remote.<name>`, the scope the
/// registry serves.
const CI: &str = "ci.remote";

/// `populateComponentsTS(3)` in the `ci.remote` scope: comp1 → comp2 → comp3 by package name, installed and
/// compiled; the output `app.js` prints (`comp1 and comp2 and comp3`).
fn populate_ts(h: &Helper, n: usize) -> String {
    for i in 1..=n {
        let body = if i == n {
            format!("export default () => 'comp{i}';")
        } else {
            format!("import comp{next} from '@ci/remote.comp{next}';\nexport default () => 'comp{i} and ' + comp{next}();", next = i + 1)
        };
        h.write(&format!("comp{i}/index.ts"), &body);
    }
    for i in (1..=n).rev() {
        h.bit(&format!("add comp{i}"));
    }
    h.bit("install");
    h.bit("compile");
    (1..=n)
        .map(|i| format!("comp{i}"))
        .collect::<Vec<_>>()
        .join(" and ")
}

/// 'workspace with TS components' with `npmCiRegistry.configureCiInPackageJsonHarmony()`: the components publish to
/// the case's registry (`publishConfig`), which `@ci` resolves from.
fn ci_workspace() -> (Helper, NpmRegistry, String) {
    let h = Helper::with_remote(CI);
    let reg = h.npm_registry(&["@ci"]);
    let output = populate_ts(&h, 3);
    let registry = format!("{}/", reg.url);
    edit_workspace_jsonc(&h, |v| {
        v["teambit.workspace/variants"]["*"]["teambit.pkg/pkg"] =
            json!({ "packageJson": { "publishConfig": { "scope": "@ci", "registry": registry } } })
    });
    (h, reg, output)
}

/// `reInitWorkspace` + `npm.initNpm()` + `npm.installNpmPackage(spec)`, then `node app.js` requiring `pkg`: its output.
fn consume(h: &Helper, pkg: &str, spec: &str, app: &str) -> String {
    let dir = h
        .root
        .join(format!("consumer-{}", spec.replace(['/', '@'], "_")));
    std::fs::create_dir_all(&dir).unwrap();
    let npm = |args: &[&str]| {
        let out = std::process::Command::new(node_tool("npm"))
            .args(args)
            .current_dir(&dir)
            .env("HOME", h.root.join("home"))
            .env("USERPROFILE", h.root.join("home"))
            .env(
                "LOCALAPPDATA",
                h.root.join("home").join("AppData").join("Local"),
            )
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "npm {args:?}:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    npm(&["init", "-y"]);
    npm(&[
        "install",
        &format!("{pkg}@{spec}"),
        "--no-audit",
        "--no-fund",
    ]);
    std::fs::write(dir.join("app.js"), app).unwrap();
    let out = std::process::Command::new("node")
        .arg("app.js")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node app.js:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn app_requiring(pkg: &str) -> String {
    format!("const comp1 = require('{pkg}').default;\nconsole.log(comp1())")
}

fn head(h: &Helper, name: &str) -> String {
    let v: Value = serde_json::from_str(&h.bit(&format!("cat-component {CI}/{name}"))).unwrap();
    v["head"].as_str().unwrap().to_string()
}

/// 'publishing the components' > 'automatically by tag pipeline' > 'should publish them successfully and be able to consume them by installing the packages'
/// (bitx's tag builds when asked: `tag --build` runs legacy's tag pipeline, PublishComponents included)
#[test]
fn tag_pipeline_publishes_and_the_package_is_consumable() {
    let (h, reg, output) = ci_workspace();
    h.bit("tag --build");
    assert!(
        reg.packument("@ci/remote.comp1").is_some(),
        "comp1 wasn't published"
    );
    assert_eq!(
        consume(
            &h,
            "@ci/remote.comp1",
            "0.0.1",
            &app_requiring("@ci/remote.comp1")
        ),
        output
    );
}

/// 'publishing the components' > 'automatically by snap pipeline' > 'should publish them successfully using the 0.0.0-snap version and not changing the "latest" tag'
#[test]
fn snap_pipeline_publishes_0_0_0_snap_without_changing_latest() {
    let (h, reg, _) = ci_workspace();
    h.bit("tag --unmodified --ver 1.0.5 --build");
    h.bit("snap --unmodified --build");
    let snap = head(&h, "comp1");
    let tags = reg.packument("@ci/remote.comp1").unwrap()["dist-tags"].clone();
    assert_eq!(tags["latest"], "1.0.5", "{tags}");
    assert_eq!(tags["snap"], json!(format!("0.0.0-{snap}")), "{tags}");
}

/// 'publishing the components' > 'automatically by snap pipeline' > 'should publish them successfully and be able to consume them by installing the packages'
#[test]
fn snap_pipeline_publishes_and_the_package_is_consumable() {
    let (h, _reg, output) = ci_workspace();
    h.bit("tag --unmodified --ver 1.0.5 --build");
    h.bit("snap --unmodified --build");
    let snap = head(&h, "comp1");
    assert_eq!(
        consume(
            &h,
            "@ci/remote.comp1",
            &format!("0.0.0-{snap}"),
            &app_requiring("@ci/remote.comp1")
        ),
        output
    );
}

/// 'publishing the components' > 'using "bit publish"' > 'should publish them successfully and be able to consume them by installing the packages'
#[test]
#[ignore = "by design: no `publish` command (Ripple CI publishes after export; `tag --build` publishes locally)"]
fn bit_publish_publishes_and_the_package_is_consumable() {
    let (h, _reg, output) = ci_workspace();
    h.bit("tag --unmodified --ver 2.0.0");
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("publish {c} --allow-staged"));
    }
    assert_eq!(
        consume(
            &h,
            "@ci/remote.comp1",
            "2.0.0",
            &app_requiring("@ci/remote.comp1")
        ),
        output
    );
}

/// 'publishing the components' > 'with pre-release' > 'should publish with the tag flag and be able to npm install them by the tag name'
#[test]
fn pre_release_is_published_with_its_dist_tag() {
    let (h, _reg, output) = ci_workspace();
    h.bit("tag --unmodified --ver 3.0.0-dev.1 --build");
    assert_eq!(
        consume(
            &h,
            "@ci/remote.comp1",
            "dev",
            &app_requiring("@ci/remote.comp1")
        ),
        output
    );
}

/// 'with custom package name': `ui/button` in `my-scope`, packaged as `react.<random>.ui.button` and published to
/// the registry (`configureCustomNameInPackageJsonHarmony`), tagged with its build.
fn custom_name_workspace() -> (Helper, NpmRegistry, String, String) {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&[]);
    h.write("ui/button.js", "console.log(\"hello button\");");
    h.bit("add ui -i ui/button");
    let registry = format!("{}/", reg.url);
    edit_workspace_jsonc(&h, |v| {
        v["teambit.workspace/variants"]["*"]["teambit.pkg/pkg"] = json!({ "packageJson": { "name": "react.e2e1.{name}", "publishConfig": { "registry": registry } } })
    });
    let out = h.bit("tag --build");
    (h, reg, out, "react.e2e1.ui.button".to_string())
}

/// 'with custom package name' > 'should publish them successfully'
#[test]
fn custom_package_name_is_published() {
    let (_h, reg, out, pkg) = custom_name_workspace();
    assert!(out.contains(&pkg), "{out}");
    assert!(reg.packument(&pkg).is_some(), "{pkg} wasn't published");
}

/// 'with custom package name' > 'installing the component as a package' > 'should be able to consume them by installing the packages'
#[test]
fn custom_package_name_is_consumable() {
    let (h, reg, _, pkg) = custom_name_workspace();
    reg.route_all(&h);
    assert_eq!(
        consume(&h, &pkg, "0.0.1", &format!("require('{pkg}');\n")),
        "hello button"
    );
}

/// 'with custom package name' > 'installing the component as a package' > 'requiring the package from another component' > 'should recognize that the package is a component'
#[test]
fn custom_package_name_package_is_recognized_as_a_component() {
    let h = Helper::new();
    let pkg = "react.e2e1.ui.button";
    h.write(
        &format!("node_modules/{pkg}/package.json"),
        &format!(r#"{{"name": "{pkg}", "version": "0.0.1", "main": "index.js", "componentId": {{"scope": "my-scope", "name": "ui/button", "version": "0.0.1"}}}}"#),
    );
    h.write(
        &format!("node_modules/{pkg}/index.js"),
        "console.log(\"hello button\");",
    );
    h.write(
        "bar/foo.js",
        &format!("const pkg = require('{pkg}'); console.log(pkg);"),
    );
    h.bit("add bar");
    let show = h.json("show bar");
    let deps: Vec<Value> = show
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["title"] == "configuration")
        .flat_map(|s| s["json"].as_array().cloned().unwrap_or_default())
        .filter(|a| a["id"] == DR)
        .flat_map(|a| {
            a["data"]["dependencies"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|d| d["__type"] == "component" && d["lifecycle"] == "runtime")
        .collect();
    assert_eq!(deps.len(), 1, "{deps:?}");
    assert_eq!(deps[0]["id"], "my-scope/ui/button@0.0.1");
}

/// 'prevent publishing to npm when custom-package-name is needed' > 'should not publish to npm'
#[test]
fn avoid_publish_to_npm_tag_does_not_throw() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    edit_workspace_jsonc(
        &h,
        |v| v["teambit.workspace/variants"] = json!({ "*": { "teambit.pkg/pkg": { "packageJson": { "name": "no" }, "avoidPublishToNPM": true } } }),
    );
    h.bit("tag");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
}
