//! `bitx sign` (legacy `teambit.scope/sign`, what Ripple CI runs): from a bare scope, the components snapped without
//! a build are imported and built (natively where their whole pipeline runs natively, else through Bit's runtime),
//! their Versions recorded as legacy records them: the builder data, `buildStatus`, and a `modified` entry
//! `sign. buildStatus: <status>`. `--partial` builds natively what it can, skipping the rest, and records a failed
//! build, never to bit.cloud.
//! Without `--save-locally` the scope keeps its Versions as they were; an already-built version is skipped unless
//! `--rebuild`; a workspace is refused; `--save-exit-code-file` writes the exit code as Ripple reads it.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

/// A component snapped without its build and exported: (the case, its `id@hash`).
fn exported_unbuilt() -> (Helper, String) {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer: number = 42;\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/comp1"));
    let head = comp["head"].as_str().unwrap_or_else(|| panic!("no head: {comp}")).to_string();
    (h, format!("{R}/comp1@{head}"))
}

/// `bitx export`, its core envs' scope not checked (they're built into bitx; no `cocycles.envs` scope in these cases).
fn export_without_envs(h: &Helper) {
    let r = h.run_with("export", &[("BITX_EXPORT_BITX_ENVS", "1")]);
    assert!(r.ok, "bit export failed:\n{}", r.out);
}

/// A fresh bare scope (Ripple's `/tmp/scope-fs`) connected to the remote.
fn signer(h: &Helper, name: &str) -> PathBuf {
    let dir = h.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let out = bitx(h, &dir, &format!("init --bare {name}"));
    assert!(out.0, "{}", out.1);
    let p = dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", h.root.join(R).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    dir
}

/// `bitx <line>` in `dir` as the case's user: (succeeded, stdout and stderr).
fn bitx(h: &Helper, dir: &Path, line: &str) -> (bool, String) {
    bitx_home(&h.root.join("home"), dir, line)
}

/// [`bitx`] with HOME at `home`.
fn bitx_home(home: &Path, dir: &Path, line: &str) -> (bool, String) {
    let out = Command::new(bin()).current_dir(dir).args(line.split_whitespace()).env("HOME", home).env("USERPROFILE", home).env("LOCALAPPDATA", home.join("AppData").join("Local")).env("CI", "1").envs(toolchain_env()).env_remove("BITX_DEBUG").output().unwrap();
    (out.status.success(), strip_ansi(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
}

/// `bitx <line>` in `dir` whose output is JSON.
fn cat(h: &Helper, dir: &Path, line: &str) -> Value {
    let (ok, out) = bitx(h, dir, line);
    assert!(ok, "bitx {line}:\n{out}");
    serde_json::from_str(&out[out.find(['[', '{']).unwrap_or(0)..]).unwrap_or_else(|e| panic!("bitx {line}: {e}\n{out}"))
}

/// An object's content in `scope` (`bitx cat-object <hash>`: a Source's bytes as they are).
fn cat_raw(h: &Helper, scope: &Path, hash: &str) -> Vec<u8> {
    let home = h.root.join("home");
    let out = Command::new(bin()).current_dir(scope).args(["cat-object", hash]).env("HOME", &home).env("USERPROFILE", &home).env("CI", "1").env_remove("BITX_DEBUG").output().unwrap();
    assert!(out.status.success(), "cat-object {hash}: {}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

fn version(h: &Helper, scope: &Path, id: &str) -> Value {
    cat(h, scope, &format!("cat-component {id} --scope {}", scope.display()))
}

fn builder_data(v: &Value) -> Value {
    v["extensions"].as_array().into_iter().flatten().find(|e| e["name"] == "teambit.pipelines/builder").map(|e| e["data"].clone()).unwrap_or(Value::Null)
}

/// A pipeline with tasks bitx doesn't run natively (here the env's preview) is built through Bit's runtime, its whole
/// pipeline as `bitx build` runs it, and recorded as legacy's sign records it: the builder data (the pipeline report
/// with GeneratePreview, the artifacts with their files, the aspects data), `buildStatus`, the `modified` entry.
#[test]
fn sign_builds_a_pipeline_with_tasks_it_does_not_run_natively_through_bits_runtime() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let exit_file = h.root.join("exit-code.json");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally --legacy-output --save-exit-code-file {}", exit_file.display()));
    assert!(ok, "{out}");
    assert!(!out.contains("can't build these components natively yet") && !out.contains("--partial"), "{out}");
    assert!(out.contains("the following 1 component(s) were signed with build-status \"succeed\""), "{out}");
    assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(&exit_file).unwrap()).unwrap(), json!({ "exitCode": 0 }));
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{v}");
    assert_eq!(v["modified"].as_array().and_then(|m| m.last()).map(|e| e["message"].clone()), Some(json!("sign. buildStatus: succeed")), "{v}");
    let data = builder_data(&v);
    let tasks: Vec<&str> = data["pipeline"].as_array().into_iter().flatten().filter_map(|t| t["taskName"].as_str()).collect();
    for task in ["GeneratePreview", "PackComponents"] {
        assert!(tasks.contains(&task), "{task}: {data}");
    }
    assert!(data["pipeline"].as_array().unwrap().iter().all(|t| t["errors"].as_array().is_none_or(|e| e.is_empty())), "{data}");
    // the artifacts' files are objects of the scope (the package tarball among them), the pkg task's aspects data
    let artifacts = data["artifacts"].as_array().unwrap_or_else(|| panic!("no artifacts: {data}"));
    let pkg = artifacts.iter().find(|a| a["name"] == "package tar file").unwrap_or_else(|| panic!("no package: {data}"));
    let tgz = pkg["files"][0]["file"].as_str().unwrap();
    assert!(scope.join("objects").join(&tgz[..2]).join(&tgz[2..]).exists(), "{pkg}");
    assert!(data["aspectsData"].as_array().into_iter().flatten().any(|d| d["aspectId"] == "teambit.pkg/pkg" && d["data"]["pkgJson"].is_object()), "{data}");
}

/// A build through Bit's runtime that fails is recorded as legacy's sign records one: `buildStatus` failed, the
/// pipeline report with the failed task's errors.
#[test]
fn a_failing_build_through_bits_runtime_records_a_failed_build() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer: string = 42;\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    h.bit("export");
    let head = cat(&h, &h.ws, &format!("cat-component {R}/comp1"))["head"].as_str().unwrap().to_string();
    let id = format!("{R}/comp1@{head}");
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally --legacy-output"));
    assert!(!ok, "{out}");
    assert!(out.contains("TS2322"), "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "failed", "{v}");
    assert_eq!(v["modified"].as_array().and_then(|m| m.last()).map(|e| e["message"].clone()), Some(json!("sign. buildStatus: failed")), "{v}");
    let data = builder_data(&v);
    let failed = data["pipeline"].as_array().into_iter().flatten().find(|t| t["errors"].as_array().is_some_and(|e| !e.is_empty()));
    assert!(failed.is_some(), "the failed task in the report: {data}");
}

/// A sign through Bit's runtime (a classic workspace, its env's pipeline run by the env runtime) records a tested
/// component's test results as legacy's TesterTask does: the tester's aspects data `{ tests }` and the `junit`
/// artifact (`artifacts/__bit_junit.xml`), its file an object of the scope.
#[test]
fn a_sign_through_bits_runtime_records_the_junit_artifact() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer: number = 42;\n");
    h.write("comp1/index.spec.ts", "import { answer } from './index';\n\nit('answers', () => {\n  expect(answer).toBe(42);\n});\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    h.bit("export");
    let head = cat(&h, &h.ws, &format!("cat-component {R}/comp1"))["head"].as_str().unwrap().to_string();
    let id = format!("{R}/comp1@{head}");
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally --legacy-output"));
    assert!(ok, "{out}");
    let data = builder_data(&version(&h, &scope, &id));
    let tests = data["aspectsData"].as_array().into_iter().flatten().find(|d| d["aspectId"] == "teambit.defender/tester").cloned();
    assert!(tests.is_some_and(|t| t["data"]["tests"]["testFiles"].as_array().is_some_and(|f| !f.is_empty())), "no tests recorded: {data}");
    let junit = data["artifacts"].as_array().into_iter().flatten().filter(|a| a["name"] == "junit").cloned().collect::<Vec<_>>();
    assert_eq!(junit.len(), 1, "one junit artifact: {data}");
    assert_eq!(junit[0]["files"][0]["relativePath"], "artifacts/__bit_junit.xml", "{data}");
    let hash = junit[0]["files"][0]["file"].as_str().unwrap();
    assert!(scope.join("objects").join(&hash[..2]).join(&hash[2..]).exists(), "{data}");
}

/// An aspect component registering the app type `local-app`, whose apps' build writes a local file only (nothing
/// deployed or pushed): its main runtime registers the type with the application aspect.
const LOCAL_APP_TYPE_MAIN: &str = r#"const fs = require('fs');
const path = require('path');
const { MainRuntime } = require('@teambit/cli');
const { ApplicationAspect } = require('@teambit/application');
const { LocalAppTypeAspect } = require('./local-app-type.aspect');

class LocalAppType {
  constructor() {
    this.name = 'local-app';
  }
  createApp(options) {
    return new LocalApp(options);
  }
}

class LocalApp {
  constructor(options) {
    this.name = options.name;
  }
  async run() {
    return { port: 0 };
  }
  async build(context) {
    const out = path.join(context.capsule.path, context.artifactsDir, this.name);
    fs.mkdirSync(out, { recursive: true });
    fs.writeFileSync(path.join(out, 'index.html'), `<h1>${this.name}</h1>\n`);
    return { metadata: { built: this.name } };
  }
}

class LocalAppTypeMain {
  static async provider([application]) {
    application.registerAppType(new LocalAppType());
    return new LocalAppTypeMain();
  }
}
LocalAppTypeMain.runtime = MainRuntime;
LocalAppTypeMain.dependencies = [ApplicationAspect];
LocalAppTypeAspect.addRuntime(LocalAppTypeMain);
exports.LocalAppTypeMain = LocalAppTypeMain;
"#;

/// The aspect `apptype` (its main runtime `main`: [`LOCAL_APP_TYPE_MAIN`]) tagged with its build and exported, and the
/// app `my-app` (`my-app.local-app.js`, the aspect among its own aspects - nothing in workspace.jsonc) snapped without
/// its build and exported: (the case, the app's `id@hash`).
fn exported_unbuilt_app_of_an_aspects_type(main: &str) -> (Helper, String) {
    let h = Helper::with_remote(R);
    h.write("apptype/index.js", "const { LocalAppTypeAspect } = require('./local-app-type.aspect');\nexports.LocalAppTypeAspect = LocalAppTypeAspect;\nexports.default = LocalAppTypeAspect;\n");
    h.write("apptype/local-app-type.aspect.js", &format!("const {{ Aspect }} = require('@teambit/harmony');\nexports.LocalAppTypeAspect = Aspect.create({{ id: '{R}/apptype' }});\n"));
    h.write("apptype/local-app-type.main.runtime.js", main);
    h.bit("add apptype");
    // (Bit's runtime's own harmony: one copy of it)
    h.bit("install @teambit/harmony@0.4.12");
    h.bit("tag apptype -m app-type");
    h.bit("export");
    h.write("my-app/my-app.local-app.js", "module.exports = { name: 'my-app' };\nmodule.exports.default = module.exports;\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.local-app.js');\n");
    h.bit("add my-app");
    let text = h.read(".bitmap");
    let start = text.find("{\n").unwrap();
    let mut bitmap: Value = serde_json::from_str(&text[start..]).unwrap();
    bitmap["my-app"]["config"] = json!({ format!("{R}/apptype@0.0.1"): {} });
    h.write(".bitmap", &format!("{}{}\n", &text[..start], serde_json::to_string_pretty(&bitmap).unwrap()));
    h.bit("snap my-app --skip-build -m app");
    h.bit("export");
    let head = cat(&h, &h.ws, &format!("cat-component {R}/my-app"))["head"].as_str().unwrap().to_string();
    (h, format!("{R}/my-app@{head}"))
}

/// An app whose type a non-core aspect registers (one of the component's own aspects): the sign loads the component's
/// aspects before it builds, as legacy's does, so build_application builds the app - its `app-build-<name>` artifact
/// with the app's files, the application aspect's data, the task in the pipeline report.
#[test]
fn an_app_of_an_aspects_type_is_built_by_the_sign() {
    let (h, id) = exported_unbuilt_app_of_an_aspects_type(LOCAL_APP_TYPE_MAIN);
    let scope = signer(&h, "signer");
    let (ok, out) = bitx_home(&canonical_home(&h), &scope, &format!("sign {id} --save-locally --legacy-output"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{v}");
    let data = builder_data(&v);
    let tasks: Vec<&str> = data["pipeline"].as_array().into_iter().flatten().filter_map(|t| t["taskName"].as_str()).collect();
    assert!(tasks.contains(&"build_application"), "{data}");
    let app = data["artifacts"].as_array().into_iter().flatten().find(|a| a["name"] == "app-build-my-app").unwrap_or_else(|| panic!("no app build artifact: {data}"));
    assert!(app["files"].as_array().unwrap().iter().any(|f| f["relativePath"].as_str().unwrap().ends_with("my-app/index.html")), "{app}");
    assert!(data["aspectsData"].as_array().into_iter().flatten().any(|d| d["aspectId"] == "teambit.harmony/application"), "{data}");
}

/// The aspect registering the app's type can't be loaded (its main runtime throws): the sign fails naming it, and
/// records no build - never a `succeed` without the app's build.
#[test]
fn an_app_whose_types_aspect_cant_load_fails_the_sign() {
    let (h, id) = exported_unbuilt_app_of_an_aspects_type("throw new Error('the app type aspect is broken');\n");
    let scope = signer(&h, "signer");
    let (ok, out) = bitx_home(&canonical_home(&h), &scope, &format!("sign {id} --save-locally --legacy-output"));
    assert!(!ok, "{out}");
    assert!(out.contains(&format!("couldn't load the aspects of {R}/my-app")) && out.contains(&format!("{R}/apptype@0.0.1")), "{out}");
    let v = version(&h, &scope, &id);
    assert_ne!(v["buildStatus"], "succeed", "{v}");
    assert!(builder_data(&v)["pipeline"].as_array().is_none_or(|p| p.is_empty()), "{v}");
}

/// The aspect loads but registers no app type (here: never, its registration behind a variable nothing sets), while
/// the app's Version records the app: build_application builds nothing for it, and the sign fails saying so - the
/// version is never recorded `succeed` without its app's build.
#[test]
fn an_app_build_application_builds_nothing_for_fails_the_sign() {
    let main = LOCAL_APP_TYPE_MAIN.replace("    application.registerAppType(new LocalAppType());", "    if (process.env.BITX_E2E_NEVER_SET) application.registerAppType(new LocalAppType());");
    let (h, id) = exported_unbuilt_app_of_an_aspects_type(&main);
    let app = cat(&h, &h.ws, &format!("cat-component {id}"));
    let recorded = app["extensions"].as_array().unwrap().iter().any(|e| e["name"] == "teambit.harmony/application" && e["data"]["appName"] == "my-app");
    assert!(recorded, "the snap records the app: {app}");
    let scope = signer(&h, "signer");
    let (ok, out) = bitx_home(&canonical_home(&h), &scope, &format!("sign {id} --save-locally --legacy-output"));
    assert!(!ok, "{out}");
    assert!(out.contains("build_application built nothing for the app \"my-app\""), "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "failed", "{v}");
}

/// A dependency's package the install can't resolve (here: a component version tagged without its build, so its scope
/// has no package for it) stops the sign at the install, naming it - not a build failing late on its imports. With
/// `--partial` (build what it can) the sign goes on, as before.
#[test]
fn an_unresolved_package_stops_the_sign_at_the_install() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.write("comp2/index.ts", "import { one } from '@remote-scope/comp1';\nexport const two: number = one + 1;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag --skip-build -m first");
    h.bit("export");
    let id = format!("{R}/comp2@0.0.1");
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(!ok, "{out}");
    assert!(out.contains("left 1 package unresolved") && out.contains("@remote-scope/comp1"), "{out}");
    assert!(!out.contains("TS2307"), "stopped before the build: {out}");
    let v = version(&h, &scope, &id);
    assert_ne!(v["buildStatus"], "succeed", "{v}");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial --always-succeed"));
    assert!(ok && !out.contains("unresolved - the build can't run"), "{out}");
}

/// The case's HOME by its real path: Bit links the core aspects into its aspect capsules (under HOME) by relative
/// paths computed from HOME as given - through a symlinked temp dir (macOS's /var → /private/var) they'd miss.
/// Without Windows' verbatim prefix (`\\?\C:\...`, what canonicalize returns there): no user's HOME has it, and Node
/// can't load the `--require` preload bitx puts under it (`EISDIR: illegal operation on a directory, lstat 'C:'`).
fn canonical_home(h: &Helper) -> PathBuf {
    let home = fs::canonicalize(h.root.join("home")).unwrap();
    match home.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => home,
    }
}

/// The tests a native build runs are recorded as legacy's TesterTask records them (what Bit Cloud's Tests tab shows):
/// per tested component, the builder's aspects data `{ aspectId: <tester task's aspect>, data: { tests: { testFiles:
/// [{ file, tests: [{ ancestor, name, status, … }], pass, failed, pending, … }], success, start } } }` and the
/// `junit` artifact (`artifacts/__bit_junit.xml`) - a failing test's too; a component without spec files gets neither.
#[test]
fn a_native_sign_records_each_components_test_results() {
    let passing = "describe('passing', () => {\n  it('adds', () => {\n    expect(1 + 1).toBe(2);\n  });\n});\n";
    let failing = "describe('failing', () => {\n  it('breaks', () => {\n    expect(1 + 1).toBe(3);\n  });\n});\n";
    let (h, ids, _reg) = on_getter_env_with(&[("passing", Some(passing)), ("failing", Some(failing)), ("untested", None)]);
    let scope = signer(&h, "signer");
    // (--partial: the env's preview isn't built natively yet; its Jest - the React env's - is)
    let (ok, out) = bitx(&h, &scope, &format!("sign {} --multiple --partial --always-succeed --save-locally", ids.join(" ")));
    assert!(ok, "{out}");
    let tester = |data: &Value| data["aspectsData"].as_array().into_iter().flatten().find(|d| d["aspectId"] == "teambit.defender/tester").cloned();
    let junit = |data: &Value| data["artifacts"].as_array().into_iter().flatten().find(|a| a["name"] == "junit").cloned();

    let data = builder_data(&version(&h, &scope, &ids[0]));
    let tests = tester(&data).unwrap_or_else(|| panic!("no tests recorded: {data}\n{out}"))["data"]["tests"].clone();
    let files = tests["testFiles"].as_array().unwrap_or_else(|| panic!("{tests}"));
    assert_eq!(files.len(), 1, "{tests}");
    assert_eq!(files[0]["file"], "passing.spec.js", "{tests}");
    assert_eq!((files[0]["pass"].as_u64(), files[0]["failed"].as_u64(), files[0]["pending"].as_u64()), (Some(1), Some(0), Some(0)), "{tests}");
    let case = &files[0]["tests"][0];
    assert_eq!((case["ancestor"].clone(), case["name"].clone(), case["status"].clone()), (json!(["passing"]), json!("adds"), json!("passed")), "{tests}");
    assert!(tests["start"].is_u64() && tests["success"].is_boolean(), "{tests}");
    // (before the pkg task's, in the pipeline's order)
    let order: Vec<&str> = data["aspectsData"].as_array().unwrap().iter().filter_map(|d| d["aspectId"].as_str()).collect();
    assert_eq!(order, ["teambit.defender/tester", "teambit.pkg/pkg"], "{data}");
    let j = junit(&data).unwrap_or_else(|| panic!("no junit artifact: {data}"));
    assert_eq!((j["generatedBy"].clone(), j["task"]["id"].clone(), j["files"][0]["relativePath"].clone()), (json!("teambit.defender/tester"), json!("teambit.defender/tester"), json!("artifacts/__bit_junit.xml")), "{j}");
    let hash = j["files"][0]["file"].as_str().unwrap();
    assert!(scope.join("objects").join(&hash[..2]).join(&hash[2..]).exists(), "{j}");

    // a failing test: recorded too, its failure in the case
    let data = builder_data(&version(&h, &scope, &ids[1]));
    let tests = tester(&data).unwrap_or_else(|| panic!("no tests recorded: {data}\n{out}"))["data"]["tests"].clone();
    let file = &tests["testFiles"][0];
    assert_eq!((file["file"].clone(), file["pass"].clone(), file["failed"].clone()), (json!("failing.spec.js"), json!(0), json!(1)), "{tests}");
    assert_eq!(file["tests"][0]["status"], "failed", "{tests}");
    assert!(file["tests"][0]["failureErrOrStr"].as_str().is_some_and(|f| f.contains("toBe")), "{tests}");
    assert!(junit(&data).is_some(), "{data}");

    // no spec files: nothing of the tester's
    let data = builder_data(&version(&h, &scope, &ids[2]));
    assert!(tester(&data).is_none() && junit(&data).is_none(), "{data}");
}

/// `--partial` (benchmarks, tests): the tasks bitx runs natively, the rest named as skipped and the build recorded
/// as failed - on the Version as legacy records a sign: the builder data, `buildStatus`, the `modified` entry.
#[test]
fn partial_sign_builds_what_it_can_and_records_a_failed_build() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial --always-succeed --save-locally --legacy-output"));
    assert!(ok, "{out}");
    assert!(out.contains("--partial: these tasks were skipped") && out.contains("teambit.preview/preview:GeneratePreview"), "{out}");
    assert!(out.contains("the following 1 component(s) were signed with build-status \"failed\""), "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "failed", "{v}");
    let modified = v["modified"].as_array().unwrap_or_else(|| panic!("no modified log: {v}"));
    assert_eq!(modified.last().unwrap()["message"], "sign. buildStatus: failed");
    let data = builder_data(&v);
    let tasks: Vec<&str> = data["pipeline"].as_array().into_iter().flatten().filter_map(|t| t["taskName"].as_str()).collect();
    assert!(tasks.contains(&"PackComponents"), "{data}");
    // the build's workspace is gone
    assert!(fs::read_dir(scope.join("tmp")).map(|d| d.flatten().all(|e| !{ let n = e.file_name().to_string_lossy().to_string(); n.starts_with("sign-") && !n.starts_with("sign-trash-") })).unwrap_or(true));
}

#[test]
fn without_save_locally_the_scope_keeps_its_versions() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial --always-succeed --legacy-output"));
    assert!(ok, "{out}");
    assert!(out.contains("build-status \"failed\""), "{out}");
    let v = version(&h, &scope, &id);
    assert!(v["modified"].as_array().is_none_or(|m| m.iter().all(|e| !e["message"].as_str().unwrap_or("").starts_with("sign."))), "{v}");
    assert!(builder_data(&v)["pipeline"].as_array().is_none_or(|p| p.is_empty()), "{v}");
}

/// A version already built successfully (here: built on snap, a `file://` scope's default) is skipped; `--rebuild`
/// signs it again.
#[test]
fn an_already_built_version_is_skipped_unless_rebuild() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer: number = 42;\n");
    h.bit("add comp1");
    h.bit("snap -m first");
    export_without_envs(&h);
    let head = cat(&h, &h.ws, &format!("cat-component {R}/comp1"))["head"].as_str().unwrap().to_string();
    let id = format!("{R}/comp1@{head}");
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial"));
    assert!(ok, "{out}");
    assert!(out.contains("already signed successfully or marked as skipped") && out.contains("no more components left to sign"), "{out}");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --rebuild --partial --always-succeed --legacy-output"));
    assert!(ok, "{out}");
    assert!(out.contains("were signed with build-status"), "{out}");
}

