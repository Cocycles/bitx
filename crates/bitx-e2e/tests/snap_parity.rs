//! What a snap records, as legacy records it for the same change:
//! - the builder's plannedTasks come from the env even with a cold env cache (not the parent's executed pipeline);
//!   an env the probe can't load is reported (not cached: asked again next time);
//! - a generic bit-app's application data is `{ appName }` alone (legacy's `type: app.applicationType` is undefined);
//! - an offline snap (dependency versions that can't be fetched) takes their flattened dependencies from the parent
//!   version's graph, like legacy's "found in previous versions";
//! - a component with component dependencies gets its complete dependencies graph (its component dependencies'
//!   package trees, its env's packages), and a fresh import installs from it.

use crate::common;

use common::*;
use std::fs;
use std::path::Path;

const R: &str = "remote-scope";

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap().flatten() {
        let p = e.path();
        let t = dst.join(e.file_name());
        let ft = e.file_type().unwrap();
        if ft.is_symlink() {
            symlink(fs::read_link(&p).unwrap(), &t).unwrap();
        } else if ft.is_dir() {
            copy_dir(&p, &t);
        } else {
            fs::copy(&p, &t).unwrap();
        }
    }
}

/// `bit <line>` whose output is JSON.
fn plain(h: &Helper, line: &str) -> Value {
    let out = h.bit(line);
    serde_json::from_str(&out[out.find(['[', '{']).unwrap_or(0)..]).unwrap_or_else(|e| panic!("bit {line}: {e}\n{out}"))
}

/// The Version `.bitmap` points `name` at.
fn version_of(h: &Helper, name: &str) -> Value {
    let comp = plain(h, &format!("cat-component {name}"));
    let text = h.read(".bitmap");
    let bitmap: Value = serde_json::from_str(&text[text.find("{\n").unwrap()..]).unwrap();
    let v = bitmap[name]["version"].as_str().unwrap().to_string();
    let hash = comp["versions"][&v].as_str().map(String::from).unwrap_or(v);
    plain(h, &format!("cat-object {hash}"))
}

fn ext<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == name || e["extensionId"]["name"] == name).unwrap_or(&Value::Null)
}

// ---- plannedTasks with a cold env cache ----

/// The env: an exported component (`R/custom-env@0.0.1`), not in the workspace using it.
const ENV: &str = "remote-scope/custom-env@0.0.1";

