//! Bit's runtime (~1 GB: `@teambit/bit` and its core aspects, what builds, testers, linters and apps on Bit's framework
//! run on) is bitx's own, in ~/.bitx/runtime - nothing else on the machine is used (a Bit installed by bvm in ~/.bvm
//! is ignored). Native commands never install it; `bitx install` / `bitx link` of a workspace that needs it install it
//! in the foreground (and update an outdated one in place to Bit's release tree), never with `BITX_RUNTIME=lazy` (what
//! the harness sets for every other case). A workspace whose envs and aspects need its core aspects linked gets them
//! once it's on the machine. Each case starts with no runtime in its HOME (the harness links the user's in: those
//! links go); the runtimes a case installs are stand-ins from a local registry, the ones it runs Bit's code on the
//! user's, linked in.

use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;
use std::fs;
use std::path::{Path, PathBuf};

/// The Bit version bitx runs (install.rs `bit_runtime_version`)
const BIT: &str = "2.2.164";

/// A case with no Bit runtime in its HOME: the harness's links to the user's runtime projects removed (links only,
/// nothing they point to).
fn without_runtime(h: &Helper) {
    let rt = h.root.join("home/.bitx/runtime");
    for e in fs::read_dir(&rt).into_iter().flatten().flatten() {
        if fs::symlink_metadata(e.path()).is_ok_and(|m| m.file_type().is_symlink()) {
            unlink(&e.path());
        }
    }
}