/// Legacy's `--reuse-capsules` passed out of habit, with no kept sign workspace to reuse: one warning line says it's
/// ignored, and the sign goes on as without it (a new workspace, not kept).
#[test]
fn reuse_capsules_without_a_kept_workspace_is_ignored_with_a_warning() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --reuse-capsules --partial --always-succeed --save-locally --legacy-output"));
    assert!(ok, "{out}");
    assert_eq!(out.matches("--reuse-capsules is ignored").count(), 1, "{out}");
    assert!(out.contains("the following 1 component(s) were signed with build-status \"failed\""), "{out}");
    assert_eq!(version(&h, &scope, &id)["buildStatus"], "failed");
    assert!(!scope.join("tmp/.bitx-last-sign").exists());
}

#[test]
fn sign_refuses_a_workspace() {
    let (h, id) = exported_unbuilt();
    let (ok, out) = bitx(&h, &h.ws, &format!("sign {id}"));
    assert!(!ok && out.contains("not available from a workspace"), "{out}");
}

/// `--push`: the signed Version replaces the remote's copy (its build data only); the signer scope keeps its own.
#[test]
fn push_records_the_build_on_the_remote() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --push --partial --always-succeed"));
    assert!(ok, "{out}");
    let remote = h.root.join(R);
    let v = version(&h, &remote, &id);
    assert_eq!(v["buildStatus"], "failed", "{v}");
    assert_eq!(v["modified"].as_array().and_then(|m| m.last()).map(|e| e["message"].clone()), Some(json!("sign. buildStatus: failed")));
    assert!(builder_data(&v)["pipeline"].as_array().is_some_and(|p| !p.is_empty()), "{v}");
    // the artifacts' files came with it: a workspace importing it gets the built version
    let other = h.another_workspace("ws2", R);
    other.bit(&format!("import {id}"));
    // the signer scope keeps its Version as it was (no --save-locally)
    assert_ne!(version(&h, &scope, &id)["buildStatus"], "failed");
}

/// The workspace that exported a snap imports it again after a remote build (Ripple) recorded the build on the
/// remote's Version: the local Version is replaced by the remote's - newer by its `modified` log (legacy's
/// ObjectsWritable.mergeVersionObject) - though a Version with that hash was already in the local scope.
#[test]
fn import_brings_the_remote_build_of_an_exported_snap() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --push --partial --always-succeed"));
    assert!(ok, "{out}");
    assert_ne!(h.json(&format!("cat-component {id}"))["buildStatus"], "failed");
    h.bit(&format!("import {R}/comp1"));
    let v = h.json(&format!("cat-component {id}"));
    assert_eq!(v["buildStatus"], "failed", "{v}");
    assert_eq!(v["modified"].as_array().and_then(|m| m.last()).map(|e| e["message"].clone()), Some(json!("sign. buildStatus: failed")));
    assert!(builder_data(&v)["pipeline"].as_array().is_some_and(|p| !p.is_empty()), "{v}");
}

/// Bare `import` (all the workspace's components) brings the remote build too.
#[test]
fn bare_import_brings_the_remote_build_of_an_exported_snap() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --push --partial --always-succeed"));
    assert!(ok, "{out}");
    h.bit("import");
    assert_eq!(h.json(&format!("cat-component {id}"))["buildStatus"], "failed");
}

/// `--push` to a scope server (`bitx scope serve`): the put carries the sign, and the server replaces its Version.
#[test]
fn push_over_http_records_the_build_on_the_scope_server() {
    let (h, id) = exported_unbuilt();
    let server = start_scope_server(&h, &h.root.join(R), &[]);
    let scope = signer(&h, "signer");
    let p = scope.join("scope.json");
    let mut sj: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    sj["remotes"][R] = Value::String(server.url.clone());
    fs::write(&p, serde_json::to_string_pretty(&sj).unwrap()).unwrap();
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --push --partial --always-succeed"));
    assert!(ok, "{out}");
    let v = version(&h, &h.root.join(R), &id);
    assert_eq!(v["buildStatus"], "failed", "{v}");
}