/// A stand-in for Bit's runtime in the workspace (`@teambit/bit` with dist/load-bit.js): every env it's asked about
/// plans the tasks in its tasks.json - `$objects` there stands for whether the probe's scope objects are a link to the
/// workspace's (the same entries; no path compared, so the same on Windows), `$roots` for whether it loads envs from
/// the root components' dirs. With a `fails` file, no env loads (Bit falls back to its default env); with a `slow` file
/// each probe takes a second (probes running at once overlap). Like Bit, it takes only a full component id
/// (`<scope>/<name>`), and it checks its probe workspace is intact when it answers. The cases snap with
/// `--skip-build`: a component of a `file://` scope is otherwise built after its snap, whose outcome (the stand-in env
/// isn't installed) is no part of what the snap records.
fn fake_bit_runtime(h: &Helper, tasks: &[&str]) {
    let load = r#"const fs = require('fs'); const path = require('path');
exports.loadBit = async (dir) => {
  // (a `single-fails` file: the single-env probe, env_data.js - no workspace file argument - dies)
  if (fs.existsSync(path.join(__dirname, 'single-fails')) && !process.argv[7]) throw new Error('the single-env probe fails');
  const seen = {
    // (the workspace's root from the batch probe's workspace file, its 6th argument; the single-env probe has none)
    $objects: () => {
      if (!process.argv[7] || !fs.existsSync(process.argv[7])) return 'no workspace file';
      const probe = path.join(dir, '.bit', 'objects');
      const own = path.join(JSON.parse(fs.readFileSync(process.argv[7], 'utf8')).root, '.bit', 'objects');
      fs.writeFileSync(path.join(own, 'bitx-e2e-marker'), '');
      try { return String(fs.lstatSync(probe).isSymbolicLink() && fs.existsSync(path.join(probe, 'bitx-e2e-marker'))); } finally { fs.unlinkSync(path.join(own, 'bitx-e2e-marker')); }
    },
    $roots: () => String(JSON.parse(fs.readFileSync(path.join(dir, 'workspace.jsonc'), 'utf8'))['teambit.workspace/workspace'].resolveEnvsFromRoots),
  };
  const tasks = JSON.parse(fs.readFileSync(path.join(__dirname, 'tasks.json'), 'utf8')).map((t) => ({ ...t, taskName: seen[t.taskName] ? seen[t.taskName]() : t.taskName }));
  const bitmap = JSON.parse(fs.readFileSync(path.join(dir, '.bitmap'), 'utf8'));
  const fails = fs.existsSync(path.join(__dirname, 'fails'));
  if (fs.existsSync(path.join(__dirname, 'slow'))) await new Promise((r) => setTimeout(r, 1000));
  // (another probe sharing this workspace would have replaced or removed it by now)
  const intact = () => {
    if (JSON.stringify(JSON.parse(fs.readFileSync(path.join(dir, '.bitmap'), 'utf8'))) !== JSON.stringify(bitmap)) throw new Error('the probe workspace changed under the probe');
  };
  return { get(name) {
    if (name === 'teambit.workspace/workspace') return {
      resolveComponentId: async (x) => {
        if (!String(x).includes('/')) throw new Error(`component ID "${x}" is invalid, please use the following format: [scope]/<name>`);
        return { toString: () => String(x), name: String(x).split('/').pop() };
      },
      get: async (id) => { intact(); return { id: id.name, state: { aspects: { entries: [] }, issues: { toObjectIncludeDataAsString: () => [{ type: 'NonLoadedEnv', dataAsString: 'no such env' }] } } }; },
    };
    if (name === 'teambit.pipelines/builder') return { getPlannedTasks: () => ({ get: () => tasks }) };
    return { getEnvId: (c) => (fails ? 'teambit.harmony/node' : bitmap[c.id].config['teambit.envs/envs'].env), getEnvFromComponent: () => null, calculateEnv: () => null };
  } };
};
"#;
    h.write("node_modules/@teambit/bit/package.json", r#"{ "name": "@teambit/bit", "version": "1.0.0" }"#);
    h.write("node_modules/@teambit/bit/dist/load-bit.js", load);
    let tasks: Vec<Value> = tasks.iter().map(|t| json!({ "taskId": format!("acme.envs/custom:{t}"), "taskName": t, "taskDescription": t })).collect();
    h.write("node_modules/@teambit/bit/dist/tasks.json", &Value::Array(tasks).to_string());
}

/// The env's cached answer (`~/.bitx/env-data`).
fn env_cache(h: &Helper) -> std::path::PathBuf {
    h.root.join("home/.bitx/env-data").join(format!("{}.v4.json", ENV.replace(['/', '@'], "_")))
}

/// For a probe case's assertion: the snap's output and the end of bitx's log (how the probe was started and ended).
fn probe_diag(h: &Helper, out: &str) -> String {
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    let lines: Vec<&str> = log.lines().collect();
    format!("snap output:\n{out}\nbitx.log (end):\n{}", lines[lines.len().saturating_sub(60)..].join("\n"))
}

fn planned(h: &Helper) -> Vec<String> {
    planned_of(h, "button")
}

fn planned_of(h: &Helper, name: &str) -> Vec<String> {
    let v = version_of(h, name);
    ext(&v, "teambit.pipelines/builder")["data"]["plannedTasks"].as_array().unwrap_or(&vec![]).iter().map(|t| t["taskName"].as_str().unwrap_or_default().to_string()).collect()
}

/// `button` in a second workspace, on [`ENV`] (the first workspace exported it).
fn on_custom_env() -> Helper {
    let h = Helper::with_remote(R);
    h.write("custom-env/index.js", "module.exports = {};\n");
    h.bit("add custom-env");
    h.bit("tag -m env");
    h.bit("export");
    let ws = h.another_workspace("ws2", R);
    ws.write("button/index.ts", "export const Button = () => 1;\n");
    ws.bit("add button");
    let text = ws.read(".bitmap");
    let at = text.find("{\n").unwrap();
    let mut bitmap: Value = serde_json::from_str(&text[at..]).unwrap();
    bitmap["button"]["config"] = json!({ ENV: {}, "teambit.envs/envs": { "env": format!("{R}/custom-env") } });
    ws.write(".bitmap", &format!("{}{}", &text[..at], serde_json::to_string_pretty(&bitmap).unwrap()));
    ws.keep(h);
    ws
}

/// The env unchanged since the parent, its answer not cached: it's asked, so the snap records what the env plans
/// now - as with a warm cache - not the parent's plan.
#[test]
fn a_cold_env_cache_still_records_the_envs_planned_tasks() {
    let h = on_custom_env();
    fake_bit_runtime(&h, &["Compile", "Lint"]);
    let out = h.bit("snap --skip-build -m first");
    assert_eq!(planned(&h), ["Compile", "Lint"], "{}", probe_diag(&h, &out));
    // a cold cache (a fresh CI machine), and the env plans another task now (one the parent's pipeline lacks)
    fs::remove_dir_all(h.root.join("home/.bitx/env-data")).unwrap();
    fake_bit_runtime(&h, &["Compile", "Lint", "JestTest"]);
    h.write("button/index.ts", "export const Button = () => 2;\n");
    // (the env isn't installed: a stand-in has no package to install)
    let out = h.bit("snap --skip-build -m second --ignore-issues NonLoadedEnv");
    assert_eq!(planned(&h), ["Compile", "Lint", "JestTest"], "{}", probe_diag(&h, &out));
    // a warm cache records the same (the env isn't asked again)
    fake_bit_runtime(&h, &["Other"]);
    h.write("button/index.ts", "export const Button = () => 3;\n");
    h.bit("snap --skip-build -m third --ignore-issues NonLoadedEnv");
    assert_eq!(planned(&h), ["Compile", "Lint", "JestTest"]);
}

/// An env the probe can't load: the snap says so and keeps the previous build plan (whether the env loads is
/// legacy's NonLoadedEnv issue, which status decides - the probe isn't the workspace), and the failure isn't cached:
/// the next snap asks again.
#[test]
fn an_env_the_probe_cant_load_is_reported_and_asked_again() {
    let h = on_custom_env();
    fake_bit_runtime(&h, &["Compile"]);
    h.write("node_modules/@teambit/bit/dist/fails", "");
    let out = h.bit("snap --skip-build -m first");
    assert!(out.contains(&format!("{ENV} couldn't be asked")), "{}", probe_diag(&h, &out));
    assert!(!env_cache(&h).exists(), "a failure isn't cached");
    // the env loads now: asked again (the snap undone and redone), its answer recorded and cached
    fs::remove_file(h.path("node_modules/@teambit/bit/dist/fails")).unwrap();
    h.bit("reset --all");
    let out = h.bit("snap --skip-build -m first");
    assert_eq!(planned(&h), ["Compile"], "{}", probe_diag(&h, &out));
    assert!(env_cache(&h).exists());
}

/// A failure an older bitx cached as the env's answer isn't one: the env is asked again.
#[test]
fn a_cached_failure_is_asked_again() {
    let h = on_custom_env();
    fake_bit_runtime(&h, &["Compile", "Lint"]);
    fs::create_dir_all(env_cache(&h).parent().unwrap()).unwrap();
    fs::write(env_cache(&h), r#"{"error":"request to https://api.v2.bit.cloud/graphql failed"}"#).unwrap();
    let out = h.bit("snap --skip-build -m first");
    assert_eq!(planned(&h), ["Compile", "Lint"], "{}", probe_diag(&h, &out));
    assert!(fs::read_to_string(env_cache(&h)).unwrap().contains("plannedTasks"));
}

/// Components on two versions of one env: both are asked at once, each probe in a workspace of its own (they shared
/// one before, and each replaced and removed the other's), and both answer.
#[test]
fn two_versions_of_an_env_are_probed_at_once_without_colliding() {
    let h = Helper::with_remote(R);
    h.write("custom-env/index.js", "module.exports = {};\n");
    h.bit("add custom-env");
    h.bit("tag -m env");
    h.write("custom-env/index.js", "module.exports = { v: 2 };\n");
    h.bit("tag -m env2");
    h.bit("export");
    let ws = h.another_workspace("ws2", R);
    for (name, ver) in [("button", "0.0.1"), ("card", "0.0.2")] {
        ws.write(&format!("{name}/index.ts"), "export const x = 1;\n");
        ws.bit(&format!("add {name}"));
        let text = ws.read(".bitmap");
        let at = text.find("{\n").unwrap();
        let mut bitmap: Value = serde_json::from_str(&text[at..]).unwrap();
        bitmap[name]["config"] = json!({ format!("{R}/custom-env@{ver}"): {}, "teambit.envs/envs": { "env": format!("{R}/custom-env") } });
        ws.write(".bitmap", &format!("{}{}", &text[..at], serde_json::to_string_pretty(&bitmap).unwrap()));
    }
    ws.keep(h);
    fake_bit_runtime(&ws, &["Compile", "Lint"]);
    ws.write("node_modules/@teambit/bit/dist/slow", "");
    let out = ws.bit("snap --skip-build -m first");
    assert!(!out.contains("couldn't be asked"), "{}", probe_diag(&ws, &out));
    for name in ["button", "card"] {
        let v = version_of(&ws, name);
        let planned: Vec<String> = ext(&v, "teambit.pipelines/builder")["data"]["plannedTasks"].as_array().into_iter().flatten().filter_map(|t| t["taskName"].as_str().map(String::from)).collect();
        assert_eq!(planned, ["Compile", "Lint"], "{name}: {}", probe_diag(&ws, &out));
    }
    // each probe removed its own workspace and lock: nothing left behind
    let left: Vec<String> = fs::read_dir(ws.root.join("home/.bitx/env-probes")).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()).unwrap_or_default();
    assert!(left.is_empty(), "left in env-probes: {left:?}");
}

/// A workspace with a component inside another's directory (`x` and `x/y`): the probe workspace has both (the
/// nested one through its parent's link) and the env answers; nothing is written into the workspace's directories.
#[test]
fn a_nested_component_directory_doesnt_break_the_probe() {
    let h = on_custom_env();
    h.write("x/index.ts", "export const x = 1;\n");
    h.bit("add x");
    // (`add` refuses a nested directory; a workspace an older Bit tracked can have one, as .bitmap records it)
    h.write("x/y/index.ts", "export const y = 1;\n");
    let text = h.read(".bitmap");
    let at = text.find("{\n").unwrap();
    let mut bitmap: Value = serde_json::from_str(&text[at..]).unwrap();
    bitmap["y"] = json!({ "name": "y", "scope": "", "version": "", "defaultScope": R, "mainFile": "index.ts", "rootDir": "x/y" });
    h.write(".bitmap", &format!("{}{}", &text[..at], serde_json::to_string_pretty(&bitmap).unwrap()));
    fake_bit_runtime(&h, &["Compile"]);
    let before: Vec<String> = walk(&h.path("x"));
    let out = h.bit("snap --skip-build -m first");
    assert!(!out.contains("couldn't be asked"), "{}", probe_diag(&h, &out));
    assert_eq!(planned(&h), ["Compile"], "{}", probe_diag(&h, &out));
    assert_eq!(walk(&h.path("x")), before, "the workspace's component directories are untouched");
}

/// Every file under `dir`, relative, sorted.
fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(e.path());
            } else {
                out.push(e.path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out
}

/// A new component whose env the single-env probe couldn't ask (on Windows it died removing its own working
/// directory) still records the plan the batch probe got: the builder entry is added, not left out.
#[test]
fn a_new_component_records_the_batch_probes_plan_when_the_single_probe_fails() {
    let h = on_custom_env();
    fake_bit_runtime(&h, &["Compile", "Lint"]);
    h.write("node_modules/@teambit/bit/dist/single-fails", "");
    let out = h.bit("snap --skip-build -m first");
    assert_eq!(planned(&h), ["Compile", "Lint"], "{}", probe_diag(&h, &out));
}

/// The probe loads the env as the workspace would, offline: the workspace's own scope objects (an empty scope fetches
/// the env from its remote) and the env from node_modules (Bit's root-components layout), not from capsules built
/// from its dists.
#[test]
fn the_env_probe_reads_the_workspaces_objects_and_node_modules() {
    let h = on_custom_env();
    fake_bit_runtime(&h, &["$objects", "$roots"]);
    let out = h.bit("snap --skip-build -m first");
    assert_eq!(planned(&h), ["true", "true"], "{}", probe_diag(&h, &out));
}

// ---- the env's answer stored on its Version ----

/// The env [`ENV`] as a real env component (an env file), tagged with the stand-in runtime planning `tasks`: its
/// Version stores its answer for the components on it. Returns the workspace (the env in it, installed).
fn tagged_env_component(tasks: &[&str]) -> Helper {
    let h = Helper::with_remote(R);
    h.write("custom-env/custom-env.bit-env.js", "module.exports = class CustomEnv { name = 'custom-env'; };\n");
    h.write("custom-env/index.js", "module.exports = require('./custom-env.bit-env');\n");
    h.bit("add custom-env");
    h.bit("envs set custom-env teambit.harmony/empty-env");
    h.bit("install");
    fake_bit_runtime(&h, tasks);
    let out = h.bit("tag --skip-build custom-env -m env");
    let v = version_of(&h, "custom-env");
    let stored = &ext(&v, "teambit.envs/envs")["data"]["bitxEnvData"];
    let names: Vec<&str> = stored["plannedTasks"].as_array().into_iter().flatten().filter_map(|t| t["taskName"].as_str()).collect();
    assert_eq!(names, tasks, "the env's Version stores its answer: {stored}\n{}", probe_diag(&h, &out));
    assert!(stored["build"].as_str().is_some_and(|b| !b.is_empty()) && stored["v"] == 1, "{stored}");
    h
}

/// A component on an env whose Version stores its answer, the cache empty (a fresh CI runner): the snap records the
/// stored plan without asking the env (the stand-in now plans something else); without the env's Version in the scope
/// (nothing stored to read), the env is asked as before.
#[test]
fn an_env_answer_stored_on_its_version_is_used_without_asking_the_env() {
    let h = tagged_env_component(&["Compile", "Lint"]);
    h.bit("export");
    let ws = h.another_workspace("ws2", R);
    ws.write("button/index.ts", "export const Button = () => 1;\n");
    ws.bit("add button");
    let text = ws.read(".bitmap");
    let at = text.find("{\n").unwrap();
    let mut bitmap: Value = serde_json::from_str(&text[at..]).unwrap();
    bitmap["button"]["config"] = json!({ ENV: {}, "teambit.envs/envs": { "env": format!("{R}/custom-env") } });
    ws.write(".bitmap", &format!("{}{}", &text[..at], serde_json::to_string_pretty(&bitmap).unwrap()));
    ws.keep(h);
    fake_bit_runtime(&ws, &["Asked"]);
    // the env's Version isn't in this scope: nothing stored to read, the env is asked (today's path)
    let out = ws.bit("snap --skip-build -m first --ignore-issues NonLoadedEnv");
    assert_eq!(planned(&ws), ["Asked"], "{}", probe_diag(&ws, &out));
    // with it, and the cache empty: the stored answer, the env not asked
    ws.bit(&format!("import {R}/custom-env --objects"));
    fs::remove_dir_all(ws.root.join("home/.bitx/env-data")).unwrap();
    fake_bit_runtime(&ws, &["Other"]);
    ws.write("button/index.ts", "export const Button = () => 2;\n");
    let out = ws.bit("snap --skip-build -m second --ignore-issues NonLoadedEnv");
    assert_eq!(planned(&ws), ["Compile", "Lint"], "{}", probe_diag(&ws, &out));
    assert!(!env_cache(&ws).exists(), "the env wasn't asked: {}", probe_diag(&ws, &out));
    let log = fs::read_to_string(ws.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    assert!(log.contains(&format!("env data: {ENV} read from the env's version")), "{}", probe_diag(&ws, &out));
}

/// A workspace env's stored answer serves the workspace's components while the env's build is the one it was stored
/// for; once the env's code changes, the env is asked again.
#[test]
fn a_workspace_envs_stored_answer_is_used_only_for_its_build() {
    let h = tagged_env_component(&["Compile", "Lint"]);
    h.write("card/index.ts", "export const card = 1;\n");
    h.bit("add card");
    h.bit(&format!("envs set card {R}/custom-env"));
    fs::remove_dir_all(h.root.join("home/.bitx/env-data")).unwrap();
    fake_bit_runtime(&h, &["Other"]);
    let out = h.bit("snap --skip-build card -m first --ignore-issues NonLoadedEnv");
    assert_eq!(planned_of(&h, "card"), ["Compile", "Lint"], "{}", probe_diag(&h, &out));
    // the env edited (another build): its stored answer isn't for it
    h.write("custom-env/custom-env.bit-env.js", "module.exports = class CustomEnv { name = 'custom-env'; v = 2; };\n");
    h.write("card/index.ts", "export const card = 2;\n");
    let out = h.bit("snap --skip-build card -m second --ignore-issues NonLoadedEnv");
    assert_eq!(planned_of(&h, "card"), ["Other"], "{}", probe_diag(&h, &out));
}

/// The install's background warm-up (`__warm-env-data`, run here in the foreground) asks the envs the workspace's
/// components were snapped with and caches their answers: the next snap asks nothing.
#[test]
fn the_warm_up_caches_the_envs_answers_for_the_next_snap() {
    let h = on_custom_env();
    fake_bit_runtime(&h, &["Compile"]);
    h.bit("snap --skip-build -m first");
    fs::remove_dir_all(h.root.join("home/.bitx/env-data")).unwrap();
    fake_bit_runtime(&h, &["Compile", "JestTest"]);
    h.bit("__warm-env-data");
    assert!(fs::read_to_string(env_cache(&h)).is_ok_and(|c| c.contains("JestTest")), "{}", probe_diag(&h, ""));
    // (the env would answer otherwise now: the snap reads the warm-up's answer)
    fake_bit_runtime(&h, &["Other"]);
    h.write("button/index.ts", "export const Button = () => 2;\n");
    let out = h.bit("snap --skip-build -m second --ignore-issues NonLoadedEnv");
    assert_eq!(planned(&h), ["Compile", "JestTest"], "{}", probe_diag(&h, &out));
}

// ---- bit-app application data ----

#[test]
fn a_bit_app_records_its_name_without_a_type() {
    let h = Helper::new();
    h.write("gateway/gateway.bit-app.ts", "export default { name: 'gateway' };\n");
    h.write("gateway/index.ts", "export {};\n");
    h.write("typed/typed.bit-app.ts", "export default { name: 'typed', applicationType: 'gateway-app' };\n");
    h.write("typed/index.ts", "export {};\n");
    h.bit("add gateway");
    h.bit("add typed");
    h.bit("snap -m first");
    assert_eq!(ext(&version_of(&h, "gateway"), "teambit.harmony/application")["data"], json!({ "appName": "gateway" }));
    assert_eq!(ext(&version_of(&h, "typed"), "teambit.harmony/application")["data"], json!({ "appName": "typed", "type": "gateway-app" }));
}

/// An app whose type only an installed aspect registers, an aspect legacy doesn't load (neither workspace.jsonc nor the
/// component configures it): legacy doesn't know the type, finds no app, and records no application data - nor does
/// bitx, though `app list` shows the app.
#[test]
fn an_app_type_legacy_does_not_load_is_not_recorded() {
    let h = Helper::new();
    installed_app_type_fixture(&h);
    assert_eq!(h.json("app list")[0]["name"], "portal", "app list shows the app");
    h.bit("snap -m first");
    assert_eq!(ext(&version_of(&h, "portal"), "teambit.harmony/application"), &Value::Null);
}

/// The same app with the aspect registering its type among the component's own aspects: legacy loads that aspect with
/// the component, knows the type and records the app.
#[test]
fn an_app_type_of_an_aspect_the_component_configures_is_recorded() {
    let h = Helper::new();
    installed_app_type_fixture(&h);
    h.bit("deps set portal @acme/edge.edge-host@1.0.0");
    edit_bitmap_config(&h, "portal", "acme.edge/edge-host@1.0.0", json!({}));
    h.bit("snap -m first");
    assert_eq!(ext(&version_of(&h, "portal"), "teambit.harmony/application")["data"], json!({ "appName": "portal", "type": "edge-host" }));
}

/// A react-native-style env family in node_modules: `@acme/rn.rn-app-type` (an app type named `rn-app` unless its options
/// name it), the base env `@acme/rn.rn-env` (component `acme.rn/rn-env`) whose `apps()` lists that app type, and
/// `@acme/envs.my-rn` (component `acme.envs/my-rn`) extending the base env without its own `apps()`. Plus a workspace
/// component `mobile` with an app file `mobile.rn-app.js`: a type only its env registers.
fn rn_env_family(h: &Helper) {
    let pkg = |name: &str, scope: &str, comp: &str| json!({ "name": name, "version": "1.0.0", "main": "dist/index.js", "componentId": { "scope": scope, "name": comp, "version": "1.0.0" } }).to_string();
    h.write("node_modules/@acme/rn.rn-app-type/package.json", &pkg("@acme/rn.rn-app-type", "acme.rn", "rn-app-type"));
    h.write(
        "node_modules/@acme/rn.rn-app-type/dist/rn.app-type.js",
        "\"use strict\";\nclass RnAppType {\n  constructor(name) {\n    this.name = name;\n  }\n  static from(appTypeOptions = {}) {\n    return (context) => {\n      const name = appTypeOptions.name || 'rn-app';\n      return new RnAppType(name);\n    };\n  }\n}\nexports.RnAppType = RnAppType;\n",
    );
    h.write("node_modules/@acme/rn.rn-env/package.json", &pkg("@acme/rn.rn-env", "acme.rn", "rn-env"));
    h.write(
        "node_modules/@acme/rn.rn-env/dist/rn-env.bit-env.js",
        "\"use strict\";\nfunction _rnAppType() {\n  const data = require(\"@acme/rn.rn-app-type\");\n  _rnAppType = function () { return data; };\n  return data;\n}\nclass RnEnv {\n  apps() {\n    return _application().AppTypeList.from([_rnAppType().RnAppType.from()]);\n  }\n}\nexports.RnEnv = RnEnv;\n",
    );
    h.write("node_modules/@acme/envs.my-rn/package.json", &pkg("@acme/envs.my-rn", "acme.envs", "my-rn"));
    h.write(
        "node_modules/@acme/envs.my-rn/dist/my-rn.bit-env.js",
        "\"use strict\";\nfunction _rnEnv() {\n  const data = require(\"@acme/rn.rn-env\");\n  _rnEnv = function () { return data; };\n  return data;\n}\n// (no apps() of its own: the base env's)\nclass MyRn extends _rnEnv().RnEnv {\n  name = 'my-rn';\n}\nexports.MyRn = MyRn;\n",
    );
    h.write("mobile/mobile.rn-app.js", "module.exports = { name: 'mobile' };\n");
    h.write("mobile/index.js", "module.exports = require('./mobile.rn-app.js');\n");
    h.bit("add mobile");
}

/// The application data `mobile` (rn_env_family) gets on its first snap with `env` (an env id, or none).
fn rn_app_data(env: Option<&str>) -> Value {
    let h = Helper::new();
    rn_env_family(&h);
    if let Some(env) = env {
        edit_bitmap_config(&h, "mobile", &format!("{env}@1.0.0"), json!({}));
    }
    assert_eq!(h.json("app list")[0]["name"], "mobile", "app list shows the app");
    h.bit("snap -m first");
    ext(&version_of(&h, "mobile"), "teambit.harmony/application")["data"].clone()
}

/// An app type only an env's `apps()` registers (a `*-app` file suffix, as react-native's): recorded when the
/// component's env is that env, or one extending it without its own `apps()` (legacy runs the inherited one); not
/// recorded with no such env, as legacy never registers the type.
#[test]
fn an_app_type_an_env_registers_is_recorded_with_that_env_or_one_extending_it() {
    let recorded = json!({ "appName": "mobile", "type": "rn-app" });
    assert_eq!(rn_app_data(Some("acme.rn/rn-env")), recorded, "the base env");
    assert_eq!(rn_app_data(Some("acme.envs/my-rn")), recorded, "an env extending it");
    assert_eq!(rn_app_data(None), Value::Null, "no env registering the type");
}

/// `.bitmap`'s config for `name`: `aspect` set to `config`.
fn edit_bitmap_config(h: &Helper, name: &str, aspect: &str, config: Value) {
    let text = h.read(".bitmap");
    let start = text.find("{\n").unwrap();
    let mut bitmap: Value = serde_json::from_str(&text[start..]).unwrap();
    bitmap[name]["config"][aspect] = config;
    h.write(".bitmap", &format!("{}{}\n", &text[..start], serde_json::to_string_pretty(&bitmap).unwrap()));
}

// ---- offline snap ----

/// `ws` uses the exported component `R/custom-env` as an extension (a dependency it doesn't have in the workspace),
/// snapped once online (its parent version's graph has that dependency); then modified.
fn with_an_external_dependency() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write("custom-env/index.js", "module.exports = {};\n");
    h.bit("add custom-env");
    h.bit("tag -m env");
    h.bit("export");
    let ws = h.another_workspace("ws2", R);
    ws.write("comp1/index.js", "module.exports = 1;\n");
    ws.bit("add comp1");
    let text = ws.read(".bitmap");
    let at = text.find("{\n").unwrap();
    let mut bitmap: Value = serde_json::from_str(&text[at..]).unwrap();
    bitmap["comp1"]["config"] = json!({ format!("{R}/custom-env@0.0.1"): {} });
    ws.write(".bitmap", &format!("{}{}", &text[..at], serde_json::to_string_pretty(&bitmap).unwrap()));
    ws.bit("snap -m first");
    assert!(!version_of(&ws, "comp1")["flattenedDependencies"].as_array().unwrap().is_empty());
    ws.write("comp1/index.js", "module.exports = 2;\n");
    (h, ws)
}

/// The dependency's Version gone from the local scope (when it has one) and from bitx's cache of fetched versions.
fn forget_dependency(ws: &Helper) {
    let r = ws.run(&format!("cat-component {R}/custom-env"));
    if r.ok {
        let model: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
        if let Some(hash) = model["versions"]["0.0.1"].as_str() {
            let _ = fs::remove_file(ws.path(&format!(".bit/objects/{}/{}", &hash[..2], &hash[2..])));
        }
    }
    let _ = fs::remove_dir_all(ws.root.join("home/.bitx/cache/dep-versions"));
}

/// The flattened dependencies, and the flattened edges with the component's own version left out.
fn flattened(ws: &Helper) -> (Value, Vec<String>) {
    let v = version_of(ws, "comp1");
    let mut edges: Vec<String> = match v["flattenedEdgesRef"].as_str() {
        Some(r) => plain(ws, &format!("cat-object {r}")).as_array().cloned().unwrap_or_default(),
        None => v["flattenedEdges"].as_array().cloned().unwrap_or_default(),
    }
    .iter()
    .map(|e| {
        let id = |x: &Value| if x.is_string() { x.as_str().unwrap().to_string() } else { format!("{}/{}", x["scope"].as_str().unwrap_or(""), x["name"].as_str().unwrap_or("")) };
        match e {
            Value::Array(a) => format!("{} {}", id(&a[1]), a.get(2).and_then(|t| t.as_str()).unwrap_or("")),
            o => format!("{} {}", id(&o["target"]), o["type"].as_str().unwrap_or("")),
        }
    })
    .collect();
    edges.sort();
    (v["flattenedDependencies"].clone(), edges)
}

#[test]
fn an_offline_snap_takes_missing_dependencies_from_the_parent_graph() {
    let (_h, ws) = with_an_external_dependency();
    // the same snap online first (the workspace restored after it)
    let before = ws.root.join("ws2-before");
    copy_dir(&ws.ws, &before);
    ws.bit("snap -m second");
    let online = flattened(&ws);
    fs::remove_dir_all(&ws.ws).unwrap();
    copy_dir(&before, &ws.ws);
    // offline: the remote unreachable (gone from scope.json), the dependency's version missing locally
    forget_dependency(&ws);
    let p = ws.path(".bit/scope.json");
    let mut scope: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    scope["remotes"] = json!({});
    fs::write(&p, scope.to_string()).unwrap();
    let r = ws.run_with("snap -m second", &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    assert_eq!(flattened(&ws), online);
}

/// Offline or firewalled, bit.cloud's lookup host refuses the connection: the snap tries it once - not three times
/// per scope with waits in between, again for the dependents' scopes - and makes the same versions as before.
#[test]
fn a_refused_lookup_host_is_tried_once_and_the_snap_goes_on() {
    let (_h, ws) = with_an_external_dependency();
    let before = ws.root.join("ws2-before");
    copy_dir(&ws.ws, &before);
    ws.bit("snap -m second");
    let online = flattened(&ws);
    fs::remove_dir_all(&ws.ws).unwrap();
    copy_dir(&before, &ws.ws);
    // the remote known only through bit.cloud's lookup, which a closed port stands for (connection refused)
    forget_dependency(&ws);
    let p = ws.path(".bit/scope.json");
    let mut scope: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    scope["remotes"] = json!({});
    fs::write(&p, scope.to_string()).unwrap();
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let lookup = format!("127.0.0.1:{}", closed.local_addr().unwrap().port());
    drop(closed);
    ws.bit(&format!("config set symphony_url http://{lookup}"));
    let log = ws.root.join("home/.bitx/logs/bitx.log");
    let _ = fs::remove_file(&log);
    let t = std::time::Instant::now();
    let r = ws.run_with("snap -m second", &[("BITX_BIT_CLOUD", "off")]);
    let took = t.elapsed();
    assert!(r.ok, "{}", r.out);
    assert_eq!(flattened(&ws), online);
    let text = fs::read_to_string(&log).unwrap_or_default();
    // (each request's own line, not the command's closing summary of them)
    let tries = text.lines().filter(|l| l.contains(&format!("http: POST {lookup}/graphql failed"))).count();
    assert_eq!(tries, 1, "the lookup host was tried {tries} times ({took:?}):\n{text}");
}

#[test]
fn a_failed_fetch_takes_missing_dependencies_from_the_parent_graph() {
    let (h, ws) = with_an_external_dependency();
    forget_dependency(&ws);
    // the remote's directory gone: its fetch fails
    fs::remove_dir_all(h.root.join(R)).unwrap();
    let r = ws.run_with("snap -m second", &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    assert!(!flattened(&ws).0.as_array().unwrap().is_empty());
}

// ---- the complete dependencies graph ----

const DEP: &str = "@dg/dep";
const OWN: &str = "@dg/own";

fn graph_of(h: &Helper, name: &str) -> Value {
    let v = version_of(h, name);
    let r = v["dependenciesGraphRef"].as_str().unwrap_or_else(|| panic!("{name} has no dependenciesGraphRef: {v}")).to_string();
    plain(h, &format!("cat-object {r}"))
}

/// comp-a (its own package @dg/own) depends on the workspace component comp-b, which depends on @dg/dep@^1.0.0
/// (1.0.0 installed); both tagged and exported. Then @dg/dep@1.1.0 is published.
fn tagged_with_component_dependencies() -> Helper {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&["@dg", "@types"]);
    for (name, version) in [(DEP, "1.0.0"), (OWN, "1.0.0"), ("@types/jest", "26.0.20"), ("@types/node", "22.10.5")] {
        reg.publish(&h, &Package::new(name, version));
    }
    h.write("comp-b/index.js", &format!("module.exports = require('{DEP}');\n"));
    h.write("comp-a/index.js", &format!("require('{OWN}');\nmodule.exports = require('@{R}/comp-b');\n"));
    h.bit("add comp-b");
    h.bit("add comp-a");
    h.bit(&format!("install {DEP}@^1.0.0 {OWN}@1.0.0 @types/jest@26.0.20 @types/node@22.10.5"));
    h.bit("tag -m first");
    h.bit("export");
    reg.publish(&h, &Package::new(DEP, "1.1.0"));
    h.keep(reg);
    h
}

#[test]
fn a_component_with_component_dependencies_records_its_complete_graph() {
    let h = tagged_with_component_dependencies();
    let g = graph_of(&h, "comp-a");
    let packages = g["packages"].as_object().unwrap();
    // the component dependency: injected at its version, with its package tree
    let b = packages.iter().find(|(k, _)| k.starts_with(&format!("@{R}/comp-b@0.0.1"))).unwrap_or_else(|| panic!("no comp-b: {g}"));
    assert_eq!(b.1["component"], json!({ "name": "comp-b", "scope": R }), "{g}");
    assert!(packages.contains_key(&format!("{DEP}@1.0.0")), "comp-b's tree is missing: {g}");
    assert!(packages.contains_key(&format!("{OWN}@1.0.0")), "{g}");
    // the root edge: its own package and comp-b (`*`) as runtime dependencies
    let root = g["edges"].as_array().unwrap().iter().find(|e| e["id"] == ".").unwrap();
    let names: Vec<(&str, &str, &str)> = root["neighbours"].as_array().unwrap().iter().map(|n| (n["name"].as_str().unwrap(), n["specifier"].as_str().unwrap(), n["lifecycle"].as_str().unwrap())).collect();
    assert!(names.contains(&(OWN, "1.0.0", "runtime")), "{names:?}");
    assert!(names.contains(&(&*format!("@{R}/comp-b"), "*", "runtime")), "{names:?}");
    // comp-b's edge reaches its package; the component itself isn't in its own graph
    let b_edge = g["edges"].as_array().unwrap().iter().find(|e| e["id"].as_str().is_some_and(|i| i.starts_with(&format!("@{R}/comp-b@")))).unwrap_or_else(|| panic!("{g}"));
    assert!(b_edge["neighbours"].as_array().unwrap().iter().any(|n| n["id"] == format!("{DEP}@1.0.0")), "{b_edge}");
    assert!(!packages.keys().any(|k| k.starts_with(&format!("@{R}/comp-a@"))), "{g}");
    assert_eq!(packages[&format!("{DEP}@1.0.0")]["resolution"]["integrity"].as_str().map(|i| i.starts_with("sha")), Some(true), "{g}");
    // comp-b's own graph, as before
    assert!(graph_of(&h, "comp-b")["packages"].as_object().unwrap().contains_key(&format!("{DEP}@1.0.0")));
}

#[test]
fn a_fresh_import_installs_from_the_graph() {
    let h = tagged_with_component_dependencies();
    let ws = h.another_workspace("ws2", R);
    ws.bit(&format!("import {R}/comp-a {R}/comp-b"));
    ws.bit("install");
    // @dg/dep@^1.0.0 now resolves to 1.1.0: the graph keeps 1.0.0
    let pj: Value = serde_json::from_str(&ws.read(&format!("node_modules/{DEP}/package.json"))).unwrap();
    assert_eq!(pj["version"], "1.0.0", "installed {DEP}@{}", pj["version"]);
}

// ---- sign installs from the complete graphs ----

/// `bitx <line>` in `dir` as the case's user: (succeeded, output).
fn bitx_in(h: &Helper, dir: &Path, line: &str) -> (bool, String) {
    let out = std::process::Command::new(bin())
        .current_dir(dir)
        .args(line.split_whitespace())
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env("CI", "1")
        .env("BITX_DEPS_GRAPH", "1")
        .env_remove("BITX_DEBUG")
        .output()
        .unwrap();
    (out.status.success(), strip_ansi(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
}

/// A fresh bare scope (what Ripple signs in) connected to the remote.
fn signer(h: &Helper, name: &str) -> std::path::PathBuf {
    let dir = h.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let (ok, out) = bitx_in(h, &dir, &format!("init --bare {name}"));
    assert!(ok, "{out}");
    let p = dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", h.root.join(R).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    dir
}

/// comp-a → comp-b → @dg/dep@^1.0.0 (1.0.0), snapped without a build (each with its complete graph) and exported;
/// then @dg/dep@1.1.0 published. The registry (to stop it), and the snaps' `id@hash`.
fn snapped_for_sign() -> (Helper, NpmRegistry, Vec<String>) {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&["@dg", "@types"]);
    for (name, version) in [(DEP, "1.0.0"), (OWN, "1.0.0"), ("@types/jest", "26.0.20"), ("@types/node", "22.10.5")] {
        reg.publish(&h, &Package::new(name, version));
    }
    h.write("comp-b/index.js", &format!("module.exports = require('{DEP}');\n"));
    h.write("comp-a/index.js", &format!("require('{OWN}');\nmodule.exports = require('@{R}/comp-b');\n"));
    h.bit("add comp-b");
    h.bit("add comp-a");
    h.bit(&format!("install {DEP}@^1.0.0 {OWN}@1.0.0 @types/jest@26.0.20 @types/node@22.10.5"));
    h.bit("snap --skip-build -m first");
    h.bit("export");
    reg.publish(&h, &Package::new(DEP, "1.1.0"));
    let ids = ["comp-a", "comp-b"]
        .iter()
        .map(|c| {
            assert!(version_of(&h, c)["dependenciesGraphRef"].is_string(), "{c} has no graph");
            let comp = plain(&h, &format!("cat-component {R}/{c}"));
            format!("{R}/{c}@{}", comp["head"].as_str().unwrap())
        })
        .collect();
    (h, reg, ids)
}

/// The versions of `name` the sign's kept build workspace installed (its `.pnpm` directories).
fn installed_versions(scope: &Path, name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for ws in fs::read_dir(scope.join("tmp")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("sign-")) {
        for d in fs::read_dir(ws.path().join("node_modules/.pnpm")).into_iter().flatten().flatten() {
            let n = d.file_name().to_string_lossy().to_string();
            if let Some(rest) = n.strip_prefix(&format!("{}@", name.replace('/', "+"))) {
                out.push(rest.split('_').next().unwrap_or(rest).to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The graph's versions, not the newer one the ranges now allow.
#[test]
fn sign_installs_the_graphs_versions() {
    let (h, reg, ids) = snapped_for_sign();
    let scope = signer(&h, "signer");
    let (ok, out) = bitx_in(&h, &scope, &format!("sign {} --partial --always-succeed --keep-workspace", ids.join(" ")));
    assert!(ok, "{out}");
    assert_eq!(installed_versions(&scope, DEP), ["1.0.0"], "{out}");
    drop(reg);
}

/// With graphs, nothing is resolved: a sign succeeds with the registry down once the store has the tarballs.
#[test]
fn sign_from_graphs_needs_no_registry_with_a_warm_store() {
    let (h, reg, ids) = snapped_for_sign();
    let warm = signer(&h, "warm");
    let (ok, out) = bitx_in(&h, &warm, &format!("sign {} --partial --always-succeed", ids.join(" ")));
    assert!(ok, "{out}");
    drop(reg);
    let offline = signer(&h, "offline");
    let (ok, out) = bitx_in(&h, &offline, &format!("sign {} --partial --always-succeed --keep-workspace", ids.join(" ")));
    assert!(ok && !out.contains("failed to fetch"), "{out}");
    assert_eq!(installed_versions(&offline, DEP), ["1.0.0"], "{out}");
}

/// A version without a graph still signs: its ranges resolved, as before.
#[test]
fn a_version_without_a_graph_still_signs() {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&["@dg", "@types"]);
    reg.publish(&h, &Package::new(DEP, "1.0.0"));
    h.write("comp-b/index.js", &format!("module.exports = require('{DEP}');\n"));
    h.bit("add comp-b");
    // (not installed: nothing to record a graph from)
    h.bit("snap --skip-build --ignore-issues * -m first");
    assert!(version_of(&h, "comp-b")["dependenciesGraphRef"].is_null());
    h.bit("export");
    let comp = plain(&h, &format!("cat-component {R}/comp-b"));
    let id = format!("{R}/comp-b@{}", comp["head"].as_str().unwrap());
    reg.publish(&h, &Package::new(DEP, "1.1.0"));
    let scope = signer(&h, "signer");
    let (ok, out) = bitx_in(&h, &scope, &format!("sign {id} --partial --always-succeed --keep-workspace"));
    assert!(ok, "{out}");
    assert_eq!(installed_versions(&scope, DEP), ["1.1.0"], "{out}");
    drop(reg);
}

/// `bitx sign --lane` (Ripple signs a change request's lane snaps): the lane fetched from its scope, its snaps built,
/// the build recorded on those lane Versions and pushed back to the lane's scope; a second sign records its build again.
#[test]
fn sign_lane_snaps() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = 2;\n");
    h.bit("snap --skip-build -m on-lane");
    h.bit("export");
    let lane = h.json("lane show dev");
    let head = lane.to_string();
    let hash = head.split('"').find(|s| s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())).unwrap_or_else(|| panic!("no lane head: {lane}")).to_string();
    let id = format!("{R}/comp1@{hash}");
    let scope = signer(&h, "signer");
    for round in 0..2 {
        let (ok, out) = bitx_in(&h, &scope, &format!("sign {id} --lane {R}/dev --partial --always-succeed --push"));
        assert!(ok, "round {round}: {out}");
        // on the lane's scope: the build data and status, and the sign's log entry
        let remote = h.root.join(R);
        let (ok, out) = bitx_in(&h, &remote, &format!("cat-object {hash}"));
        assert!(ok, "{out}");
        let v: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
        assert_eq!(v["buildStatus"], "failed", "round {round}: {v}");
        let builder = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.pipelines/builder").unwrap();
        assert!(builder["data"]["pipeline"].as_array().is_some_and(|p| !p.is_empty()), "round {round}: {builder}");
        let log: Vec<&str> = v["modified"].as_array().unwrap().iter().filter_map(|m| m["message"].as_str()).collect();
        // each sign adds its entry to the Version as the lane's scope has it (the signer imports the remote's newer copy
        // first, as legacy's mergeVersionObject does), so the second sign leaves two
        assert_eq!(log.iter().filter(|m| **m == "sign. buildStatus: failed").count(), round + 1, "round {round}: {log:?}");
    }
}

/// A plain snap records no dependency graph (BITX_DEPS_GRAPH=1 asks for one): Ripple resolves the versions itself.
#[test]
fn a_snap_records_no_graph_unless_asked() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    let r = h.run_with("snap --skip-build -m first", &[("BITX_DEPS_GRAPH", "")]);
    assert!(r.ok, "{}", r.out);
    assert!(version_of(&h, "comp1").get("dependenciesGraphRef").is_none(), "{}", version_of(&h, "comp1"));
}

// ---- a parent Version an older Bit made ----

/// The local scope's objects directory.
fn objects_dir(h: &Helper) -> std::path::PathBuf {
    [h.ws.join(".bit"), h.ws.join(".git").join("bit")].into_iter().map(|p| p.join("objects")).find(|p| p.is_dir()).expect("local scope objects")
}

/// Rewrite the Version `.bitmap` points `name` at (in place, under its hash) with `edit`.
fn edit_current_version(h: &Helper, name: &str, edit: impl FnOnce(&mut Value)) {
    use std::io::{Read, Write};
    let comp = plain(h, &format!("cat-component {name}"));
    let text = h.read(".bitmap");
    let bitmap: Value = serde_json::from_str(&text[text.find("{\n").unwrap()..]).unwrap();
    let v = bitmap[name]["version"].as_str().unwrap().to_string();
    let hash = comp["versions"][&v].as_str().map(String::from).unwrap_or(v);
    let path = objects_dir(h).join(&hash[..2]).join(&hash[2..]);
    let mut plain_bytes = Vec::new();
    flate2::read::ZlibDecoder::new(fs::File::open(&path).unwrap()).read_to_end(&mut plain_bytes).unwrap();
    let nul = plain_bytes.iter().position(|b| *b == 0).unwrap();
    let header = String::from_utf8(plain_bytes[..nul].to_vec()).unwrap();
    let mut value: Value = serde_json::from_slice(&plain_bytes[nul + 1..]).unwrap();
    edit(&mut value);
    let body = serde_json::to_string(&value).unwrap();
    let kind = header.split(' ').next().unwrap();
    let mut out = format!("{kind} {hash} {}\0", body.encode_utf16().count()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&out).unwrap();
    fs::write(&path, enc.finish().unwrap()).unwrap();
}

/// comp1 snapped, its Version then made to look like an older Bit's (schema "1.0.0": no schema aspect, the preview
/// data without onlyOverview/useNameParam).
fn older_bit_parent() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    let r = h.run("snap --skip-build -m first");
    assert!(r.ok, "{}", r.out);
    edit_current_version(&h, "comp1", |v| {
        v["schema"] = "1.0.0".into();
        let exts = v["extensions"].as_array_mut().unwrap();
        exts.retain(|e| e["name"] != "teambit.semantics/schema");
        let preview = exts.iter_mut().find(|e| e["name"] == "teambit.preview/preview").expect("preview aspect");
        let data = preview["data"].as_object_mut().unwrap();
        data.shift_remove("onlyOverview");
        data.shift_remove("useNameParam");
    });
    let parent = version_of(&h, "comp1");
    assert_eq!(parent["schema"], "1.0.0");
    assert!(ext(&parent, "teambit.semantics/schema").is_null(), "{parent}");
    h
}

/// legacy's VersionMaker writes every version with the current schema and the env's aspect data as it's recomputed on
/// load: the schema aspect (appended after the stored aspects) and the env's full preview settings.
fn assert_current_schema_and_env_data(v: &Value) {
    assert_eq!(v["schema"], "2.0.0", "{v}");
    let exts = v["extensions"].as_array().unwrap();
    let last = exts.last().unwrap();
    assert_eq!(last["name"], "teambit.semantics/schema", "{v}");
    assert_eq!(last["data"], serde_json::json!({ "disabled": false }), "{v}");
    let keys: Vec<&String> = ext(v, "teambit.preview/preview")["data"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["doesScaling", "onlyOverview", "useNameParam", "strategyName", "splitComponentBundle"], "{v}");
}

#[test]
fn a_snap_over_an_older_bits_version_records_the_current_schema_and_env_data() {
    let h = older_bit_parent();
    let r = h.run("snap --unmodified --skip-build -m second");
    assert!(r.ok, "{}", r.out);
    assert_current_schema_and_env_data(&version_of(&h, "comp1"));
}

#[test]
fn a_tag_over_an_older_bits_version_records_the_current_schema_and_env_data() {
    let h = older_bit_parent();
    let r = h.run("tag --unmodified --skip-build -m second");
    assert!(r.ok, "{}", r.out);
    assert_current_schema_and_env_data(&version_of(&h, "comp1"));
}