/// The runtime projects bitx installed in the case's HOME for Bit itself (`bit-<version>`)
fn bit_runtimes(h: &Helper) -> Vec<String> {
    fs::read_dir(h.root.join("home/.bitx/runtime"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("bit-") && !n.ends_with(".lock"))
        .collect()
}

/// A component on a core env that runs on Bit's framework (so an install wants Bit's core aspects linked), with no
/// packages to install.
fn framework_workspace(h: &Helper) {
    h.write("comp1/index.ts", "export const comp1 = 1;\n");
    h.bit("add comp1");
    h.bit("env set comp1 teambit.harmony/empty-env");
}

/// A complete-looking bvm install of Bit `BIT` in the case's HOME (what an earlier bitx would have used as the
/// runtime): Bit's package with its entry point, harmony, legacy and every core aspect at the top of a flat
/// node_modules, and the marker of a finished install. Returns its node_modules.
fn fake_bvm(h: &Helper) -> PathBuf {
    let nm = h.root.join(format!("home/.bvm/versions/{BIT}/bit-{BIT}/node_modules"));
    let pkg = |name: &str, version: &str| {
        fs::create_dir_all(nm.join(name)).unwrap();
        fs::write(nm.join(name).join("package.json"), json!({ "name": name, "version": version }).to_string()).unwrap();
    };
    pkg("@teambit/bit", BIT);
    fs::create_dir_all(nm.join("@teambit/bit/dist")).unwrap();
    fs::write(nm.join("@teambit/bit/dist/load-bit.js"), "module.exports = {};\n").unwrap();
    pkg("@teambit/harmony", "0.4.12");
    pkg("@teambit/legacy", BIT);
    for name in core_aspect_packages().iter().filter(|n| *n != "@teambit/bit") {
        pkg(name, "1.0.0");
    }
    fs::create_dir_all(nm.join("@teambit/preview/dist")).unwrap();
    fs::write(nm.join(".modules.yaml"), "nodeLinker: hoisted\n").unwrap();
    nm
}

/// Bit's core aspect packages (bit-core's deps/core_aspects.rs list)
fn core_aspect_packages() -> Vec<String> {
    let src = include_str!("../../bit-core/src/deps/core_aspects.rs");
    let list = &src[src.find("CORE_ASPECT_PACKAGES").unwrap()..];
    let list = &list[..list.find("];").unwrap()];
    list.split('"').skip(1).step_by(2).map(String::from).collect()
}

/// A stand-in for bitx's install of Bit's runtime in the case's HOME (`~/.bitx/runtime/bit-<version>`, complete):
/// Bit's package, the React env and a few core aspects, no code. Returns its node_modules.
fn standin_runtime(h: &Helper) -> PathBuf {
    let project = h.root.join(format!("home/.bitx/runtime/bit-{BIT}"));
    let nm = project.join("node_modules");
    for (name, version) in [("@teambit/bit", BIT), ("@teambit/react", "1.0.0"), ("@teambit/component", "1.0.0"), ("@teambit/envs", "1.0.0")] {
        fs::create_dir_all(nm.join(name)).unwrap();
        fs::write(nm.join(name).join("package.json"), json!({ "name": name, "version": version }).to_string()).unwrap();
    }
    fs::write(project.join(".bitx-complete"), "").unwrap();
    nm
}

/// A local registry with a stand-in Bit runtime (`@teambit/bit` at `BIT` depending on the React env and a core
/// aspect, no code), every package routed to it: what bitx's install of Bit's runtime installs, in a moment.
fn standin_runtime_registry(h: &Helper) -> NpmRegistry {
    let reg = h.npm_registry(&[]);
    reg.route_all(h);
    reg.publish(h, &Package::new("@teambit/bit", BIT).manifest(json!({ "dependencies": { "@teambit/react": "1.0.0", "@teambit/component": "1.0.0" } })));
    reg.publish(h, &Package::new("@teambit/react", "1.0.0"));
    reg.publish(h, &Package::new("@teambit/component", "1.0.0"));
    reg
}

/// Waits up to `secs` for `done`, else fails naming `what`
fn wait_until(secs: u64, what: &str, done: impl Fn() -> bool) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while !done() {
        assert!(std::time::Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// The case's runtime project for Bit (`~/.bitx/runtime/bit-<version>`), and whether it's complete
fn runtime_project(h: &Helper) -> PathBuf {
    h.root.join(format!("home/.bitx/runtime/bit-{BIT}"))
}

fn runtime_complete(h: &Helper) -> bool {
    let p = runtime_project(h);
    p.join(".bitx-complete").exists() && p.join("node_modules/@teambit/bit/package.json").exists()
}

/// Where the workspace's `node_modules/<name>` resolves (None: not there)
fn resolved(h: &Helper, name: &str) -> Option<PathBuf> {
    fs::canonicalize(h.path(&format!("node_modules/{name}"))).ok()
}

fn canonical(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap()
}

/// install, status, snap and export - what CI runs - never download Bit's runtime, even for a workspace whose envs
/// need its core aspects: the install records that they're wanted, and says how they come.
#[test]
fn native_commands_never_install_bits_runtime() {
    let h = Helper::with_remote("my-remote");
    without_runtime(&h);
    framework_workspace(&h);
    let out = h.bit("install");
    assert!(out.contains("core aspects are linked once Bit's runtime is installed"), "{out}");
    assert!(h.path("node_modules/.bitx-core-aspects-pending").exists());
    assert!(resolved(&h, "@teambit/component").is_none());
    h.bit("status");
    h.bit("snap --message first");
    h.bit("export");
    h.bit("list");
    h.bit("log comp1");
    // (up to date: still waiting, still says so)
    assert!(h.bit("install").contains("core aspects are linked once"));
    assert!(bit_runtimes(&h).is_empty(), "{:?}", bit_runtimes(&h));
}

/// A workspace an install left waiting gets its core aspects once Bit's runtime is on the machine: the next install
/// (up to date otherwise) links them, as does `bitx link`.
#[test]
fn pending_core_aspects_are_linked_once_the_runtime_is_there() {
    let h = Helper::new();
    without_runtime(&h);
    framework_workspace(&h);
    h.bit("install");
    assert!(resolved(&h, "@teambit/component").is_none());
    let nm = standin_runtime(&h);
    let out = h.bit("install");
    assert!(!out.contains("core aspects are linked once"), "{out}");
    assert_eq!(resolved(&h, "@teambit/component"), Some(canonical(&nm.join("@teambit/component"))));
    assert!(!h.path("node_modules/.bitx-core-aspects-pending").exists());

    let other = h.another_workspace("ws2", "my-scope");
    framework_workspace(&other);
    // (the runtime moved aside for the install: it waits)
    let project = h.root.join(format!("home/.bitx/runtime/bit-{BIT}"));
    let aside = h.root.join("runtime-aside");
    fs::rename(&project, &aside).unwrap();
    other.bit("install");
    assert!(resolved(&other, "@teambit/component").is_none());
    fs::rename(&aside, &project).unwrap();
    other.bit("link");
    assert_eq!(resolved(&other, "@teambit/component"), Some(canonical(&nm.join("@teambit/component"))));
}

/// The aspect-based env of aspect_env_tester.rs (an aspect whose provider registers a composed node env), as its
/// published package, written into node_modules: nothing is fetched.
const ASPECT_ENV: &str = "teambit.dot-symphony/envs/symphony-node";
const ASPECT_ENV_PKG: &str = "node_modules/@teambit/dot-symphony.envs.symphony-node";
const ASPECT_ENV_EXTENSION: &str = r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.NodeExtension = void 0;
const { NodeAspect } = require("@teambit/node");
const { EnvsAspect } = require("@teambit/envs");
const tsconfig = require('./typescript/tsconfig');
class NodeExtension {
  static async provider([node, envs]) {
    envs.registerEnv(node.compose([node.overrideTsConfig(tsconfig), node.overrideBuildTsConfig(tsconfig)]));
    return new NodeExtension();
  }
}
exports.NodeExtension = NodeExtension;
NodeExtension.dependencies = [NodeAspect, EnvsAspect];
"#;

/// comp1 (with a spec and a composition) on the aspect-based env
fn aspect_env_workspace(h: &Helper) {
    no_bit_cloud(h);
    h.populate_in("remote-scope", 1);
    h.write(
        &format!("{ASPECT_ENV_PKG}/package.json"),
        &json!({ "name": "@teambit/dot-symphony.envs.symphony-node", "version": "0.0.2", "main": "dist/index.js", "componentId": { "scope": "teambit.dot-symphony", "name": "envs/symphony-node", "version": "0.0.2" } }).to_string(),
    );
    h.write(&format!("{ASPECT_ENV_PKG}/dist/index.js"), "\"use strict\";\nObject.defineProperty(exports, \"__esModule\", { value: true });\nexports.default = require(\"./node.extension\").NodeExtension;\n");
    h.write(&format!("{ASPECT_ENV_PKG}/dist/node.extension.js"), ASPECT_ENV_EXTENSION);
    h.write(&format!("{ASPECT_ENV_PKG}/dist/typescript/tsconfig.json"), r#"{ "compilerOptions": { "experimentalDecorators": true } }"#);
    add_ext_to_variant(h, "comp1", "teambit.envs/envs", json!({ "env": ASPECT_ENV }));
    h.write("comp1/comp1.spec.ts", "it('works', () => {});\n");
    h.write("comp1/comp1.composition.ts", "export const Basic = () => null;\n");
}

/// What a snap recorded about comp1's env: its Version's aspects, by id (the env-independent ones too)
fn recorded_env_data(h: &Helper) -> Value {
    let v = h.json("cat-component remote-scope/comp1@latest");
    let mut out = serde_json::Map::new();
    for e in v["extensions"].as_array().into_iter().flatten() {
        let id = e["extensionId"]["name"].as_str().map(|n| format!("{}/{n}", e["extensionId"]["scope"].as_str().unwrap_or(""))).or_else(|| e["name"].as_str().map(String::from)).unwrap_or_default();
        out.insert(id, json!({ "config": e["config"], "data": e["data"] }));
    }
    Value::Object(out)
}

/// A snap of a component on an aspect-based env, with nothing cached, records what it records in a workspace set up
/// with the runtime there: Bit's runtime is asked for its env data (bitx's own - the user's install, linked in after
/// the workspace was set up; a ~/.bvm install of the same Bit beside it is ignored) rather than recording only what
/// any env gets; with no runtime to be had, the snap tries to install it and says it couldn't.
#[test]
fn a_snap_on_an_aspect_based_env_installs_the_runtime_for_its_env_data() {
    let with = Helper::new_with_scope("remote-scope");
    let Ok(runtime) = fs::read_link(with.root.join(format!("home/.bitx/runtime/bit-{BIT}"))) else { return };
    aspect_env_workspace(&with);
    with.bit("snap --message first");
    let expected = recorded_env_data(&with);

    let without = Helper::new_with_scope("remote-scope");
    without_runtime(&without);
    fake_bvm(&without);
    aspect_env_workspace(&without);
    without.bit("status");
    assert!(bit_runtimes(&without).is_empty(), "{:?}", bit_runtimes(&without));
    symlink(&runtime, without.root.join(format!("home/.bitx/runtime/bit-{BIT}"))).unwrap();
    without.bit("snap --message first");
    assert_eq!(recorded_env_data(&without), expected);

    // (and it's not what a snap records when Bit's runtime can't be had - no registry to install it from)
    let blocked = Helper::new_with_scope("remote-scope");
    without_runtime(&blocked);
    aspect_env_workspace(&blocked);
    fs::write(blocked.root.join("home/.npmrc"), "registry=http://127.0.0.1:9/\n").unwrap();
    fake_bvm(&blocked);
    // (bit.cloud off: else its registry, not the blocked one, can install the runtime)
    let r = blocked.run_with("snap --message first", &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("Bit's runtime couldn't be installed"), "{}", r.out);
    assert_ne!(recorded_env_data(&blocked), expected, "the env's data without Bit's runtime is the same: the case doesn't tell them apart");
}

/// An install whose workspace needs Bit's runtime, with none on the machine, installs it in the foreground, as part of
/// the install - in CI or not, the same - saying so, and links the core aspects the workspace waits for. The next
/// install has nothing to get.
#[test]
fn install_gets_the_runtime_for_a_workspace_that_needs_it() {
    for ci in ["0", "1"] {
        let h = Helper::new();
        without_runtime(&h);
        let _reg = standin_runtime_registry(&h);
        framework_workspace(&h);
        let r = h.run_with("install", &[("BITX_RUNTIME", ""), ("CI", ci), ("BITX_BIT_CLOUD", "off")]);
        assert!(r.ok, "{}", r.out);
        assert!(r.out.contains("· setting up Bit's runtime (first time only)…"), "{}", r.out);
        assert!(r.out.contains("Bit's runtime ready · core aspects linked"), "{}", r.out);
        assert!(!r.out.contains("core aspects are linked once"), "{}", r.out);
        assert!(runtime_complete(&h));
        assert!(!h.path("node_modules/.bitx-core-aspects-pending").exists());
        let rt = runtime_project(&h).join("node_modules");
        assert_eq!(resolved(&h, "@teambit/component"), Some(canonical(&rt.join("@teambit/component"))));
        assert_eq!(resolved(&h, "@teambit/bit"), Some(canonical(&rt.join("@teambit/bit"))));
        let again = h.run_with("install", &[("BITX_RUNTIME", ""), ("CI", ci), ("BITX_BIT_CLOUD", "off")]);
        assert!(again.ok && !again.out.contains("Bit's runtime") && !again.out.contains("core aspects are linked once"), "{}", again.out);
    }
}

/// `BITX_RUNTIME=lazy`: an install never gets Bit's runtime - in CI or not - and says how the core aspects come. A
/// workspace whose envs don't need the runtime never gets it, whatever the mode.
#[test]
fn lazy_and_workspaces_without_bit_envs_never_prefetch() {
    let h = Helper::new();
    without_runtime(&h);
    let _reg = standin_runtime_registry(&h);
    framework_workspace(&h);
    for ci in ["0", "1"] {
        let r = h.run_with("install --force", &[("BITX_RUNTIME", "lazy"), ("CI", ci)]);
        assert!(r.ok, "{}", r.out);
        assert!(r.out.contains("core aspects are linked once Bit's runtime is installed"), "{}", r.out);
        assert!(!r.out.contains("setting up Bit's runtime"), "{}", r.out);
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(bit_runtimes(&h).is_empty(), "{:?}", bit_runtimes(&h));

    // (a plain node component on the core node env: nothing of Bit's to run)
    let plain = Helper::new();
    without_runtime(&plain);
    plain.write("comp1/index.ts", "export const comp1 = 1;\n");
    plain.bit("add comp1");
    for mode in ["", "install"] {
        let r = plain.run_with("install --force", &[("BITX_RUNTIME", mode), ("CI", "0")]);
        assert!(r.ok, "{}", r.out);
        assert!(!r.out.contains("Bit's runtime"), "{}", r.out);
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(bit_runtimes(&plain).is_empty(), "{:?}", bit_runtimes(&plain));
}

/// A build started while another bitx installs Bit's runtime (an install in another terminal) waits for that install
/// on the runtime's lock, saying so, never starting a second one, and then runs on the runtime it installed. The other
/// bitx is the case itself here: it holds the lock, then puts the user's runtime in place.
#[test]
fn a_build_during_another_install_of_the_runtime_waits_for_it() {
    use std::io::Read;
    let h = Helper::new();
    let Ok(runtime) = fs::read_link(runtime_project(&h)) else { return };
    without_runtime(&h);
    framework_workspace(&h);
    h.bit("install");
    assert!(h.path("node_modules/.bitx-core-aspects-pending").exists());

    let rt_dir = h.root.join("home/.bitx/runtime");
    let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(rt_dir.join(format!("bit-{BIT}.lock"))).unwrap();
    lock.lock().unwrap();

    let mut build = h.spawn_with("build", &[]);
    let err = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let mut stderr = build.stderr.take().unwrap();
    let sink = err.clone();
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut buf) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    let mut stdout = build.stdout.take().unwrap();
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    wait_until(60, "the build to wait for the other install", || err.lock().unwrap().contains(&format!("waiting for another bitx installing Bit {BIT}'s runtime")));
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(build.try_wait().unwrap().is_none(), "the build didn't wait:\n{}", err.lock().unwrap());
    // (nothing installed by the build meanwhile)
    assert!(!runtime_project(&h).exists());

    // the other install finishes: its runtime in place, the lock released
    symlink(&runtime, runtime_project(&h)).unwrap();
    lock.unlock().unwrap();
    drop(lock);

    let status = build.wait().unwrap();
    reader.join().unwrap();
    let out = out_reader.join().unwrap();
    let err = err.lock().unwrap().clone();
    assert!(status.success(), "the build failed:\n{out}\n{err}");
    assert!(!err.contains("setting up Bit's runtime"), "{err}");
    // (and the core aspects the workspace waited for are linked from it)
    assert!(!h.path("node_modules/.bitx-core-aspects-pending").exists());
    assert_eq!(resolved(&h, "@teambit/component"), Some(canonical(&runtime.join("node_modules/@teambit/component"))));
}

/// A Bit installed by bvm (`~/.bvm`) is never bitx's runtime, even a complete one of the very version: an install
/// waits for bitx's own, and the links an older install made into it (here: still there) are replaced - removed while
/// bitx's runtime isn't on the machine, then linked from it once it is.
#[cfg(unix)]
#[test]
fn a_bit_installed_by_bvm_is_never_used() {
    let h = Helper::new();
    without_runtime(&h);
    let bvm = fake_bvm(&h);
    framework_workspace(&h);
    let link_into_bvm = || {
        fs::create_dir_all(h.path("node_modules/@teambit")).unwrap();
        for name in ["@teambit/component", "@teambit/bit", "@teambit/legacy"] {
            let at = h.path(&format!("node_modules/{name}"));
            unlink(&at);
            symlink(bvm.join(name), &at).unwrap();
        }
    };
    let into_bvm = || -> Vec<String> {
        fs::read_dir(h.path("node_modules/@teambit")).into_iter().flatten().flatten().filter(|e| fs::read_link(e.path()).is_ok_and(|t| t.starts_with(h.root.join("home/.bvm")))).map(|e| e.file_name().to_string_lossy().into_owned()).collect()
    };
    h.bit("install");
    assert!(resolved(&h, "@teambit/component").is_none(), "linked from bvm's Bit");
    assert!(h.path("node_modules/.bitx-core-aspects-pending").exists());
    link_into_bvm();
    // (an install that's up to date otherwise replaces them too)
    let out = h.bit("install");
    assert!(out.contains("core aspects are linked once"), "{out}");
    assert!(into_bvm().is_empty(), "{:?}", into_bvm());

    let rt = standin_runtime(&h);
    link_into_bvm();
    h.bit("install");
    assert!(into_bvm().is_empty(), "{:?}", into_bvm());
    assert_eq!(resolved(&h, "@teambit/component"), Some(canonical(&rt.join("@teambit/component"))));
    assert_eq!(resolved(&h, "@teambit/bit"), Some(canonical(&rt.join("@teambit/bit"))));
    link_into_bvm();
    h.bit("link");
    assert_eq!(resolved(&h, "@teambit/bit"), Some(canonical(&rt.join("@teambit/bit"))));
    // (only links were read: bvm's install is as it was)
    assert!(bvm.join("@teambit/preview/dist").read_dir().unwrap().next().is_none());
    assert_eq!(bit_runtimes(&h), vec![format!("bit-{BIT}")]);
}

/// A pnpm-lock.yaml (v9) of the stand-in runtime of [`an_outdated_runtime_is_updated_in_place`]: Bit at `BIT` with the
/// React env and `@teambit/component` at `component`, their integrities the registry's
fn standin_runtime_lock(reg: &NpmRegistry, component: &str) -> String {
    let integrity = |name: &str, v: &str| reg.packument(name).unwrap()["versions"][v]["dist"]["integrity"].as_str().map(String::from);
    let bit = integrity("@teambit/bit", BIT).unwrap();
    // (a version the registry doesn't have: its fetch fails. Its integrity is no content's - not another version's: the
    // store is content-addressed and shared by the cases (~/.bitx/store), and another case's identical tarball (packed
    // in the same second) there would install it without a fetch)
    let comp = integrity("@teambit/component", component).unwrap_or_else(|| format!("sha512-{}==", "A".repeat(86)));
    let react = integrity("@teambit/react", "1.0.0").unwrap();
    format!(
        "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      '@teambit/bit':\n        specifier: {BIT}\n        version: {BIT}\n\npackages:\n\n  '@teambit/bit@{BIT}':\n    resolution: {{integrity: {bit}}}\n\n  '@teambit/component@{component}':\n    resolution: {{integrity: {comp}}}\n\n  '@teambit/react@1.0.0':\n    resolution: {{integrity: {react}}}\n\nsnapshots:\n\n  '@teambit/bit@{BIT}':\n    dependencies:\n      '@teambit/component': {component}\n      '@teambit/react': 1.0.0\n\n  '@teambit/component@{component}': {{}}\n\n  '@teambit/react@1.0.0': {{}}\n"
    )
}

/// bitx's runtime installed before bitx installed it from Bit's release lockfile (resolved on the day: newer versions
/// than the release's) is updated in place by the next install to the lockfile's tree - only what differs fetched, the
/// replaced versions gone, the workspace relinked - but not while something uses it (here: a process working in it),
/// and only once: a second install finds it current. (The release lockfile is a stand-in's: `BITX_RUNTIME_LOCK`.)
#[cfg(unix)]
#[test]
fn an_outdated_runtime_is_updated_in_place() {
    let h = Helper::new();
    without_runtime(&h);
    let reg = h.npm_registry(&[]);
    reg.route_all(&h);
    reg.publish(&h, &Package::new("@teambit/bit", BIT).manifest(json!({ "dependencies": { "@teambit/react": "1.0.0", "@teambit/component": "^1.0.0" } })));
    reg.publish(&h, &Package::new("@teambit/react", "1.0.0"));
    reg.publish(&h, &Package::new("@teambit/component", "1.0.0"));
    reg.publish(&h, &Package::new("@teambit/component", "1.0.1"));
    framework_workspace(&h);
    let rt = runtime_project(&h);
    let version = |p: PathBuf| -> String { serde_json::from_str::<Value>(&fs::read_to_string(p.join("package.json")).unwrap()).unwrap()["version"].as_str().unwrap().to_string() };
    let pnpm_nodes = || -> Vec<String> { fs::read_dir(rt.join("node_modules/.pnpm")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("@teambit+")).collect() };

    // installed without a release lockfile (BITX_BIT_CLOUD=off: none applies), as before bitx installed from one
    let mut env = vec![("BITX_RUNTIME", ""), ("CI", "1"), ("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0")];
    let r = h.run_with("install", &env);
    assert!(r.ok && r.out.contains("· setting up Bit's runtime (first time only)"), "{}", r.out);
    assert_eq!(version(rt.join("node_modules/@teambit/component")), "1.0.1");
    assert!(!rt.join(".bitx-release-lock").exists());

    // the release's lockfile has component 1.0.0
    let lock = h.root.join("release-pnpm-lock.yaml");
    fs::write(&lock, standin_runtime_lock(&reg, "1.0.0")).unwrap();
    let lock_env = lock.to_string_lossy().into_owned();
    env.push(("BITX_RUNTIME_LOCK", &lock_env));

    // something works in it: not now
    let mut user = std::process::Command::new("sleep").arg("60").current_dir(rt.join("node_modules/@teambit/component")).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let r = h.run_with("install", &env);
    let _ = user.kill();
    let _ = user.wait();
    assert!(r.ok, "{}", r.out);
    // (nothing to act on: not in the output - the log has it, with the process holding the runtime)
    assert!(!r.out.contains("Bit's runtime will update") && !r.out.contains("in use now by"), "{}", r.out);
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    assert!(log.contains(&format!("install: Bit's runtime update to Bit {BIT}'s release deferred to the next install: in use now by sleep 60 in ")), "{log}");
    assert_eq!(version(rt.join("node_modules/@teambit/component")), "1.0.1");

    // a fetch that fails midway (the lockfile names a version the registry doesn't have): the runtime is the one it was
    // - its bit.lock and resolved cache back, nothing of the update's left, still complete and used
    let bit_lock = fs::read(rt.join("bit.lock")).unwrap();
    let broken = h.root.join("broken-pnpm-lock.yaml");
    fs::write(&broken, standin_runtime_lock(&reg, "1.0.2")).unwrap();
    let broken_env_value = broken.to_string_lossy().into_owned();
    let mut broken_env = env.clone();
    *broken_env.last_mut().unwrap() = ("BITX_RUNTIME_LOCK", broken_env_value.as_str());
    let r = h.run_with("install", &broken_env);
    assert!(r.ok, "{}", r.out);
    // (one line: what's missing from where - not the nested install's own output)
    assert!(r.out.contains(&format!("Bit's runtime couldn't be installed from {}: 1 package couldn't be fetched (1 not found there)", reg.url)), "{}", r.out);
    assert!(r.out.contains("(the runtime on this machine, if any, is as it was)"), "{}", r.out);
    assert!(!r.out.contains("install failed"), "{}", r.out);
    assert_eq!(fs::read(rt.join("bit.lock")).unwrap(), bit_lock, "bit.lock changed");
    for gone in ["bit.lock.pre-update", "node_modules/.bitx-resolved.json.pre-update", "pnpm-lock.yaml", ".bitx-installing", ".bitx-release-lock"] {
        assert!(!rt.join(gone).exists(), "{gone} was left");
    }
    assert!(rt.join(".bitx-complete").exists());
    assert_eq!(version(rt.join("node_modules/@teambit/component")), "1.0.1");
    h.bit("link");
    assert_eq!(version(h.path("node_modules/@teambit/component")), "1.0.1");

    // nothing uses it: updated in place
    let r = h.run_with("install", &env);
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains(&format!("· updating Bit's runtime to Bit {BIT}'s release…")), "{}", r.out);
    assert!(r.out.contains(&format!("Bit's runtime updated to Bit {BIT}'s release")), "{}", r.out);
    assert_eq!(version(rt.join("node_modules/@teambit/component")), "1.0.0");
    assert!(!pnpm_nodes().iter().any(|n| n.starts_with("@teambit+component@1.0.1")), "the replaced version stayed: {:?}", pnpm_nodes());
    assert!(rt.join(".bitx-release-lock").exists() && rt.join(".bitx-complete").exists() && !rt.join(".bitx-installing").exists());
    // (the workspace's link follows: Bit's runtime's component, the version it has now)
    assert_eq!(version(h.path("node_modules/@teambit/component")), "1.0.0");
    assert_eq!(resolved(&h, "@teambit/component"), Some(canonical(&rt.join("node_modules/@teambit/component"))));

    // once: the next install finds it current
    let r = h.run_with("install", &env);
    assert!(r.ok && !r.out.contains("Bit's runtime"), "{}", r.out);
}

/// A snapshot of a runtime project: every file under it (its use stamp aside) with its size and modification time
fn runtime_snapshot(project: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(PathBuf, u64, std::time::SystemTime)>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            let Ok(m) = fs::symlink_metadata(&p) else { continue };
            if m.is_dir() {
                walk(&p, base, out);
            } else if p.file_name().is_some_and(|n| n != ".bitx-last-used") {
                out.push((p.strip_prefix(base).unwrap().to_path_buf(), m.len(), m.modified().unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(project, project, &mut out);
    out.sort();
    out
}

/// Native commands never install or update Bit's runtime, even an outdated one with a release lockfile there to
/// update it to: `bitx init`, `bitx impact --offline`, status and compile leave it exactly as it was.
#[test]
fn init_and_impact_never_touch_the_runtime() {
    let h = Helper::new();
    without_runtime(&h);
    framework_workspace(&h);
    let rt = standin_runtime(&h);
    let project = rt.parent().unwrap().to_path_buf();
    fs::write(project.join("bit.lock"), "{}").unwrap();
    let lock = h.root.join("release-pnpm-lock.yaml");
    fs::write(&lock, "lockfileVersion: '9.0'\n").unwrap();
    let lock_value = lock.to_string_lossy().into_owned();
    let env = [("BITX_RUNTIME", ""), ("CI", "0"), ("BITX_RUNTIME_LOCK", lock_value.as_str())];
    let before = runtime_snapshot(&project);
    for cmd in ["init", "impact --offline", "status", "compile"] {
        let r = h.run_with(cmd, &env);
        assert!(r.ok, "bitx {cmd}: {}", r.out);
        assert!(!r.out.contains("Bit's runtime"), "bitx {cmd}: {}", r.out);
    }
    assert_eq!(runtime_snapshot(&project), before);
}

/// With `BITX_BIT_CLOUD=off` (offline, or no bit.cloud) an install never updates Bit's runtime to the release's tree:
/// one installed before bitx installed from the release lockfile stays exactly as it is.
#[test]
fn no_update_with_bit_cloud_off() {
    let h = Helper::new();
    without_runtime(&h);
    framework_workspace(&h);
    let rt = standin_runtime(&h);
    let project = rt.parent().unwrap().to_path_buf();
    fs::write(project.join("bit.lock"), "{}").unwrap();
    let before = runtime_snapshot(&project);
    for args in ["install", "install --force", "link"] {
        let r = h.run_with(args, &[("BITX_RUNTIME", ""), ("CI", "0"), ("BITX_BIT_CLOUD", "off")]);
        assert!(r.ok, "bitx {args}: {}", r.out);
        assert!(!r.out.contains("updating Bit's runtime"), "bitx {args}: {}", r.out);
    }
    assert_eq!(runtime_snapshot(&project), before);
}

/// Through a company registry (npm's configuration names one that isn't bit.cloud's) with the runtime kept on it
/// (`BITX_RUNTIME_REGISTRY=company`), Bit's release lockfile - bit.cloud's tarballs, other integrities than such a
/// registry's copies - doesn't hold: an outdated runtime isn't updated from it (an update that failed on every
/// install), and a first install resolves from that registry. A package of Bit's the registry lacks stops the runtime's
/// install with one line - what's missing, and what the registry has to proxy - never the nested install's own output;
/// the workspace's install still succeeds.
#[test]
fn a_company_registry_never_installs_from_the_release_lockfile() {
    let env = [("BITX_RUNTIME", ""), ("CI", "1"), ("BITX_MIN_RELEASE_AGE", "0"), ("BITX_RUNTIME_REGISTRY", "company")];

    // installed before the release lockfile (no marker): left as it is
    let h = Helper::new();
    without_runtime(&h);
    let reg = h.npm_registry(&[]);
    reg.route_all(&h);
    framework_workspace(&h);
    let rt = standin_runtime(&h);
    let project = rt.parent().unwrap().to_path_buf();
    fs::write(project.join("bit.lock"), "{}").unwrap();
    let before = runtime_snapshot(&project);
    for args in ["install", "link"] {
        let r = h.run_with(args, &env);
        assert!(r.ok, "bitx {args}: {}", r.out);
        assert!(!r.out.contains("updating Bit's runtime") && !r.out.contains("Bit's runtime couldn't"), "bitx {args}: {}", r.out);
    }
    assert_eq!(runtime_snapshot(&project), before);
    assert!(!project.join(".bitx-release-lock").exists());

    // a first install, from the registry, which lacks one of Bit's packages
    let h = Helper::new();
    without_runtime(&h);
    let reg = h.npm_registry(&[]);
    reg.route_all(&h);
    reg.publish(&h, &Package::new("@teambit/bit", BIT).manifest(json!({ "dependencies": { "@teambit/react": "1.0.0", "@teambit/component": "1.0.0" } })));
    reg.publish(&h, &Package::new("@teambit/react", "1.0.0"));
    framework_workspace(&h);
    let r = h.run_with("install", &env);
    assert!(r.ok, "{}", r.out);
    let url = reg.url.trim_end_matches('/');
    assert!(r.out.contains(&format!("Bit's runtime couldn't be installed from {url}: 1 package couldn't be fetched (1 not found there)")), "{}", r.out);
    assert!(r.out.contains(&format!("{url} has to proxy https://node-registry.bit.cloud for @teambit, @bitdev, @bitdesign (and npm for the rest)")), "{}", r.out);
    assert!(!r.out.contains("install failed") && !r.out.contains("accept-registry-integrity"), "{}", r.out);
    assert!(!r.out.contains("couldn't be installed or updated") && r.out.contains("(the runtime on this machine, if any, is as it was)"), "{}", r.out);
    assert!(!runtime_complete(&h));
    // (the whole story in the log)
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    assert!(log.contains("@teambit/component"), "{log}");
}

/// Through a company registry, Bit's runtime still comes from bit.cloud's registry (a loopback stand-in here:
/// `BITX_BIT_REGISTRY_URL`), from the release lockfile, an `.npmrc` of its project's own routing it there: a company
/// registry lacking a version of Bit's (a stale copy of its metadata) can't stop it. When bit.cloud's registry can't be
/// reached, the runtime comes from the company registry, from scratch, as before.
#[test]
fn a_company_registry_still_installs_the_runtime_from_bit_cloud() {
    let case = |cloud_url: Option<&str>, company_has_all: bool| -> (Helper, String, Run) {
        let h = Helper::new();
        without_runtime(&h);
        // the company registry lacks @teambit/component (a stale copy), unless `company_has_all`
        let company = h.npm_registry(&[]);
        company.route_all(&h);
        let bit = || Package::new("@teambit/bit", BIT).manifest(json!({ "dependencies": { "@teambit/react": "1.0.0", "@teambit/component": "1.0.0" } }));
        company.publish(&h, &bit());
        company.publish(&h, &Package::new("@teambit/react", "1.0.0"));
        if company_has_all {
            company.publish(&h, &Package::new("@teambit/component", "1.0.0"));
        }
        let cloud = h.extra_npm_registry("bit-cloud", &[]);
        cloud.publish(&h, &bit());
        cloud.publish(&h, &Package::new("@teambit/react", "1.0.0"));
        cloud.publish(&h, &Package::new("@teambit/component", "1.0.0"));
        let lock = h.root.join("release-pnpm-lock.yaml");
        fs::write(&lock, standin_runtime_lock(&cloud, "1.0.0")).unwrap();
        framework_workspace(&h);
        let cloud_url = cloud_url.map(String::from).unwrap_or_else(|| cloud.url.trim_end_matches('/').to_string());
        let lock = lock.to_string_lossy().into_owned();
        let mut env = vec![("BITX_RUNTIME", ""), ("CI", "1"), ("BITX_MIN_RELEASE_AGE", "0"), ("BITX_BIT_CLOUD", "off"), ("BITX_BIT_REGISTRY_URL", cloud_url.as_str())];
        // (the release lockfile a stand-in's for bit.cloud's stand-in; with that unreachable, Bit's own, as anywhere -
        // a stand-in's would hold on the company registry too: `BITX_RUNTIME_LOCK` is an explicit choice)
        if !company_has_all {
            env.push(("BITX_RUNTIME_LOCK", lock.as_str()));
        }
        let r = h.run_with("install", &env);
        (h, cloud_url, r)
    };

    // from bit.cloud's registry: installed, from the release lockfile
    let (h, cloud_url, r) = case(None, false);
    assert!(r.ok && !r.out.contains("Bit's runtime couldn't"), "{}", r.out);
    assert!(runtime_complete(&h), "{}", r.out);
    let project = runtime_project(&h);
    let rc = fs::read_to_string(project.join(".npmrc")).unwrap();
    assert!(rc.contains(&format!("registry={cloud_url}/")) && rc.contains(&format!("@teambit:registry={cloud_url}/")), "{rc}");
    assert!(project.join(".bitx-release-lock").exists());
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    assert!(log.contains(&format!("Bit's runtime: from {cloud_url} (Bit's release lockfile), not from ")), "{log}");

    // bit.cloud's registry unreachable: from the company registry, resolved there - no route, no release lockfile
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_url = format!("http://{}", dead.local_addr().unwrap());
    drop(dead);
    let (h, _, r) = case(Some(&dead_url), true);
    assert!(r.ok && !r.out.contains("Bit's runtime couldn't"), "{}", r.out);
    assert!(runtime_complete(&h), "{}", r.out);
    let project = runtime_project(&h);
    assert!(!project.join(".npmrc").exists() && !project.join(".bitx-release-lock").exists());
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    assert!(log.contains(&format!("Bit's runtime: from {dead_url} failed, installing it from ")), "{log}");
}

/// bitx's own installs (Bit's runtime) take Bit's own packages (`@teambit`, `@bitdev`, `@bitdesign`) as a Bit release
/// pins them, fresh ones too: a range the 24-hour minimum release age held back would leave the runtime a package
/// short, which fails its install. Any other package keeps the guard there, an explicit `BITX_MIN_RELEASE_AGE` wins,
/// and a workspace's install holds a fresh version back as before. (The policy applies to npm's packages: the local
/// registry stands in for npm's, `BITX_NPM_REGISTRY_URL`.)
#[test]
fn the_runtime_takes_fresh_versions_a_workspace_holds_back() {
    // a stand-in runtime whose `@teambit/bit` also depends on `extra` (all published now)
    let case = |extra: Option<(&str, &str)>| -> (Helper, NpmRegistry) {
        let h = Helper::new();
        without_runtime(&h);
        let reg = h.npm_registry(&[]);
        reg.route_all(&h);
        let mut deps = json!({ "@teambit/react": "1.0.0", "@teambit/component": "^1.0.0" });
        if let Some((name, range)) = extra {
            deps[name] = json!(range);
            reg.publish(&h, &Package::new(name, "1.0.0"));
        }
        reg.publish(&h, &Package::new("@teambit/bit", BIT).manifest(json!({ "dependencies": deps })));
        reg.publish(&h, &Package::new("@teambit/react", "1.0.0"));
        reg.publish(&h, &Package::new("@teambit/component", "1.0.0"));
        framework_workspace(&h);
        (h, reg)
    };
    let env = |reg: &NpmRegistry| vec![("BITX_RUNTIME".to_string(), String::new()), ("CI".into(), "1".into()), ("BITX_BIT_CLOUD".into(), "off".into()), ("BITX_NPM_REGISTRY_URL".into(), reg.url.clone())];
    let run = |h: &Helper, env: &[(String, String)]| h.run_with("install", &env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>());

    // Bit's own packages, fresh: taken (no BITX_MIN_RELEASE_AGE - the default policy)
    let (h, reg) = case(None);
    let r = run(&h, &env(&reg));
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("Bit's runtime ready"), "{}", r.out);
    assert!(runtime_complete(&h));
    assert!(runtime_project(&h).join("node_modules/@teambit/component/package.json").exists());

    // another package, fresh: still held back - the runtime's install stops, saying why
    let (h, reg) = case(Some(("fresh-npm-dep", "^1.0.0")));
    let r = run(&h, &env(&reg));
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("Bit's runtime couldn't be installed from") && r.out.contains("1 package couldn't be fetched (1 newer than the minimum release age allows)"), "{}", r.out);
    assert!(!runtime_complete(&h));

    // an explicit BITX_MIN_RELEASE_AGE wins, for Bit's own packages too
    let (h, reg) = case(None);
    let mut explicit = env(&reg);
    explicit.push(("BITX_MIN_RELEASE_AGE".into(), "1440".into()));
    let r = run(&h, &explicit);
    assert!(r.out.contains("1 package couldn't be fetched (1 newer than the minimum release age allows)"), "{}", r.out);
    assert!(!runtime_complete(&h));

    // a workspace's first install: a component's dependency on a range only a version published now satisfies
    let w = Helper::new();
    let wreg = w.npm_registry(&[]);
    wreg.route_all(&w);
    wreg.publish(&w, &Package::new("fresh-dep", "1.0.0"));
    w.write("comp1/index.ts", "import fresh from 'fresh-dep';\nexport const comp1 = fresh;\n");
    w.bit("add comp1");
    w.bit("deps set comp1 fresh-dep@^1.0.0");
    let r = w.run_with("install", &[("BITX_BIT_CLOUD", "off"), ("BITX_NPM_REGISTRY_URL", wreg.url.as_str())]);
    assert!(r.out.contains("only versions published in the last 24 hours satisfy it"), "{}", r.out);
    assert!(!w.path("node_modules/fresh-dep/package.json").exists(), "{}", r.out);
}

/// The workspace's links into Bit's runtime (`node_modules/@teambit/<name>`, by link): (link, the target it names)
fn runtime_links(h: &Helper) -> Vec<(PathBuf, PathBuf)> {
    let mut out: Vec<(PathBuf, PathBuf)> = fs::read_dir(h.path("node_modules/@teambit"))
        .unwrap()
        .flatten()
        .filter_map(|e| fs::read_link(e.path()).ok().map(|t| (e.path(), t)))
        .filter(|(_, t)| t.to_string_lossy().contains("/.bitx/runtime/"))
        .collect();
    out.sort();
    out
}

/// Every link an install of the workspace makes into a freshly installed Bit's runtime names a directory the runtime
/// has. When the runtime's layout changes under the links - an in-place update to Bit's release lockfile names a core
/// aspect's directory by its peers (`@teambit+compiler@1.0.0_react@19.0.0` where the install had
/// `@teambit+compiler@1.0.0`), or the other way, or node_modules copied from another home - loading Bit or the envs
/// (here a lint) re-points each at the runtime's own copy of that package, as an install links it, when it's the
/// version the link named: never another copy (a variant built against other peers loads a second instance). A link
/// into an earlier bitx runtime, or at a version the runtime doesn't have, stays, named with the fix.
#[cfg(unix)]
#[test]
fn runtime_links_resolve_to_the_runtimes_own_directories() {
    let h = Helper::new();
    without_runtime(&h);
    let reg = h.npm_registry(&[]);
    reg.route_all(&h);
    reg.publish(&h, &Package::new("@teambit/bit", BIT).manifest(json!({ "dependencies": { "@teambit/react": "1.0.0", "@teambit/compiler": "1.0.0", "@teambit/builder": "1.0.0" } })));
    for name in ["@teambit/react", "@teambit/compiler", "@teambit/builder"] {
        reg.publish(&h, &Package::new(name, "1.0.0"));
    }
    framework_workspace(&h);

    // a fresh runtime, installed by the workspace's install: every link resolves
    let r = h.run_with("install", &[("BITX_RUNTIME", ""), ("CI", "1"), ("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0")]);
    assert!(r.ok && r.out.contains("· setting up Bit's runtime (first time only)"), "{}", r.out);
    let rt = runtime_project(&h).join("node_modules");
    let links = runtime_links(&h);
    for name in ["@teambit/bit", "@teambit/builder", "@teambit/compiler", "@teambit/react"] {
        assert!(links.iter().any(|(l, _)| *l == h.path(&format!("node_modules/{name}"))), "{name} isn't linked into the runtime: {links:?}");
    }
    for (link, target) in &links {
        assert!(target.join("package.json").is_file(), "{} names {}, which the runtime doesn't have", link.display(), target.display());
    }

    // the runtime re-laid out: the compiler's directory named by its peers (its root link following, as an update
    // leaves it), and a second variant of the builder beside its own
    let pnpm = rt.join(".pnpm");
    fs::rename(pnpm.join("@teambit+compiler@1.0.0"), pnpm.join("@teambit+compiler@1.0.0_react@19.0.0")).unwrap();
    unlink(&rt.join("@teambit/compiler"));
    symlink("../.pnpm/@teambit+compiler@1.0.0_react@19.0.0/node_modules/@teambit/compiler", rt.join("@teambit/compiler")).unwrap();
    // (a variant of the builder beside its own: never taken)
    let builder_variant = pnpm.join("@teambit+builder@1.0.0_react@18.0.0/node_modules/@teambit/builder");
    fs::create_dir_all(&builder_variant).unwrap();
    fs::write(builder_variant.join("package.json"), json!({ "name": "@teambit/builder", "version": "1.0.0" }).to_string()).unwrap();
    // the workspace's links: the compiler's at the directory that's gone, Bit's at a peer variant the runtime doesn't
    // have, React's and the builder's (at its other variant) into another home's runtime
    let home = fs::canonicalize(h.root.join("home")).unwrap().to_string_lossy().into_owned();
    let repoint = |name: &str, from: &str, to: &str| {
        let link = h.path(&format!("node_modules/{name}"));
        let target = fs::read_link(&link).unwrap().to_string_lossy().replace(from, to);
        unlink(&link);
        symlink(&target, &link).unwrap();
        assert!(!link.exists(), "{target} exists");
    };
    repoint("@teambit/bit", &format!("@teambit+bit@{BIT}/"), &format!("@teambit+bit@{BIT}_react@20.0.0/"));
    repoint("@teambit/react", &home, "/nonexistent/another-home");
    repoint("@teambit/builder", &home, "/nonexistent/another-home");
    repoint("@teambit/builder", "@teambit+builder@1.0.0/", "@teambit+builder@1.0.0_react@18.0.0/");
    assert!(!h.path("node_modules/@teambit/compiler").exists());
    // two that stay: one into an earlier bitx runtime, one at a version the runtime doesn't have
    let earlier = h.path("node_modules/@teambit/envs");
    symlink(format!("{home}/.bitx/runtime/bit-2.2.100/node_modules/.pnpm/@teambit+envs@1.0.0/node_modules/@teambit/envs"), &earlier).unwrap();
    let missing = h.path("node_modules/@teambit/component");
    symlink(format!("{home}/.bitx/runtime/bit-{BIT}/node_modules/.pnpm/@teambit+component@9.9.9/node_modules/@teambit/component"), &missing).unwrap();

    let r = h.run("lint");
    for name in ["@teambit/bit", "@teambit/builder", "@teambit/compiler", "@teambit/react"] {
        let link = h.path(&format!("node_modules/{name}"));
        assert_eq!(fs::canonicalize(&link).ok(), Some(canonical(&rt.join(name))), "{}: {}", link.display(), r.out);
    }
    assert!(!earlier.exists() && !missing.exists());
    assert!(r.out.contains("node_modules links @teambit/envs to an earlier bitx runtime (Bit 2.2.100): run `"), "{}", r.out);
    assert!(r.out.contains("node_modules links @teambit/component to a version bitx's runtime doesn't have: run `"), "{}", r.out);
    assert!(!r.out.contains("to a Bit install that isn't on this machine"), "{}", r.out);
}