/// A reader that panics (`BITX_FAULT=api-panic`: injected in the caught section) is the ExtractApi task's warning:
/// the sign succeeds, says no crash, and bitx.log ends with its normal exit line.
#[test]
fn a_panicking_api_reader_is_a_warning_not_a_crash() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let home = h.root.join("home");
    let report = h.root.join("report.json");
    let run = |extra: &str| {
        let line = format!("sign {id} --partial --always-succeed {extra}");
        let out = Command::new(bin()).current_dir(&scope).args(line.split_whitespace()).env("HOME", &home).env("USERPROFILE", &home).env("LOCALAPPDATA", home.join("AppData").join("Local")).env("CI", "1").envs(toolchain_env()).env("BITX_FAULT", "api-panic").env_remove("BITX_DEBUG").output().unwrap();
        (out.status.success(), strip_ansi(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
    };
    let (ok, out) = run(&format!("--save-report-file {}", report.display()));
    assert!(ok, "{out}");
    assert!(!out.contains("bitx crashed") && !out.contains("panicked at"), "{out}");
    let r: Value = serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
    let api = r["tasks"].as_array().unwrap().iter().find(|t| t["id"] == "teambit.semantics/schema:ExtractApi").unwrap_or_else(|| panic!("{r}"));
    let warnings = api["components"][0]["warnings"].to_string();
    assert!(warnings.contains("its API reader failed: injected fault: api-panic"), "{r}");
    let log = fs::read_to_string(home.join(".bitx/logs/bitx.log")).unwrap();
    assert!(log.contains("warning: a caught panic") && log.contains("injected fault: api-panic"), "{log}");
    assert!(!log.contains("exit 101 (panic)"), "{log}");
    let last_exit = log.lines().rev().find(|l| l.contains("exit ") && l.contains(" after ")).unwrap_or_default();
    assert!(last_exit.contains("exit 0 after"), "{log}");
    // (Ripple's lines: legacy's tasks, ExtractApi's warning on a line of its own)
    let (ok, out) = run("--rebuild --legacy-output");
    assert!(ok, "{out}");
    assert!(out.contains("⚠ [Schema: ExtractApi]") && out.contains("injected fault: api-panic") && out.contains("total 3 tasks"), "{out}");
}

/// The default view: each env's steps (✓ native, ◐ ran but not legacy's yet, ○ skipped) and one verdict;
/// `--save-report-file` writes every step and task as JSON; `--legacy-output` prints legacy's task lines.
#[test]
fn the_default_view_the_legacy_lines_and_the_report() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let report = h.root.join("report.json");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial --always-succeed --save-report-file {}", report.display()));
    assert!(ok, "{out}");
    assert!(out.contains("bitx sign · 1 component · 1 env") && out.contains("✓ compile") && out.contains("✗ failed · 1 signed"), "{out}");
    let r: Value = serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(r["buildStatus"], "failed");
    assert!(r["tasks"].as_array().unwrap().iter().any(|t| t["id"] == "teambit.compilation/compiler:TSCompiler" && t["components"][0]["status"] == "succeed"), "{r}");
    assert!(r["phases"].as_array().unwrap().iter().any(|p| p["name"] == "install"), "{r}");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --rebuild --partial --always-succeed --legacy-output"));
    assert!(ok, "{out}");
    assert!(out.contains("- (1/3) [Compiler: TSCompiler]") && out.contains("✔ (1/3) [Compiler: TSCompiler] Completed successfully in"), "{out}");
    assert!(out.contains("✔ Running build pipeline using 1 environment(s), total 3 tasks."), "{out}");
}

/// A Python project snapped without its build and exported: (the case, its `id@hash`). The workspace takes Python
/// components (as `bitx init` writes it).
fn exported_unbuilt_python() -> (Helper, String) {
    exported_unbuilt_python_with("def fmt(amount: int) -> str:\n    return f\"${amount}\"\n")
}

fn exported_unbuilt_python_with(source: &str) -> (Helper, String) {
    exported_unbuilt_python_locked(source, None)
}

/// … with a uv.lock at the workspace root (`lock`): its snap records the dependency graph read from it.
fn exported_unbuilt_python_locked(source: &str, lock: Option<&str>) -> (Helper, String) {
    exported_unbuilt_python_files(source, lock, &[])
}

fn exported_unbuilt_python_files(source: &str, lock: Option<&str>, files: &[(&str, &str)]) -> (Helper, String) {
    let h = Helper::with_remote(R);
    for (p, c) in files {
        h.write(p, c);
    }
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1));
    h.write("money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\n\n[build-system]\nrequires = [\"setuptools>=61\"]\nbuild-backend = \"setuptools.build_meta\"\n");
    h.write("money/src/acme_money/__init__.py", source);
    if let Some(lock) = lock {
        h.write("uv.lock", lock);
    }
    h.bit("add money --main src/acme_money/__init__.py");
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/money"));
    let head = comp["head"].as_str().unwrap_or_else(|| panic!("no head: {comp}")).to_string();
    (h, format!("{R}/money@{head}"))
}

#[test]
fn sign_builds_a_python_project_with_its_own_toolchain() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let (h, id) = exported_unbuilt_python();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let data = builder_data(&v);
    let tasks: Vec<String> = data["pipeline"].as_array().unwrap().iter().map(|t| format!("{}:{}", t["taskId"].as_str().unwrap(), t["taskName"].as_str().unwrap())).collect();
    assert_eq!(tasks, vec!["python:install", "python:compile", "python:test", "python:wheel", "teambit.semantics/schema:ExtractSchema", "teambit.semantics/schema:ExtractApi", "teambit.preview/preview:GeneratePreview"], "{data}");
    let wheel = data["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "wheel").unwrap_or_else(|| panic!("no wheel artifact: {data}"));
    // the wheel only: not the `.gitignore` `uv build` leaves beside it
    let files = wheel["files"].as_array().unwrap();
    assert!(!files.is_empty() && files.iter().all(|f| f["relativePath"].as_str().unwrap().ends_with(".whl")), "{wheel}");
    assert!(wheel["files"][0]["relativePath"].as_str().unwrap().ends_with(".whl"), "{wheel}");
    // its API schema, recorded as legacy's ExtractSchema records it: what Bit Cloud's API reference reads
    let schema = data["artifacts"].as_array().unwrap().iter().find(|a| a["task"]["id"] == "teambit.semantics/schema" && a["task"]["name"] == "ExtractSchema").unwrap_or_else(|| panic!("no schema artifact: {data}"));
    assert_eq!((schema["name"].as_str(), schema["generatedBy"].as_str(), schema["files"][0]["relativePath"].as_str()), (Some("schema"), Some("teambit.semantics/schema"), Some("artifacts/schema.json")), "{schema}");
    let api = cat(&h, &scope, &format!("cat-object {}", schema["files"][0]["file"].as_str().unwrap()));
    assert_eq!(api["__schema"], "APISchema", "{api}");
    assert_eq!(api["componentId"]["name"], "money", "{api}");
    let fmt = &api["module"]["exports"][0];
    assert_eq!((fmt["__schema"].as_str(), fmt["name"].as_str(), fmt["signature"].as_str()), (Some("FunctionLikeSchema"), Some("fmt"), Some("def fmt(amount: int) -> str")), "{api}");
    assert_eq!(fmt["location"]["filePath"], "src/acme_money/__init__.py", "{api}");
    // and bitx's own API model beside it, under its own task name (legacy reads the schema task's first file)
    let model = data["artifacts"].as_array().unwrap().iter().find(|a| a["task"]["id"] == "teambit.semantics/schema" && a["task"]["name"] == "ExtractApi").unwrap_or_else(|| panic!("no api artifact: {data}"));
    assert_eq!((model["name"].as_str(), model["files"][0]["relativePath"].as_str()), (Some("api"), Some("artifacts/api.json")), "{model}");
    let model = cat(&h, &scope, &format!("cat-object {}", model["files"][0]["file"].as_str().unwrap()));
    assert_eq!((model["format"].as_str(), model["language"].as_str()), (Some("bitx-api/1"), Some("python")), "{model}");
    assert_eq!((model["items"][0]["name"].as_str(), model["items"][0]["kind"].as_str(), model["items"][0]["signature"].as_str()), (Some("fmt"), Some("function"), Some("fmt(amount: int): str")), "{model}");
}

/// The overview Bit Cloud shows of a Python component: its README as a static page - the `GeneratePreview` artifact
/// the scope serves as its preview - with the `teambit.preview/preview` data that points the overview at it.
#[test]
fn sign_writes_a_python_projects_readme_as_its_overview() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let readme = "# acme-money\n\nMoney, **formatted**.\n\n![logo](docs/logo.png)\n\n## Usage\n\n```python\nfrom acme_money import fmt\nprint(fmt(5))\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n<p onclick=\"x()\">hi<script>alert(1)</script></p>\n";
    let (h, id) = exported_unbuilt_python_files("def fmt(amount: int) -> str:\n    return f\"${amount}\"\n", None, &[("money/README.md", readme), ("money/docs/logo.png", "PNG")]);
    // the preview data is the version's own, exported with it (bit.cloud keeps a version's aspects as exported)
    let exported = cat(&h, &h.ws, &format!("cat-component {id}"));
    let at_export = exported["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.preview/preview").unwrap_or_else(|| panic!("no preview data at export: {exported}"));
    assert_eq!(at_export["data"]["strategyName"], "env", "{at_export}");
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let preview = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.preview/preview").unwrap_or_else(|| panic!("no preview data: {v}"));
    assert_eq!(preview["data"]["strategyName"], "env", "{preview}");
    assert_eq!(preview["data"]["doesScaling"], true, "{preview}");
    let data = builder_data(&v);
    let artifact = data["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "preview").unwrap_or_else(|| panic!("no preview artifact: {data}"));
    assert_eq!(artifact["task"], serde_json::json!({ "id": "teambit.preview/preview", "name": "GeneratePreview" }), "{artifact}");
    assert_eq!(artifact["files"][0]["relativePath"], "artifacts/preview/index.html", "{artifact}");
    let page = String::from_utf8(cat_raw(&h, &scope, artifact["files"][0]["file"].as_str().unwrap())).unwrap();
    assert!(page.contains("Money, <strong>formatted</strong>.") && !page.contains("acme-money</h1>"), "{page}");
    assert!(page.contains("<h2 id=\"usage\">") && page.contains("<span class=\"tok-k\">from</span>") && page.contains("<td>1</td>"), "{page}");
    // the README's image inlined from the component's files; its HTML without the handler and script
    assert!(page.contains("src=\"data:image/png;base64,UE5H\""), "{page}");
    assert!(!page.contains("onclick") && !page.contains("alert(1)"), "{page}");
    assert!(page.contains("type:'preview-size'") && page.contains("_DOM_LOADED_"), "{page}");
}

/// A JS component's version records no language overview data (that's a Python, Java or Rust component's own).
#[test]
fn a_js_components_version_records_no_language_overview_data() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.write("comp1/README.md", "# comp1\n\nA JS component.\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/comp1"));
    let head = comp["head"].as_str().unwrap_or_else(|| panic!("no head: {comp}")).to_string();
    let v = cat(&h, &h.ws, &format!("cat-component {R}/comp1@{head}"));
    let preview = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.preview/preview");
    assert!(preview.is_none_or(|p| p["data"]["strategyName"] != "env"), "{preview:?}");
}

/// `tag --build` writes the same overview as the sign: the README page and the preview data.
#[test]
fn tag_build_writes_a_python_projects_readme_as_its_overview() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let h = Helper::with_remote(R);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1));
    h.write("money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\n\n[build-system]\nrequires = [\"setuptools>=61\"]\nbuild-backend = \"setuptools.build_meta\"\n");
    h.write("money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return str(amount)\n");
    h.write("money/README.md", "# acme-money\n\nBuilt **locally**.\n");
    h.bit("add money --main src/acme_money/__init__.py");
    let (ok, out) = bitx(&h, &h.ws, "tag --build -m first");
    assert!(ok, "{out}");
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/money"));
    let head = comp["head"].as_str().unwrap_or_else(|| panic!("no head: {comp}")).to_string();
    let v = cat(&h, &h.ws, &format!("cat-component {R}/money@{head}"));
    let preview = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.preview/preview").unwrap_or_else(|| panic!("no preview data: {v}"));
    assert_eq!(preview["data"]["strategyName"], "env", "{preview}");
    let data = builder_data(&v);
    let artifact = data["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "preview").unwrap_or_else(|| panic!("no preview artifact: {data}"));
    let page = String::from_utf8(cat_raw(&h, &h.ws, artifact["files"][0]["file"].as_str().unwrap())).unwrap();
    assert!(page.contains("Built <strong>locally</strong>."), "{page}");
}

/// A Python project with no README still gets a page: the overview says there's none.
#[test]
fn sign_writes_an_overview_without_a_readme() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let (h, id) = exported_unbuilt_python();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    let data = builder_data(&v);
    let artifact = data["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "preview").unwrap_or_else(|| panic!("no preview artifact: {data}"));
    let page = String::from_utf8(cat_raw(&h, &scope, artifact["files"][0]["file"].as_str().unwrap())).unwrap();
    assert!(page.contains("has no README.md"), "{page}");
}

/// `--tasks`: only those run (a project's tests left out); the others are recorded as skipped, the wheel still built
#[test]
fn sign_runs_only_the_tasks_asked_for() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    // (a failing test: run, it would fail the build)
    let (h, id) = exported_unbuilt_python_files("def fmt(amount: int) -> str:\n    return f\"${amount}\"\n", None, &[("money/tests/test_fmt.py", "def test_fails():\n    assert False\n")]);
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally --tasks python:install,python:compile,python:wheel"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let data = builder_data(&v);
    assert!(data["artifacts"].as_array().unwrap().iter().any(|a| a["name"] == "wheel"), "{data}");
    // (the overview page is a task too: not asked for, not written - reported as skipped)
    assert!(!data["artifacts"].as_array().unwrap().iter().any(|a| a["name"] == "preview"), "{data}");
    assert!(!data["pipeline"].as_array().unwrap().iter().any(|t| t["taskName"] == "GeneratePreview"), "{data}");
    assert!(out.lines().any(|l| l.contains("○ preview") && l.contains("skipped · not among --tasks")), "{out}");
    assert!(out.lines().any(|l| l.contains("○ test") && l.contains("skipped · not among --tasks")), "{out}");
    for asked in ["GeneratePreview", "teambit.preview/preview:GeneratePreview", "teambit.preview/preview"] {
        let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally --rebuild --tasks python:install,{asked}"));
        assert!(ok, "{asked}: {out}");
        let data = builder_data(&version(&h, &scope, &id));
        assert!(data["artifacts"].as_array().unwrap().iter().any(|a| a["name"] == "preview"), "{asked}: {data}");
    }
}

#[test]
fn a_python_project_that_doesnt_compile_records_a_failed_build() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let (h, id) = exported_unbuilt_python_with("def fmt(amount: int) -> str\n    return 1\n");
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally --always-succeed"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "failed", "{out}\n{v}");
    let compile = builder_data(&v)["pipeline"].as_array().unwrap().iter().find(|t| t["taskName"] == "compile").cloned().unwrap();
    assert!(!compile["errors"].as_array().unwrap().is_empty(), "{compile}");
}

/// money requiring six 1.16.0, locked with six's real hashes (`six_hash`: its wheel's)
fn six_lock(six_hash: &str) -> String {
    format!("version = 1\nrequires-python = \">=3.9\"\n\n[[package]]\nname = \"acme-money\"\nversion = \"1.2.0\"\nsource = {{ editable = \"money\" }}\ndependencies = [{{ name = \"six\" }}]\n\n[[package]]\nname = \"six\"\nversion = \"1.16.0\"\nsource = {{ registry = \"https://pypi.org/simple\" }}\nwheels = [{{ url = \"https://files.pythonhosted.org/packages/d9/5a/e7c31adbe875f2abbb91bd84cf2dc52d792b5a01506781dbcf25c91daf11/six-1.16.0-py2.py3-none-any.whl\", hash = \"sha256:{six_hash}\", size = 11053 }}]\n")
}

const SIX_WHEEL_SHA256: &str = "8abb2f1d86890a2dfb989f9a77cfcfd3e47c2a354b01111771326f8aa26e0254";

#[test]
fn sign_installs_exactly_what_the_python_projects_version_recorded() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let src = "import six\n\ndef fmt(amount: int) -> str:\n    return six.text_type(amount)\n";
    let (h, id) = exported_unbuilt_python_locked(src, Some(&six_lock(SIX_WHEEL_SHA256)));
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let install = builder_data(&v)["pipeline"].as_array().unwrap().iter().find(|t| t["taskName"] == "install").cloned().unwrap_or_else(|| panic!("no install task: {v}"));
    assert_eq!(install["errors"], serde_json::json!([]), "{install}");
}

#[test]
fn sign_refuses_a_python_dependency_whose_hash_isnt_the_recorded_one() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    // the recorded hash isn't six's: pip's --require-hashes refuses the download
    let (h, id) = exported_unbuilt_python_locked("import six\n", Some(&six_lock(&"0".repeat(64))));
    let scope = signer(&h, "signer");
    let (_, out) = bitx(&h, &scope, &format!("sign {id} --save-locally --always-succeed"));
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "failed", "{out}\n{v}");
    let install = builder_data(&v)["pipeline"].as_array().unwrap().iter().find(|t| t["taskName"] == "install").cloned().unwrap();
    assert!(!install["errors"].as_array().unwrap().is_empty(), "{install}");
}

fn cargo_available() -> bool {
    std::process::Command::new("cargo").arg("--version").output().is_ok_and(|o| o.status.success())
}

/// Two crates in a Cargo workspace (`cli` uses `core` through `[workspace.dependencies]`, and inherits its edition),
/// tagged and exported unbuilt.
fn exported_unbuilt_crates() -> (Helper, String) {
    let h = Helper::with_remote(R);
    h.write("Cargo.toml", "[workspace]\nmembers = [\"core\", \"cli\"]\nresolver = \"2\"\n\n[workspace.package]\nedition = \"2021\"\n\n[workspace.dependencies]\ncore = { path = \"core\", version = \"0.3.1\" }\n");
    h.write("core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition.workspace = true\n");
    h.write("core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    h.write("cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"1.0.0\"\nedition.workspace = true\n\n[dependencies]\ncore = { workspace = true }\n");
    h.write("cli/src/lib.rs", "pub fn three() -> i32 { core::add(1, 2) }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() { assert_eq!(super::three(), 3); }\n}\n");
    h.write("Cargo.lock", "version = 4\n\n[[package]]\nname = \"cli\"\nversion = \"1.0.0\"\ndependencies = [\n \"core\",\n]\n\n[[package]]\nname = \"core\"\nversion = \"0.3.1\"\n");
    h.bit("add core --main src/lib.rs");
    h.bit("add cli --main src/lib.rs");
    h.bit("tag --skip-build -m first");
    export_without_envs(&h);
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/cli"));
    let head = comp["head"].as_str().unwrap_or_else(|| panic!("no head: {comp}")).to_string();
    (h, format!("{R}/cli@{head}"))
}

#[test]
fn sign_builds_a_crate_from_its_version_without_the_repository() {
    if !cargo_available() {
        eprintln!("skipped: no cargo on this machine");
        return;
    }
    let (h, id) = exported_unbuilt_crates();
    // only cli: its graph names core, which the signer fetches and lays out next to it
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let data = builder_data(&v);
    let tasks: Vec<String> = data["pipeline"].as_array().unwrap().iter().map(|t| format!("{}:{}", t["taskId"].as_str().unwrap(), t["taskName"].as_str().unwrap())).collect();
    assert_eq!(tasks, vec!["cargo:fetch", "cargo:build", "cargo:test", "cargo:crate", "teambit.semantics/schema:ExtractSchema", "teambit.semantics/schema:ExtractApi", "teambit.preview/preview:GeneratePreview"], "{data}");
    let krate = data["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "crate").unwrap_or_else(|| panic!("no crate artifact: {data}"));
    assert!(krate["files"][0]["relativePath"].as_str().unwrap().ends_with(".crate"), "{krate}");
}

/// A bare scope connected to the language round trip's remote (`remote`).
fn signer_of_round_trip(h: &Helper) -> PathBuf {
    let dir = h.root.join("signer");
    fs::create_dir_all(&dir).unwrap();
    let out = bitx(h, &dir, "init --bare signer");
    assert!(out.0, "{}", out.1);
    let p = dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    let remote = crate::language_round_trip::R;
    v["remotes"][remote] = Value::String(format!("file://{}", h.root.join(remote).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    dir
}

/// The round trip's crates by `id@head`, as the remote has them.
fn round_trip_crates(h: &Helper) -> Vec<String> {
    let remote = crate::language_round_trip::R;
    ["rg", "grep-searcher", "grep-matcher"]
        .iter()
        .map(|n| {
            let comp = cat(h, &h.ws, &format!("cat-component {remote}/{n}"));
            format!("{remote}/{n}@{}", comp["head"].as_str().unwrap_or_else(|| panic!("{comp}")))
        })
        .collect()
}

/// ripgrep's layout - its root crate is its workspace root, the members inherit from it - signed from a bare scope:
/// the root crate a member of the generated workspace like the others (its [workspace] out, what it inherits written
/// in), every crate built and tested.
#[test]
fn sign_builds_a_workspace_whose_root_is_a_crate_from_a_bare_scope() {
    if !cargo_available() {
        eprintln!("skipped: no cargo on this machine");
        return;
    }
    let h = crate::language_round_trip::cargo_workspace();
    let ids = round_trip_crates(&h);
    let scope = signer_of_round_trip(&h);
    let (ok, out) = bitx(&h, &scope, &format!("sign {} --save-locally", ids.join(" ")));
    assert!(ok && !out.contains("multiple workspace roots"), "{out}");
    for id in &ids {
        let v = version(&h, &scope, id);
        assert_eq!(v["buildStatus"], "succeed", "{id}\n{out}");
        let data = builder_data(&v);
        let test = data["pipeline"].as_array().unwrap().iter().find(|t| t["taskName"] == "test").unwrap_or_else(|| panic!("no test task: {data}"));
        assert!(test["errors"].as_array().is_some_and(|e| e.is_empty()), "{id}: {test}");
    }
}

/// A uv workspace's members signed from a bare scope with its virtual root (whose dev group has their pytest), as
/// Ripple signs them: there's no uv workspace around them in the build, yet their `[tool.uv.sources] … = { workspace =
/// true }` don't stop the install - each installs, builds and tests, and its test results are recorded; the root
/// builds no wheel and has no API read from its pyproject.toml.
#[test]
fn sign_builds_and_tests_uv_workspace_members_from_a_bare_scope() {
    let Some(h) = crate::language_round_trip::uv_workspace() else { return };
    let remote = crate::language_round_trip::R;
    let ids: Vec<String> = ["acme-money", "acme-tax", "acme-invoice", "acme-workspace"]
        .iter()
        .map(|n| {
            let comp = cat(&h, &h.ws, &format!("cat-component {remote}/{n}"));
            format!("{remote}/{n}@{}", comp["head"].as_str().unwrap_or_else(|| panic!("{comp}")))
        })
        .collect();
    let scope = signer_of_round_trip(&h);
    let (ok, out) = bitx(&h, &scope, &format!("sign {} --save-locally", ids.join(" ")));
    assert!(ok && !out.contains("not a workspace member") && !out.contains("ModuleNotFoundError"), "{out}");
    assert!(!out.contains("cannot assign to expression") && !out.contains("Multiple top-level packages"), "{out}");
    let root = version(&h, &scope, &ids[3]);
    assert_eq!(root["buildStatus"], "succeed", "{out}");
    assert!(!builder_data(&root)["artifacts"].as_array().unwrap().iter().any(|a| a["name"] == "wheel"), "the virtual root has no wheel:\n{out}");
    for id in &ids[..3] {
        let v = version(&h, &scope, id);
        assert_eq!(v["buildStatus"], "succeed", "{id}\n{out}");
        let data = builder_data(&v);
        let tests = recorded_tests(&data);
        assert_eq!(tests["success"], true, "{id}: {tests}");
        let files = tests["testFiles"].as_array().unwrap();
        assert!(files.len() == 1 && files[0]["pass"].as_u64() == Some(1), "{id}: {tests}");
    }
}

/// A uv workspace member signed on its own, as Ripple and `ci` sign only what changed: acme-money alone, then acme-tax
/// alone with acme-money from its build in the scope. pytest is only in the workspace root's dev group - each member's
/// tag recorded it as its own (what `uv sync` gives it), so each installs it, tests, and records the results. The tag
/// left the workspace clean, and a tag of the unchanged workspace records the same graph.
#[test]
fn sign_builds_a_lone_uv_workspace_member_with_the_roots_test_tooling() {
    let Some(h) = crate::language_round_trip::uv_workspace() else { return };
    let remote = crate::language_round_trip::R;
    let status = h.bit("status");
    assert!(!status.contains("modified") && !status.contains('●'), "{status}");
    let head = |n: &str| {
        let comp = cat(&h, &h.ws, &format!("cat-component {remote}/{n}"));
        format!("{remote}/{n}@{}", comp["head"].as_str().unwrap_or_else(|| panic!("{comp}")))
    };
    let graph_ref = |id: &str| cat(&h, &h.ws, &format!("cat-component {id}"))["dependenciesGraphRef"].as_str().unwrap_or_else(|| panic!("no graph: {id}")).to_string();
    let (money, tax) = (head("acme-money"), head("acme-tax"));
    let graph = cat(&h, &h.ws, &format!("cat-object {}", graph_ref(&tax)));
    let root = graph["root"].as_str().unwrap();
    assert!(graph["packages"][root]["dependencies"].as_array().unwrap().iter().any(|e| e["id"].as_str().is_some_and(|i| i.starts_with("pkg:pypi/pytest@")) && e["kind"] == "dev"), "{graph}");
    let out = h.bit("tag --unmodified -m second --skip-build");
    assert_ne!(head("acme-tax"), tax, "{out}");
    // (acme-money's graph the same object; acme-tax's the same but for acme-money's version in it)
    assert_eq!(graph_ref(&head("acme-money")), graph_ref(&money), "{out}");
    let again = cat(&h, &h.ws, &format!("cat-object {}", graph_ref(&head("acme-tax"))));
    assert_eq!(again.to_string().replace("@1.0.2", "@1.0.1"), graph.to_string(), "{out}");
    let status = h.bit("status");
    assert!(!status.contains("modified") && !status.contains('●'), "{status}");
    let scope = signer_of_round_trip(&h);
    for id in [&money, &tax] {
        let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
        assert!(ok && !out.contains("pytest isn't installed") && !out.contains("not a workspace member"), "{out}");
        let v = version(&h, &scope, id);
        assert_eq!(v["buildStatus"], "succeed", "{id}\n{out}");
        let tests = recorded_tests(&builder_data(&v));
        assert!(tests["success"] == true && tests["testFiles"][0]["pass"].as_u64() == Some(1), "{id}: {tests}\n{out}");
    }
}

/// A cargo step every crate shares failing (here cargo can't read its configuration): its error recorded on every
/// crate, each failed - none failed without one.
#[test]
fn a_shared_cargo_failure_is_recorded_on_every_crate() {
    if !cargo_available() {
        eprintln!("skipped: no cargo on this machine");
        return;
    }
    let h = crate::language_round_trip::cargo_workspace();
    let ids = round_trip_crates(&h);
    let scope = signer_of_round_trip(&h);
    // (a configuration cargo reads in every folder below the scope - the build's - and can't parse)
    fs::create_dir_all(scope.join(".cargo")).unwrap();
    fs::write(scope.join(".cargo/config.toml"), "this is [not toml\n").unwrap();
    let (_, out) = bitx(&h, &scope, &format!("sign {} --save-locally", ids.join(" ")));
    for id in &ids {
        let v = version(&h, &scope, id);
        assert_eq!(v["buildStatus"], "failed", "{id}\n{out}");
        let data = builder_data(&v);
        let errors: Vec<String> = data["pipeline"].as_array().unwrap().iter().flat_map(|t| t["errors"].as_array().cloned().unwrap_or_default()).filter_map(|e| e.as_str().map(String::from)).collect();
        assert!(errors.iter().any(|e| e.contains("cargo")), "{id}: no error recorded\n{data}\n{out}");
    }
}

/// A crate snapped on a lane (its version a hash, no tag) builds from its version: its Cargo version is a snap's,
/// `0.0.0-<hash>`, in its Cargo.toml and the Cargo.lock its graph lays out - never the hash, which Cargo refuses.
#[test]
fn sign_builds_a_crate_snapped_on_a_lane() {
    if !cargo_available() {
        eprintln!("skipped: no cargo on this machine");
        return;
    }
    let h = Helper::with_remote(R);
    h.write("Cargo.toml", "[workspace]\nmembers = [\"core\", \"cli\"]\nresolver = \"2\"\n\n[workspace.package]\nedition = \"2021\"\n\n[workspace.dependencies]\ncore = { path = \"core\", version = \"0.3.1\" }\n");
    h.write("core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition.workspace = true\n");
    h.write("core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    h.write("cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"1.0.0\"\nedition.workspace = true\n\n[dependencies]\ncore = { workspace = true }\n");
    h.write("cli/src/lib.rs", "pub fn three() -> i32 { core::add(1, 2) }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() { assert_eq!(super::three(), 3); }\n}\n");
    h.write("Cargo.lock", "version = 4\n\n[[package]]\nname = \"cli\"\nversion = \"1.0.0\"\ndependencies = [\n \"core\",\n]\n\n[[package]]\nname = \"core\"\nversion = \"0.3.1\"\n");
    h.bit("add core --main src/lib.rs");
    h.bit("add cli --main src/lib.rs");
    h.bit("lane create dev");
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    let map = h.read(".bitmap");
    let map: Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    let hash = map["cli"]["version"].as_str().unwrap().to_string();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {R}/cli@{hash} --lane {R}/dev --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &format!("{R}/cli@{hash}"));
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let data = builder_data(&v);
    let krate = data["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "crate").unwrap_or_else(|| panic!("no crate artifact: {data}"));
    assert!(krate["files"][0]["relativePath"].as_str().unwrap().ends_with(&format!("cli-0.0.0-{hash}.crate")), "{krate}");
}

#[test]
fn an_imported_crate_builds_in_the_importing_workspace() {
    if !cargo_available() {
        eprintln!("skipped: no cargo on this machine");
        return;
    }
    let (h, _) = exported_unbuilt_crates();
    // another workspace imports only cli: core comes along (no registry serves it yet), both become Cargo members,
    // and cli's path dependency points at where core landed
    let b = h.another_workspace("consumer", "acme.consumer");
    let out = b.bit(&format!("import {R}/cli -x"));
    assert!(out.contains("Cargo.toml") && out.contains("imported what they build with"), "{out}");
    let root = b.read("Cargo.toml");
    assert!(root.contains("[workspace]") && root.contains(&format!("{R}/cli")) && root.contains(&format!("{R}/core")), "{root}");
    // cli's own Cargo.toml, as exported: what it inherits comes from this workspace's root
    assert_eq!(b.read(&format!("{R}/cli/Cargo.toml")), h.read("cli/Cargo.toml"));
    assert!(root.contains("[workspace.package]\nedition = \"2021\"") && root.contains("[workspace.dependencies]\ncore = ") && root.contains(&format!("path = \"{R}/core\"")), "{root}");
    let status = b.bit("status");
    assert!(status.contains("clean"), "{status}");
    let built = std::process::Command::new("cargo").args(["test", "-q"]).current_dir(&b.ws).output().unwrap();
    assert!(built.status.success(), "{}{}", String::from_utf8_lossy(&built.stdout), String::from_utf8_lossy(&built.stderr));
}

#[test]
fn an_imported_python_project_joins_the_importing_uv_workspace() {
    let h = Helper::with_remote(R);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1));
    h.write("pyproject.toml", "[tool.uv.workspace]\nmembers = [\"money\", \"billing\"]\n");
    h.write("money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\n");
    h.write("money/src/acme_money/__init__.py", "def fmt(a):\n    return a\n");
    h.write("billing/pyproject.toml", "[project]\nname = \"billing\"\nversion = \"0.1.0\"\ndependencies = [\"acme-money\"]\n\n[tool.uv.sources]\nacme-money = { workspace = true }\n");
    h.write("billing/src/billing/__init__.py", "from acme_money import fmt\n");
    h.write("uv.lock", "version = 1\nrequires-python = \">=3.9\"\n\n[[package]]\nname = \"acme-money\"\nversion = \"1.2.0\"\nsource = { editable = \"money\" }\n\n[[package]]\nname = \"billing\"\nversion = \"0.1.0\"\nsource = { editable = \"billing\" }\ndependencies = [{ name = \"acme-money\" }]\n");
    h.bit("add money --main src/acme_money/__init__.py");
    h.bit("add billing --main src/billing/__init__.py");
    h.bit("tag --skip-build -m first");
    export_without_envs(&h);
    // a consumer with its own uv workspace imports billing: acme-money comes along, both join its members
    let b = h.another_workspace("consumer", "acme.consumer");
    b.write("pyproject.toml", "[tool.uv.workspace]\nmembers = []\n");
    let out = b.bit(&format!("import {R}/billing -x"));
    assert!(out.contains("imported what they build with"), "{out}");
    let root = b.read("pyproject.toml");
    assert!(root.contains(&format!("\"{R}/billing\"")) && root.contains(&format!("\"{R}/money\"")), "{root}");
}

/// The importing workspace's uv root as its author wrote it - a multi-line `members` with a comment after its last
/// item, CRLF line endings: the imported projects are added on lines of their own, the comment and line endings kept
/// (they were joined onto the comment's line: the file no longer parsed, and install failed).
#[test]
fn an_imported_python_project_joins_a_commented_uv_workspace() {
    let h = Helper::with_remote(R);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1));
    h.write("money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\n");
    h.write("money/src/acme_money/__init__.py", "def fmt(a):\n    return a\n");
    h.bit("add money --main src/acme_money/__init__.py");
    h.bit("tag --skip-build -m first");
    export_without_envs(&h);
    let b = h.another_workspace("consumer", "acme.consumer");
    let root = "# our projects\r\n[tool.uv.workspace]\r\nmembers = [\r\n    \"libs/*\",  # globbed\r\n]\r\n\r\n[tool.ruff]\r\nline-length = 100\r\n";
    b.write("pyproject.toml", root);
    let out = b.bit(&format!("import {R}/money -x"));
    assert_eq!(b.read("pyproject.toml"), root.replace("  # globbed\r\n", &format!("  # globbed\r\n    \"{R}/money\",\r\n")), "{out}");
}

/// my-env: an env component (`teambit.envs/env`) whose env.jsonc names a peer, `@ci/env-peer`, that the components on
/// it don't depend on themselves.
const MY_ENV: &str = "export class MyEnv {\n  name = 'my-env';\n}\n\nexport default new MyEnv();\n";

/// One install, planned whole: comp1 (snapped without its build) depends on comp2 at its snap version and is on my-env,
/// an env component that isn't installed anywhere yet - its env.jsonc peer and comp2's package are planned together
/// (the env read from the package store before it's installed), not found by an install and installed by another.
/// Every package is laid out with its dependencies (no "planned without" repair). Before: an install, a second one once
/// the env was installed (its peers), and a third for the envs' peers sign adds, each laying out node_modules.
#[test]
fn sign_installs_once_with_the_envs_peers_and_the_components_dependencies() {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(&h, &Package::new("@ci/env-peer", "1.0.0"));
    reg.publish(&h, &Package::new("@ci/comp2-dep", "1.0.0"));
    h.write("my-env/my-env.bit-env.ts", MY_ENV);
    h.write("my-env/index.ts", "export { MyEnv } from './my-env.bit-env';\n");
    h.write("my-env/env.jsonc", &serde_json::to_string_pretty(&json!({ "policy": { "peers": [{ "name": "@ci/env-peer", "version": "1.0.0", "supportedRange": "^1.0.0" }] } })).unwrap());
    h.bit("add my-env");
    h.bit("env set my-env teambit.envs/env");
    h.write("comp2/index.js", "module.exports = require('@ci/comp2-dep');\n");
    h.write("comp1/index.js", &format!("module.exports = require('@{R}/comp2');\n"));
    h.bit("add comp2");
    h.bit("add comp1");
    h.bit("install @ci/comp2-dep@1.0.0");
    // the env and comp2 built (served by the remote as packages), then comp1 on both, snapped without its build
    h.bit("snap my-env comp2 -m first");
    h.bit(&format!("env set comp1 {R}/my-env"));
    h.bit("install");
    h.bit("snap comp1 --skip-build -m first");
    export_without_envs(&h);
    let head = cat(&h, &h.ws, &format!("cat-component {R}/comp1"))["head"].as_str().unwrap().to_string();
    let scope = signer(&h, "signer");
    let (_, out) = bitx(&h, &scope, &format!("sign {R}/comp1@{head} --partial --always-succeed --keep-workspace --log=info"));
    let links: Vec<&str> = out.lines().filter(|l| l.starts_with("linking ")).collect();
    assert_eq!(links.len(), 1, "one install lays out node_modules, once:\n{out}");
    assert!(!out.contains("planned without"), "{out}");
    // the build's workspace has the env's peer and comp1's component dependency, at its snap
    let tmp = scope.join("tmp");
    let ws = fs::read_dir(&tmp).unwrap().flatten().map(|e| e.path()).find(|p| p.file_name().unwrap().to_string_lossy().starts_with("sign-") && !p.file_name().unwrap().to_string_lossy().starts_with("sign-trash-")).unwrap_or_else(|| panic!("no kept workspace:\n{out}"));
    assert!(ws.join("node_modules/@ci/env-peer/package.json").exists(), "the env's peer isn't installed:\n{out}");
    assert!(ws.join(format!("node_modules/@{R}/comp2/package.json")).exists(), "comp2 isn't installed:\n{out}");
}

/// An aspect-based env written against the getter env API, as an older Bit env is: its provider builds its env class
/// on the React env (`new AspectEnv(aspect.aspectEnv, typescript, react.reactEnv)`), merged over the aspect env, and the
/// class's getBuildPipe() calls the React env's (`this.react.getBuildPipe({ tsModifier })`). Published the way Bit
/// publishes it (Babel's CommonJS in dist).
const GETTER_ENV_CLASS: &str = r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.AspectEnv = void 0;
const tsconfig = { compilerOptions: {} };
class AspectEnv {
  constructor(aspectEnv, typescript, react) {
    this.aspectEnv = aspectEnv;
    this.typescript = typescript;
    this.react = react;
  }
  getCompiler() {
    return this.react.getCompiler([(config) => config.mergeTsConfig(tsconfig)]);
  }
  getBuildPipe() {
    return this.react.getBuildPipe({ tsModifier: { transformers: [(config) => config.mergeTsConfig(tsconfig)] } });
  }
}
exports.AspectEnv = AspectEnv;
"#;
const GETTER_ENV_MAIN: &str = r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.AspectExtension = void 0;
const { MainRuntime } = require("@teambit/cli");
const { EnvsAspect } = require("@teambit/envs");
const { AspectAspect } = require("@teambit/aspect");
const { TypescriptAspect } = require("@teambit/typescript");
const { ReactAspect } = require("@teambit/react");
const { AspectEnv } = require("./aspect.env");
class AspectExtension {
  static async provider([aspect, envs, typescript, react]) {
    const ownAspectEnv = new AspectEnv(aspect.aspectEnv, typescript, react.reactEnv);
    const aspectEnv = envs.merge(ownAspectEnv, aspect.aspectEnv);
    envs.registerEnv(aspectEnv);
    return new AspectExtension();
  }
}
exports.AspectExtension = AspectExtension;
AspectExtension.runtime = MainRuntime;
AspectExtension.dependencies = [AspectAspect, EnvsAspect, TypescriptAspect, ReactAspect];
"#;

/// comp1 on the getter-API aspect env (`ci.envs/aspect-env@0.0.1`, from the case's registry), snapped without its
/// build and exported.
fn on_getter_env() -> (Helper, String, NpmRegistry) {
    let (h, mut ids, reg) = on_getter_env_with(&[("comp1", None)]);
    (h, ids.remove(0), reg)
}

/// Components on the getter-API aspect env (see [`on_getter_env`]), each with its spec file (`<name>.spec.js`) when
/// it has one: (the case, their `id@hash`es, the registry).
fn on_getter_env_with(components: &[(&str, Option<&str>)]) -> (Helper, Vec<String>, NpmRegistry) {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&["@ci"]);
    let env = Package::new("@ci/envs.aspect-env", "0.0.1")
        .manifest(json!({ "main": "dist/index.js", "componentId": { "scope": "ci.envs", "name": "aspect-env", "version": "0.0.1" } }))
        .file("dist/index.js", "\"use strict\";\nmodule.exports = require('./aspect.main.runtime');\n")
        .file("dist/aspect.aspect.js", "\"use strict\";\nexports.AspectAspect = { id: 'ci.envs/aspect-env' };\n")
        .file("dist/aspect.env.js", GETTER_ENV_CLASS)
        .file("dist/aspect.main.runtime.js", GETTER_ENV_MAIN);
    reg.publish(&h, &env);
    for (name, spec) in components {
        h.write(&format!("{name}/index.ts"), "export const answer: number = 42;\n");
        if let Some(spec) = spec {
            h.write(&format!("{name}/{name}.spec.js"), spec);
        }
        h.bit(&format!("add {name}"));
    }
    h.bit("install @ci/envs.aspect-env@0.0.1");
    for (name, _) in components {
        h.bit(&format!("env set {name} ci.envs/aspect-env@0.0.1"));
    }
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    let ids = components.iter().map(|(name, _)| format!("{R}/{name}@{}", cat(&h, &h.ws, &format!("cat-component {R}/{name}"))["head"].as_str().unwrap())).collect();
    (h, ids, reg)
}

/// The getter-API env's pipeline is read (the React env's TypeScript compile and Jest, as Bit 2.2.164 builds it), not
/// refused with "this.react.getBuildPipe is not a function"; what's left is the preview, which bitx doesn't build for
/// an aspect-based env yet - so the component is built through Bit's runtime, which can't load this env (its scope,
/// `ci.envs`, is nowhere: the env is only a package on the case's registry). That error is printed once, under `--log`
/// too, naming what sent the component there, and the Version keeps no build.
#[test]
fn a_getter_api_aspect_envs_pipeline_is_read_and_the_refusal_printed_once() {
    let (h, id, _reg) = on_getter_env();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --log=info --save-locally"));
    assert!(!ok, "{out}");
    assert!(!out.contains("can't be read") && !out.contains("getBuildPipe"), "the env's pipeline isn't read:\n{out}");
    assert!(out.contains("teambit.preview/preview:GeneratePreview"), "{out}");
    assert_eq!(out.lines().filter(|l| l.starts_with("error: bitx sign builds these components through Bit's runtime")).count(), 1, "the error is printed once:\n{out}");
    let v = version(&h, &scope, &id);
    assert_ne!(v["buildStatus"], "succeed", "{v}");
    assert!(builder_data(&v)["pipeline"].as_array().is_none_or(|p| p.is_empty()), "{v}");
    // --partial runs the env's pipeline: its tester is the React env's Jest
    let report = h.root.join("report.json");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial --always-succeed --save-report-file {}", report.display()));
    assert!(ok, "{out}");
    let r: Value = serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
    assert!(r["tasks"].as_array().unwrap().iter().any(|t| t["id"] == "teambit.defender/tester:JestTest"), "{r}");
}

/// `--report-dir` (format bitx-sign-report/1, docs/sign-report.md): a report per component build - two Python
/// projects, one that doesn't compile. Each gets its own JSON (status, its tasks with their errors, the artifacts its
/// Version records) and log; the failing one doesn't keep the other's report from being complete, and the summary has
/// both with the exit code `--save-exit-code-file` writes.
#[test]
fn report_dir_writes_a_report_per_component() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let h = Helper::with_remote(R);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1));
    h.write("money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\n\n[build-system]\nrequires = [\"setuptools>=61\"]\nbuild-backend = \"setuptools.build_meta\"\n");
    h.write("money/src/acme_money/__init__.py", "def fmt(amount: int) -> str\n    return 1\n");
    h.write("ledger/pyproject.toml", "[project]\nname = \"acme-ledger\"\nversion = \"0.3.0\"\n\n[build-system]\nrequires = [\"setuptools>=61\"]\nbuild-backend = \"setuptools.build_meta\"\n");
    h.write("ledger/src/acme_ledger/__init__.py", "def total(xs: list) -> int:\n    return sum(xs)\n");
    h.bit("add money --main src/acme_money/__init__.py");
    h.bit("add ledger --main src/acme_ledger/__init__.py");
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    let head = |name: &str| cat(&h, &h.ws, &format!("cat-component {R}/{name}"))["head"].as_str().unwrap().to_string();
    let (money, ledger) = (format!("{R}/money@{}", head("money")), format!("{R}/ledger@{}", head("ledger")));
    let scope = signer(&h, "signer");
    let dir = h.root.join("sign-report");
    let exit_file = h.root.join("exit-code.json");
    let line = format!("sign {money} {ledger} --multiple --save-locally --report-dir {} --save-exit-code-file {}", dir.display(), exit_file.display());
    let (ok, out) = bitx(&h, &scope, &line);
    assert!(!ok, "a failed build exits 1: {out}");
    let read = |p: &str| -> Value { serde_json::from_str(&fs::read_to_string(dir.join(p)).unwrap_or_else(|e| panic!("{p}: {e}"))).unwrap() };
    let summary = read("summary.json");
    assert_eq!(summary["schema"], "bitx-sign-report/1");
    assert_eq!(summary["result"], "failed");
    assert_eq!(summary["exitCode"], 1);
    assert_eq!(serde_json::from_str::<Value>(&fs::read_to_string(&exit_file).unwrap()).unwrap()["exitCode"], summary["exitCode"]);
    let status_of = |id: &str| summary["components"].as_array().unwrap().iter().find(|c| c["id"] == id).map(|c| c["status"].clone()).unwrap_or_else(|| panic!("{id} isn't in {summary}"));
    assert_eq!(status_of(&format!("{R}/money")), "failed");
    assert_eq!(status_of(&format!("{R}/ledger")), "succeeded");
    // the failing one: its compile task failed with its errors, in its JSON and its own log
    let m = read(&format!("components/{R}__money.json"));
    assert_eq!(m["status"], "failed");
    let compile = m["tasks"].as_array().unwrap().iter().find(|t| t["name"] == "compile").unwrap_or_else(|| panic!("{m}"));
    assert_eq!(compile["status"], "failed");
    assert!(!compile["errors"].as_array().unwrap().is_empty(), "{compile}");
    let mlog = fs::read_to_string(dir.join(format!("components/{R}__money.log"))).unwrap();
    assert!(mlog.contains("compile") && mlog.contains("failed"), "{mlog}");
    // the other one: every task it ran succeeded, its wheel recorded with the file's path and object hash; the
    // Version's status is the run's (legacy fails every Version of a failed run)
    let l = read(&format!("components/{R}__ledger.json"));
    assert_eq!(l["status"], "succeeded", "{l}");
    assert_eq!(l["buildStatus"], "failed");
    assert!(l["tasks"].as_array().unwrap().iter().all(|t| t["status"] != "failed"), "{l}");
    assert!(l["tasks"].as_array().unwrap().iter().all(|t| t["errors"].as_array().unwrap().is_empty()), "{l}");
    let lname = fs::read_to_string(dir.join(format!("components/{R}__ledger.log"))).unwrap();
    assert!(!lname.contains("acme_money"), "ledger's log has only its own lines: {lname}");
    let wheel = l["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "wheel").unwrap_or_else(|| panic!("{l}"));
    assert!(wheel["files"][0]["path"].as_str().unwrap().ends_with(".whl") && wheel["files"][0]["hash"].as_str().is_some_and(|h| h.len() == 40), "{wheel}");
    assert!(dir.join("sign.log").is_file());
}

/// The legacy config keys Ripple sets: `capsules_root_base_dir` + `capsules_build_components_base_dir` place the
/// build's workspace (instead of the scope's tmp), `package-manager.cache` is the package store; the aspect-capsule
/// keys are accepted and change nothing. Also legacy's config file, written directly as Ripple writes it, is read
/// when bitx has no config of its own.
#[test]
fn ripples_config_keys_place_the_build_and_the_store() {
    let (h, id) = exported_unbuilt();
    let scope = signer(&h, "signer");
    let caps = h.root.join("capsules-root");
    // legacy's config file, as Ripple's executor writes it (bitx imports it once, having none yet)
    let legacy_cfg = if cfg!(windows) { h.root.join("home").join("AppData").join("Local").join("Bit").join("config") } else { h.root.join("home").join("Library").join("Caches").join("Bit").join("config") };
    fs::create_dir_all(&legacy_cfg).unwrap();
    let cfg = json!({ "capsules_root_base_dir": caps.display().to_string(), "use_dated_capsules": "true", "capsules_scopes_aspects_base_dir": "_aspect_cache/scope-aspects", "cache_lock_only_capsules": "true", "interactive": "false" });
    fs::write(legacy_cfg.join("config.json"), cfg.to_string()).unwrap();
    for (k, v) in [("capsules_build_components_base_dir", "sign-capsules/2026-11-3/abc")] {
        let (ok, out) = bitx(&h, &scope, &format!("config set {k} {v}"));
        assert!(ok, "{out}");
    }
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --partial --always-succeed --keep-workspace"));
    assert!(ok, "{out}");
    let expected = caps.join("sign-capsules/2026-11-3/abc");
    assert!(out.contains(&format!("the build's workspace: {}", expected.display())) || out.contains(&format!("the build's workspace: {}", expected.canonicalize().unwrap_or(expected.clone()).display())), "{out}");
    let store = h.root.join("pm-cache");
    let (ok, out) = bitx(&h, &scope, &format!("config set package-manager.cache {}", store.display()));
    assert!(ok, "{out}");
    let (ok, out) = bitx(&h, &scope, "globals --json");
    assert!(ok, "{out}");
    let g: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    assert_eq!(g["bitx Package Store"], store.display().to_string(), "{g}");
}

fn tool_available(tool: &str) -> bool {
    std::process::Command::new(tool).arg("--version").output().is_ok_and(|o| o.status.success())
}

/// A Maven build of two modules (`billing` uses `money`), under a parent pom; tagged and exported unbuilt.
fn exported_unbuilt_maven() -> (Helper, String) {
    let h = Helper::with_remote(R);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"java\"],", 1));
    let props = "<properties><maven.compiler.release>17</maven.compiler.release><project.build.sourceEncoding>UTF-8</project.build.sourceEncoding></properties>";
    h.write("pom.xml", &format!("<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version><packaging>pom</packaging>{props}<modules><module>money</module><module>billing</module></modules><dependencyManagement><dependencies><dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><version>5.10.2</version></dependency></dependencies></dependencyManagement><build><plugins><plugin><groupId>org.apache.maven.plugins</groupId><artifactId>maven-surefire-plugin</artifactId><version>3.2.5</version></plugin></plugins></build></project>\n"));
    h.write("money/pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version></parent><artifactId>money</artifactId><version>2.1.0</version></project>\n");
    h.write("money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n  public static String format(long cents) { return \"$\" + cents / 100 + \".\" + String.format(\"%02d\", cents % 100); }\n}\n");
    h.write("billing/pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version></parent><artifactId>billing</artifactId><version>1.0.0</version><dependencies><dependency><groupId>com.acme</groupId><artifactId>money</artifactId><version>2.1.0</version></dependency><dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><scope>test</scope></dependency></dependencies></project>\n");
    h.write("billing/src/main/java/com/acme/billing/Invoice.java", "package com.acme.billing;\n\nimport com.acme.money.Money;\n\npublic final class Invoice {\n  public static String total(long cents) { return Money.format(cents); }\n}\n");
    h.write("billing/src/test/java/com/acme/billing/InvoiceTest.java", "package com.acme.billing;\n\nimport static org.junit.jupiter.api.Assertions.assertEquals;\n\nimport org.junit.jupiter.api.Test;\n\nclass InvoiceTest {\n  @Test\n  void formats() { assertEquals(\"$9.50\", Invoice.total(950)); }\n}\n");
    h.bit("add money");
    h.bit("add billing");
    h.bit("tag --skip-build -m first");
    export_without_envs(&h);
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/billing"));
    let head = comp["head"].as_str().unwrap_or_else(|| panic!("no head: {comp}")).to_string();
    (h, format!("{R}/billing@{head}"))
}

/// A Maven build whose modules take their version from the parent pom (1.0.0), billing depending on money at
/// `${project.version}`: tagged (0.0.1 each, a `.bitmap` workspace) and exported unbuilt.
fn exported_inheriting_maven() -> Helper {
    let h = Helper::with_remote(R);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"java\"],", 1));
    let props = "<properties><maven.compiler.release>17</maven.compiler.release><project.build.sourceEncoding>UTF-8</project.build.sourceEncoding></properties>";
    let parent = "<parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version></parent>";
    h.write("pom.xml", &format!("<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version><packaging>pom</packaging>{props}<modules><module>money</module><module>billing</module></modules></project>\n"));
    h.write("money/pom.xml", &format!("<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion>{parent}<artifactId>money</artifactId></project>\n"));
    h.write("money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n  public static String format(long cents) { return \"$\" + cents / 100; }\n}\n");
    h.write("billing/pom.xml", &format!("<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion>{parent}<artifactId>billing</artifactId><dependencies><dependency><groupId>com.acme</groupId><artifactId>money</artifactId><version>${{project.version}}</version></dependency></dependencies></project>\n"));
    h.write("billing/src/main/java/com/acme/billing/Invoice.java", "package com.acme.billing;\n\nimport com.acme.money.Money;\n\npublic final class Invoice {\n  public static String total(long cents) { return Money.format(cents); }\n}\n");
    h.bit("add money");
    h.bit("add billing");
    h.bit("tag --skip-build -m first");
    export_without_envs(&h);
    h
}

/// The jar files of a version's `jar` artifact.
fn jar_files(v: &Value) -> Vec<String> {
    let data = builder_data(v);
    data["artifacts"].as_array().into_iter().flatten().filter(|a| a["name"] == "jar").flat_map(|a| a["files"].as_array().cloned().unwrap_or_default()).filter_map(|f| f["relativePath"].as_str().map(String::from)).collect()
}

/// A module that takes its version from its parent pom builds a jar of its own tagged version - in sign and in a local
/// `--build`, tagged with its sibling or apart from it - its poms rewritten only in the build's copy.
#[test]
fn maven_jars_carry_the_tagged_version_of_a_module_inheriting_its_parents() {
    if !tool_available("mvn") {
        eprintln!("skipped: no mvn on this machine");
        return;
    }
    let h = exported_inheriting_maven();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {R}/billing@0.0.1 --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &format!("{R}/billing@0.0.1"));
    assert_eq!(jar_files(&v), vec!["jar/billing-0.0.1.jar".to_string()], "{out}");
    // billing alone moves on (a partial move: money and the parent stay)
    let pom = h.read("billing/pom.xml");
    h.write("billing/src/main/java/com/acme/billing/Invoice.java", "package com.acme.billing;\n\nimport com.acme.money.Money;\n\npublic final class Invoice {\n  public static String total(long cents) { return \"total \" + Money.format(cents); }\n}\n");
    let out = h.bit("tag billing -m second --build");
    assert_eq!(h.read("billing/pom.xml"), pom, "the workspace's pom stays:\n{out}");
    assert!(!h.path(".bitx-core-build/java-tree-0").exists(), "the build's copy is removed:\n{out}");
    let v = cat(&h, &h.ws, &format!("cat-component {R}/billing@0.0.2"));
    assert_eq!(jar_files(&v), vec!["jar/billing-0.0.2.jar".to_string()], "{out}");
    export_without_envs(&h);
    let scope = signer(&h, "signer2");
    let (ok, out) = bitx(&h, &scope, &format!("sign {R}/billing@0.0.2 --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &format!("{R}/billing@0.0.2"));
    assert_eq!(jar_files(&v), vec!["jar/billing-0.0.2.jar".to_string()], "{out}");
}

/// A Maven module snapped on a lane whose reactor sibling it depends on isn't on it: sign lays the sibling out at its
/// main version, and Maven's reactor builds them together.
#[test]
fn sign_builds_a_maven_module_on_a_lane_with_a_sibling_from_main() {
    if !tool_available("mvn") {
        eprintln!("skipped: no mvn on this machine");
        return;
    }
    let h = exported_inheriting_maven();
    h.bit("lane create dev");
    h.write("billing/src/main/java/com/acme/billing/Invoice.java", "package com.acme.billing;\n\nimport com.acme.money.Money;\n\npublic final class Invoice {\n  public static String total(long cents) { return \"lane \" + Money.format(cents); }\n}\n");
    h.bit("snap --skip-build -m change");
    export_without_envs(&h);
    let map = h.read(".bitmap");
    let map: Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    let hash = map["billing"]["version"].as_str().unwrap().to_string();
    assert!(!hash.contains('.'), "billing is snapped on the lane: {map}");
    let scope = signer(&h, "signer");
    let id = format!("{R}/billing@{hash}");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --lane {R}/dev --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    assert_eq!(jar_files(&v).len(), 1, "{out}");
}

#[test]
fn sign_builds_a_maven_module_from_its_version_without_the_repository() {
    if !tool_available("mvn") {
        eprintln!("skipped: no mvn on this machine");
        return;
    }
    let (h, id) = exported_unbuilt_maven();
    // only billing: money (its dependency) and the parent pom come from the scope
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let data = builder_data(&v);
    let jar = data["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "jar").unwrap_or_else(|| panic!("no jar artifact: {data}"));
    assert!(jar["files"].as_array().unwrap().iter().any(|f| f["relativePath"].as_str().unwrap().ends_with(".jar")), "{jar}");
}

/// A Gradle (Kotlin DSL) build of the same two modules; tagged and exported unbuilt.
fn exported_unbuilt_gradle() -> (Helper, String) {
    let h = Helper::with_remote(R);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"java\"],", 1));
    h.write("settings.gradle.kts", "rootProject.name = \"shop\"\ninclude(\"money\", \"billing\")\n");
    h.write("build.gradle.kts", "subprojects {\n  apply(plugin = \"java-library\")\n  group = \"com.acme\"\n  repositories { mavenCentral() }\n  extensions.configure<JavaPluginExtension> { toolchain { languageVersion.set(JavaLanguageVersion.of(17)) } }\n}\n");
    h.write("money/build.gradle.kts", "version = \"2.1.0\"\n");
    h.write("money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n  public static String format(long cents) { return \"$\" + cents / 100; }\n}\n");
    h.write("billing/build.gradle.kts", "version = \"1.0.0\"\n\ndependencies {\n  \"implementation\"(project(\":money\"))\n}\n");
    h.write("billing/src/main/java/com/acme/billing/Invoice.java", "package com.acme.billing;\n\nimport com.acme.money.Money;\n\npublic final class Invoice {\n  public static String total(long cents) { return Money.format(cents); }\n}\n");
    h.bit("add money");
    h.bit("add billing");
    h.bit("tag --skip-build -m first");
    export_without_envs(&h);
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/billing"));
    let head = comp["head"].as_str().unwrap_or_else(|| panic!("no head: {comp}")).to_string();
    (h, format!("{R}/billing@{head}"))
}

#[test]
fn sign_builds_a_gradle_project_from_its_version_without_the_repository() {
    if !tool_available("gradle") {
        eprintln!("skipped: no gradle on this machine");
        return;
    }
    let (h, id) = exported_unbuilt_gradle();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let data = builder_data(&v);
    assert!(data["artifacts"].as_array().unwrap().iter().any(|a| a["name"] == "jar"), "{data}");
}

/// A Gradle project snapped on a lane whose project dependency isn't on it (billing changed, money only on main), in a
/// build whose root script names another project (tax): sign lays both out at their main versions under the settings,
/// so Gradle finds `:money` and `:tax`.
#[test]
fn sign_builds_a_gradle_project_on_a_lane_with_a_dependency_from_main() {
    if !tool_available("gradle") {
        eprintln!("skipped: no gradle on this machine");
        return;
    }
    let (h, _) = exported_unbuilt_gradle();
    // (a project only the root build script names: Gradle needs it there to configure the build)
    h.write("settings.gradle.kts", "rootProject.name = \"shop\"\ninclude(\"money\", \"billing\", \"tax\")\n");
    let root = h.read("build.gradle.kts");
    h.write("build.gradle.kts", &format!("{root}\nproject(\":tax\") {{\n  group = \"com.acme.tax\"\n}}\n"));
    h.write("tax/build.gradle.kts", "version = \"0.1.0\"\n");
    h.write("tax/src/main/java/com/acme/tax/Tax.java", "package com.acme.tax;\n\npublic final class Tax {\n  public static long of(long cents) { return cents / 10; }\n}\n");
    h.bit("add tax");
    h.bit("tag --skip-build -m tax");
    export_without_envs(&h);
    h.bit("lane create dev");
    h.write("billing/src/main/java/com/acme/billing/Invoice.java", "package com.acme.billing;\n\nimport com.acme.money.Money;\n\npublic final class Invoice {\n  public static String total(long cents) { return \"total \" + Money.format(cents); }\n}\n");
    h.bit("snap --skip-build -m change");
    export_without_envs(&h);
    let map = h.read(".bitmap");
    let map: Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    let hash = map["billing"]["version"].as_str().unwrap().to_string();
    assert!(!hash.contains('.'), "billing is snapped on the lane: {map}");
    let scope = signer(&h, "signer");
    let id = format!("{R}/billing@{hash}");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --lane {R}/dev --save-locally"));
    assert!(ok && !out.contains("could not be found"), "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
}

/// A local `--build` collects the jars its build makes, not one an earlier build left in build/libs.
#[test]
fn a_local_build_stores_only_the_jars_it_built() {
    if !tool_available("gradle") {
        eprintln!("skipped: no gradle on this machine");
        return;
    }
    let (h, _) = exported_unbuilt_gradle();
    h.write("money/build/libs/money-2.0.0-SNAPSHOT.jar", "stale");
    h.write("money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n  public static String format(long cents) { return \"USD \" + cents / 100; }\n}\n");
    let out = h.bit("tag -m second --build");
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/money"));
    let v = cat(&h, &h.ws, &format!("cat-component {R}/money@{}", comp["head"].as_str().unwrap()));
    let data = builder_data(&v);
    let jar = data["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "jar").unwrap_or_else(|| panic!("no jar artifact: {data}\n{out}"));
    let files: Vec<&str> = jar["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
    assert!(files.len() == 1 && !files[0].contains("SNAPSHOT"), "{files:?}\n{out}");
}

#[test]
fn an_imported_maven_module_joins_the_importing_build() {
    if !tool_available("mvn") {
        eprintln!("skipped: no mvn on this machine");
        return;
    }
    let (h, _) = exported_unbuilt_maven();
    // another workspace imports only billing: money comes along, both become modules of its build
    let b = h.another_workspace("consumer", "acme.consumer");
    let ws = b.read("workspace.jsonc");
    b.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"java\"],", 1));
    let out = b.bit(&format!("import {R}/billing -x"));
    assert!(b.path("pom.xml").exists(), "no aggregator pom:\n{out}");
    let root = b.read("pom.xml");
    assert!(root.contains(&format!("<module>{R}/billing</module>")) && root.contains(&format!("<module>{R}/money</module>")), "{root}\n{out}");
    let built = std::process::Command::new("mvn").args(["-q", "-B", "test"]).current_dir(&b.ws).output().unwrap();
    assert!(built.status.success(), "{}{}", String::from_utf8_lossy(&built.stdout), String::from_utf8_lossy(&built.stderr));
}

/// A manifest-mode Maven repository whose root holds what its modules build with besides the poms (here a resource
/// folder `shared/` the module packages, as apache/maven's modules read `src/mdo`): the root is the workspace-root
/// component, a module's version records it, and sign lays it out under the module.
#[test]
fn sign_lays_out_the_workspace_root_component_a_maven_module_builds_with() {
    if !tool_available("mvn") {
        eprintln!("skipped: no mvn on this machine");
        return;
    }
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"java\"],", 1));
    h.write("pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version><packaging>pom</packaging><properties><maven.compiler.release>17</maven.compiler.release><project.build.sourceEncoding>UTF-8</project.build.sourceEncoding></properties><modules><module>money</module></modules></project>\n");
    h.write("shared/currencies.txt", "USD\nEUR\n");
    h.write("money/pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version></parent><artifactId>money</artifactId><version>2.1.0</version><build><resources><resource><directory>${project.basedir}/../shared</directory></resource></resources></build></project>\n");
    h.write("money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n  public static String format(long cents) { return \"$\" + cents; }\n}\n");
    h.bit("tag --skip-build -m first");
    let lock = h.read("bit.lock");
    assert!(lock.contains("\".\": {") && lock.contains(&format!("{R}/shop")), "the root is the workspace-root component:\n{lock}");
    let out = Command::new(bin()).current_dir(&h.ws).args(["export"]).env("HOME", h.root.join("home")).env("CI", "1").env("BITX_EXPORT_BITX_ENVS", "1").envs(toolchain_env()).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/money"));
    let id = format!("{R}/money@{}", comp["head"].as_str().unwrap());
    let scope = signer(&h, "signer");
    let run = Command::new(bin()).current_dir(&scope).args(format!("sign {id} --save-locally --tasks install,compile,build").split_whitespace()).env("HOME", h.root.join("home")).env("CI", "1").env("BITX_SIGN_KEEP", "1").envs(toolchain_env()).output().unwrap();
    let out = strip_ansi(&format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr)));
    assert!(run.status.success(), "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    // the root's files laid out under the module, and what the module took from them in its build
    let kept = out.lines().find_map(|l| l.split_once("the build's workspace: ").map(|(_, p)| PathBuf::from(p.trim()))).unwrap_or_else(|| panic!("{out}"));
    assert!(kept.join("repo/shared/currencies.txt").is_file(), "{out}");
    assert!(kept.join("repo/money/target/classes/currencies.txt").is_file(), "{out}");
    assert!(!kept.join("repo/bit.lock").exists() && !kept.join("repo/workspace.jsonc").exists(), "bitx's own files aren't the build's");
}

/// The tester's results a build recorded (`aspectsData` `teambit.defender/tester`, what Bit Cloud's Tests tab reads).
fn recorded_tests(data: &Value) -> Value {
    data["aspectsData"].as_array().into_iter().flatten().find(|a| a["aspectId"] == "teambit.defender/tester").map(|a| a["data"]["tests"].clone()).unwrap_or_else(|| panic!("no tester aspectsData: {data}"))
}

/// The build's JUnit artifact (legacy's `artifacts/__bit_junit.xml`), read from the scope.
fn junit_artifact(h: &Helper, scope: &Path, data: &Value) -> String {
    let art = data["artifacts"].as_array().unwrap().iter().find(|a| a["name"] == "junit").unwrap_or_else(|| panic!("no junit artifact: {data}"));
    assert_eq!(art["files"][0]["relativePath"], "artifacts/__bit_junit.xml", "{art}");
    let (ok, out) = bitx(h, scope, &format!("cat-object {} --scope {}", art["files"][0]["file"].as_str().unwrap(), scope.display()));
    assert!(ok, "{out}");
    out
}

#[test]
fn sign_records_a_python_projects_test_results() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let h = Helper::with_remote(R);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\"],", 1));
    h.write("money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\n\n[project.optional-dependencies]\ndev = [\"pytest\"]\n\n[build-system]\nrequires = [\"setuptools>=61\"]\nbuild-backend = \"setuptools.build_meta\"\n");
    h.write("money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return f\"${amount}\"\n");
    h.write("money/tests/test_fmt.py", "import pytest\nfrom acme_money import fmt\n\n\ndef test_formats():\n    assert fmt(5) == \"$5\"\n\n\ndef test_wrong():\n    assert fmt(5) == \"5\", \"no dollar\"\n\n\n@pytest.mark.skip(reason=\"later\")\ndef test_later():\n    pass\n\n\nclass TestCents:\n    def test_zero(self):\n        assert fmt(0) == \"$0\"\n");
    h.bit("add money --main src/acme_money/__init__.py");
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/money"));
    let id = format!("{R}/money@{}", comp["head"].as_str().unwrap());
    let scope = signer(&h, "signer");
    // (a failing test fails the build; its results are recorded all the same)
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally --always-succeed"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "failed", "{out}\n{v}");
    let data = builder_data(&v);
    let tests = recorded_tests(&data);
    assert_eq!(tests["success"], false, "{tests}");
    assert!(tests["start"].as_u64().is_some(), "{tests}");
    let files = tests["testFiles"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{tests}");
    let f = &files[0];
    assert_eq!(f["file"], "tests/test_fmt.py", "{tests}");
    assert_eq!((f["pass"].as_u64(), f["failed"].as_u64(), f["pending"].as_u64()), (Some(2), Some(1), Some(1)), "{tests}");
    let t = |name: &str| f["tests"].as_array().unwrap().iter().find(|t| t["name"] == name).cloned().unwrap_or_else(|| panic!("no {name}: {tests}"));
    assert_eq!(t("test_formats")["status"], "passed");
    assert!(t("test_formats")["duration"].is_number(), "{tests}");
    assert_eq!(t("test_later")["status"], "skipped");
    assert_eq!(t("test_zero")["ancestor"], serde_json::json!(["TestCents"]));
    assert_eq!(t("test_wrong")["status"], "failed");
    assert!(t("test_wrong")["error"].as_str().unwrap().contains("no dollar"), "{tests}");
    let xml = junit_artifact(&h, &scope, &data);
    assert!(xml.contains(&format!("<testsuite name=\"{R}/money@")) && xml.contains("name=\"test_wrong\"") && xml.contains("<failure message="), "{xml}");
}

#[test]
fn sign_records_a_crates_test_results() {
    if !cargo_available() {
        eprintln!("skipped: no cargo on this machine");
        return;
    }
    let (h, id) = exported_unbuilt_crates();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    // (cargo's test output still shown)
    assert!(out.contains("test tests::adds ... ok"), "{out}");
    let v = version(&h, &scope, &id);
    let data = builder_data(&v);
    let tests = recorded_tests(&data);
    assert_eq!(tests["success"], true, "{tests}");
    let lib = tests["testFiles"].as_array().unwrap().iter().find(|f| f["file"] == "src/lib.rs").cloned().unwrap_or_else(|| panic!("{tests}"));
    assert_eq!(lib["tests"][0], serde_json::json!({ "ancestor": ["tests"], "name": "adds", "status": "passed" }), "{tests}");
    assert_eq!(lib["pass"], 1);
    let xml = junit_artifact(&h, &scope, &data);
    assert!(xml.contains("<testcase classname=\"src/lib.rs\" name=\"adds\"/>"), "{xml}");
}

#[test]
fn sign_records_a_maven_modules_test_results() {
    if !tool_available("mvn") {
        eprintln!("skipped: no mvn on this machine");
        return;
    }
    let (h, id) = exported_unbuilt_maven();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    let data = builder_data(&v);
    let tests = recorded_tests(&data);
    assert_eq!(tests["success"], true, "{tests}");
    let files = tests["testFiles"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{tests}");
    assert_eq!(files[0]["file"], "src/test/java/com/acme/billing/InvoiceTest.java", "{tests}");
    assert_eq!(files[0]["tests"][0]["name"], "formats", "{tests}");
    assert_eq!(files[0]["tests"][0]["status"], "passed", "{tests}");
    assert_eq!(files[0]["pass"], 1);
    junit_artifact(&h, &scope, &data);
}

/// The root project of a web framework's layout (its testpaths; example apps under it, projects of their own whose
/// conftest imports their own package): its build runs and records only what its own pytest runs.
#[test]
fn sign_records_only_the_tests_the_projects_own_pytest_runs() {
    if !python().arg("--version").output().is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\"],", 1));
    h.write("pyproject.toml", "[project]\nname = \"webby\"\nversion = \"1.0.0\"\n\n[project.optional-dependencies]\ndev = [\"pytest\"]\n\n[build-system]\nrequires = [\"setuptools>=61\"]\nbuild-backend = \"setuptools.build_meta\"\n\n[tool.setuptools.packages.find]\nwhere = [\"src\"]\n\n[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\n");
    h.write("src/webby/__init__.py", "def hello() -> str:\n    return 'hi'\n");
    h.write("tests/test_app.py", "from webby import hello\n\n\ndef test_hello():\n    assert hello() == 'hi'\n");
    h.write("examples/js/pyproject.toml", "[project]\nname = \"js-example\"\nversion = \"0.1.0\"\n");
    h.write("examples/js/js_example/__init__.py", "");
    h.write("examples/js/tests/conftest.py", "import js_example\n");
    h.write("examples/js/tests/test_js.py", "def test_js():\n    assert True\n");
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/webby"));
    let id = format!("{R}/webby@{}", comp["head"].as_str().unwrap_or_else(|| panic!("no head: {comp}")));
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let tests = recorded_tests(&builder_data(&v));
    let files: Vec<&str> = tests["testFiles"].as_array().unwrap().iter().map(|f| f["file"].as_str().unwrap()).collect();
    assert_eq!(files, vec!["tests/test_app.py"], "{tests}");
    assert_eq!(tests["success"], true, "{tests}");
}

/// A project requiring another Python than the machine's default: the build's venv is made with one that has it -
/// installed, compiled and tested on it.
#[test]
fn sign_builds_a_python_project_on_the_python_it_requires() {
    let Some((other, _)) = other_python() else {
        eprintln!("skipped: only one Python on this machine");
        return;
    };
    let (major, minor) = other.split_once('.').unwrap();
    let pyproject = format!("[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\nrequires-python = \"=={other}.*,<4.0\"\n\n[project.optional-dependencies]\ndev = [\"pytest\"]\n\n[build-system]\nrequires = [\"setuptools>=61\"]\nbuild-backend = \"setuptools.build_meta\"\n");
    let test = format!("import sys\n\n\ndef test_runs_on_the_required_python():\n    assert sys.version_info[:2] == ({major}, {minor})\n");
    let h = Helper::with_remote(R);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\"],", 1));
    h.write("money/pyproject.toml", &pyproject);
    h.write("money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return f\"${amount}\"\n");
    h.write("money/tests/test_version.py", &test);
    h.bit("add money --main src/acme_money/__init__.py");
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    let comp = cat(&h, &h.ws, &format!("cat-component {R}/money"));
    let id = format!("{R}/money@{}", comp["head"].as_str().unwrap());
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign {id} --save-locally"));
    assert!(ok, "{out}");
    let v = version(&h, &scope, &id);
    assert_eq!(v["buildStatus"], "succeed", "{out}\n{v}");
    let tests = recorded_tests(&builder_data(&v));
    assert_eq!(tests["success"], true, "{tests}");
    assert_eq!(tests["testFiles"][0]["pass"], 1, "{tests}");
}

/// `sign --lane <lane>` without ids signs the lane's components: one deleted on the lane (its entry `isDeleted`, its
/// head the deletion) has nothing to build and isn't among them.
#[test]
fn sign_lane_without_ids_leaves_out_a_component_deleted_on_the_lane() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer: number = 42;\n");
    h.write("comp2/index.ts", "export const other: number = 7;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const answer: number = 43;\n");
    h.write("comp2/index.ts", "export const other: number = 8;\n");
    h.bit("snap --skip-build -m lane");
    export_without_envs(&h);
    h.bit("delete comp2 --silent --lane");
    h.bit("snap --skip-build -m deleted");
    export_without_envs(&h);
    let scope = signer(&h, "signer");
    let (ok, out) = bitx(&h, &scope, &format!("sign --lane {R}/dev --partial --always-succeed --legacy-output"));
    assert!(ok, "{out}");
    assert!(out.contains("comp1"), "comp1 is signed: {out}");
    assert!(!out.contains("comp2"), "the deleted comp2 isn't signed: {out}");
}

/// A component on main and a lane `dev` with `snaps` snaps of it, exported: (the case, main's head, the lane head).
fn lane_snaps(snaps: usize) -> (Helper, String, String) {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer: number = 1;\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    export_without_envs(&h);
    let main_head = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    h.bit("lane create dev");
    for i in 0..snaps {
        h.write("comp1/index.ts", &format!("export const answer: number = {};\n", i + 2));
        h.bit(&format!("snap --skip-build -m lane-{i}"));
    }
    export_without_envs(&h);
    let lane_head = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    (h, main_head, lane_head)
}

/// [`lane_snaps`] with the lane head signed and pushed (as Ripple builds a lane snap): (the case, the bare signer
/// scope, main's head, the lane head).
fn signed_lane_snaps(snaps: usize) -> (Helper, PathBuf, String, String) {
    let (h, main_head, lane_head) = lane_snaps(snaps);
    let scope = signer(&h, "signer");
    sign_lane_head(&h, &scope, &lane_head);
    (h, scope, main_head, lane_head)
}

fn sign_lane_head(h: &Helper, scope: &Path, lane_head: &str) {
    let (ok, out) = bitx(h, scope, &format!("sign {R}/comp1@{lane_head} --lane {R}/dev --push --partial --always-succeed"));
    assert!(ok, "{out}");
    assert_eq!(version(h, &h.root.join(R), &format!("{R}/comp1@{lane_head}"))["buildStatus"], "failed");
}

/// The remote's Version of `hash` still has the sign's build: its status, the builder's pipeline, the sign's log.
fn assert_remote_keeps_build(h: &Helper, hash: &str) -> Value {
    let v = version(h, &h.root.join(R), &format!("{R}/comp1@{hash}"));
    assert_eq!(v["buildStatus"], "failed", "the remote lost the build: {v}");
    assert!(builder_data(&v)["pipeline"].as_array().is_some_and(|p| !p.is_empty()), "the remote lost the builder data: {v}");
    assert!(v["modified"].as_array().into_iter().flatten().any(|m| m["message"] == "sign. buildStatus: failed"), "{v}");
    v
}

/// A lane snap signed on the remote, then fast-forwarded into main and main exported: the merge takes the remote's
/// signed Version (legacy re-fetches an unbuilt Version on import), and main's export never replaces the remote's
/// build with the workspace's unbuilt copy.
#[test]
fn a_fast_forward_merge_of_a_signed_lane_snap_keeps_its_build_on_export() {
    let (h, _, _, lane_head) = signed_lane_snaps(1);
    h.bit("switch main -x");
    h.bit(&format!("lane merge {R}/dev -x"));
    assert_eq!(h.json(&format!("cat-component {R}/comp1@{lane_head}"))["buildStatus"], "failed", "the merge kept the unbuilt local Version");
    export_without_envs(&h);
    assert_remote_keeps_build(&h, &lane_head);
    // a fresh import gets the build
    let other = h.another_workspace("ws2", R);
    other.bit(&format!("import {R}/comp1"));
    assert_eq!(other.json(&format!("cat-component {R}/comp1@{lane_head}"))["buildStatus"], "failed");
}

/// The same with a squash (two lane snaps): the squashed head goes to main with its new parents and the sign's build.
#[test]
fn a_squashed_merge_of_a_signed_lane_snap_keeps_its_build_on_export() {
    let (h, _, main_head, lane_head) = signed_lane_snaps(2);
    h.bit("switch main -x");
    h.bit(&format!("lane merge {R}/dev -x"));
    export_without_envs(&h);
    let v = assert_remote_keeps_build(&h, &lane_head);
    assert_eq!(v["parents"], json!([main_head]), "the squash didn't land: {v}");
    assert!(v["squashed"].is_object(), "{v}");
}

/// Signed after the merge, before main's export (the workspace squashed the unbuilt copy): the export takes the
/// remote's build into the squashed Version instead of replacing it.
#[test]
fn a_lane_snap_signed_after_the_merge_keeps_its_build_on_main_export() {
    let (h, main_head, lane_head) = lane_snaps(2);
    h.bit("switch main -x");
    h.bit(&format!("lane merge {R}/dev -x"));
    let scope = signer(&h, "signer");
    sign_lane_head(&h, &scope, &lane_head);
    export_without_envs(&h);
    let v = assert_remote_keeps_build(&h, &lane_head);
    assert_eq!(v["parents"], json!([main_head]), "the squash didn't land: {v}");
    // the workspace has the remote's build too
    assert_eq!(h.json(&format!("cat-component {R}/comp1@{lane_head}"))["buildStatus"], "failed");
}

/// A diverged merge (main moved on since the lane forked): main's merge snap keeps the signed lane snap as a parent,
/// and main's export leaves the remote's build of it as it was.
#[test]
fn a_diverged_merge_of_a_signed_lane_snap_keeps_its_build_on_export() {
    let (h, _, _, lane_head) = signed_lane_snaps(1);
    h.bit("switch main -x");
    h.write("comp1/other.ts", "export const other = 1;\n");
    h.bit("snap --skip-build -m main-moved");
    export_without_envs(&h);
    h.bit(&format!("lane merge {R}/dev -x"));
    export_without_envs(&h);
    assert_remote_keeps_build(&h, &lane_head);
    assert_eq!(h.json(&format!("cat-component {R}/comp1@{lane_head}"))["buildStatus"], "failed", "the workspace kept the unbuilt Version");
}

/// Signed, merged (the workspace's copy now has that build, then the squash), then signed again before main's export:
/// the export doesn't replace the newer build with the workspace's older one (the last `modified` entry decides, as
/// import does).
#[test]
fn a_lane_snap_signed_again_after_the_merge_keeps_its_newer_build_on_main_export() {
    let (h, _, main_head, lane_head) = signed_lane_snaps(2);
    h.bit("switch main -x");
    h.bit(&format!("lane merge {R}/dev -x"));
    let local = h.json(&format!("cat-component {R}/comp1@{lane_head}"));
    assert_eq!(local["buildStatus"], "failed", "{local}");
    let again = signer(&h, "signer2");
    sign_lane_head(&h, &again, &lane_head);
    let signs = |v: &Value| v["modified"].as_array().into_iter().flatten().filter(|m| m["message"].as_str().is_some_and(|x| x.starts_with("sign."))).count();
    let before = signs(&version(&h, &h.root.join(R), &format!("{R}/comp1@{lane_head}")));
    assert_eq!(before, 2, "the second sign wasn't recorded");
    export_without_envs(&h);
    let v = assert_remote_keeps_build(&h, &lane_head);
    assert_eq!(signs(&v), 2, "the remote lost the newer sign: {v}");
    assert_eq!(v["parents"], json!([main_head]), "the squash didn't land: {v}");
}

/// `export --all-versions` on main sends every version, but a lane snap the remote signed after the merge goes as the
/// remote has it (the workspace takes its build first), never as the workspace's unbuilt copy.
#[test]
fn export_all_versions_after_a_merge_keeps_a_signed_lane_snaps_build() {
    let (h, _, lane_head) = lane_snaps(1);
    h.bit("switch main -x");
    h.bit(&format!("lane merge {R}/dev -x"));
    let scope = signer(&h, "signer");
    sign_lane_head(&h, &scope, &lane_head);
    let r = h.run_with("export --all-versions", &[("BITX_EXPORT_BITX_ENVS", "1")]);
    assert!(r.ok, "bit export --all-versions failed:\n{}", r.out);
    assert_remote_keeps_build(&h, &lane_head);
    assert_eq!(h.json(&format!("cat-component {R}/comp1@{lane_head}"))["buildStatus"], "failed", "the export sent the workspace's unbuilt copy");
}
