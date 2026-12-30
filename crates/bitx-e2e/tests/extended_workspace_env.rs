//! A workspace env extending another workspace env (`ChildEnv extends BaseEnv`, both new), and a component on it:
//! the preview settings legacy records on every component (PreviewMain.calcPreviewData) come from the env's answer -
//! the batch probe's, which loads a workspace env from its link - on the component's snap and on the envs' own, and
//! the UI's `preview` serves them (the composition iframe gets `name=` only with `useNameParam`).
//!
//! The expected Versions are legacy 2.2.164's (and 2.3.34's, the same) for this workspace: `bit init`, the three
//! components added, `bit env set` as below, `bit install`, `bit snap`. Legacy's loaded aspect list (`bit aspect get`)
//! also lists `teambit.harmony/application` and `teambit.workspace/workspace-root` with empty data - placeholders its
//! load slot adds for aspects that compute nothing here, which the snap doesn't record (no app, no root component).

use crate::common;

use common::*;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A plain env class with a preview whose config is a component bundle, split.
const BASE_ENV: &str = "export class BaseEnv {
  name = 'base-env';
  icon = 'https://static.bit.dev/extensions-icons/default.svg';
  preview() {
    return () => ({
      getHostDependencies: () => [],
      getMounter: () => '',
      getDocsTemplate: () => '',
      getPreviewConfig: () => ({ strategyName: 'component', splitComponentBundle: true }),
    });
  }
}
export default new BaseEnv();
";

/// The env the component is on: everything from the base env, imported through its package.
const CHILD_ENV: &str = "import { BaseEnv } from '@my-scope/base-env';
export class ChildEnv extends BaseEnv {
  name = 'child-env';
}
export default new ChildEnv();
";

fn extended_env_workspace() -> Helper {
    let h = Helper::new();
    h.write("base-env/base-env.bit-env.ts", BASE_ENV);
    h.write("base-env/index.ts", "export { BaseEnv } from './base-env.bit-env';\n");
    h.write("child-env/child-env.bit-env.ts", CHILD_ENV);
    h.write("child-env/index.ts", "export { ChildEnv } from './child-env.bit-env';\n");
    h.write("widget/index.ts", "export const widget = () => 'widget';\n");
    h.write("widget/widget.composition.tsx", "import { widget } from './index';\nexport const Basic = () => widget();\n");
    h.bit("add base-env child-env widget");
    h.bit("env set base-env teambit.envs/env");
    h.bit("env set child-env teambit.envs/env");
    h.bit("env set widget my-scope/child-env");
    h.bit("install");
    h
}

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

fn names(v: &Value) -> Vec<String> {
    v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().map(String::from).unwrap_or_else(|| format!("{}/{}", e["extensionId"]["scope"].as_str().unwrap_or(""), e["extensionId"]["name"].as_str().unwrap_or(""))))
        .collect()
}

fn data<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == name).map(|e| &e["data"]).unwrap_or(&Value::Null)
}

#[test]
fn a_component_on_an_env_extending_a_workspace_env_records_legacys_preview_data() {
    let h = extended_env_workspace();
    h.bit("snap -m first --ignore-issues *");

    // legacy: the component's 10 extensions, the preview settings the env's preview config makes
    let widget = version_of(&h, "widget");
    assert_eq!(
        names(&widget),
        [
            "my-scope/child-env",
            "teambit.envs/envs",
            "teambit.dependencies/dependency-resolver",
            "teambit.component/dev-files",
            "teambit.semantics/schema",
            "teambit.pkg/pkg",
            "teambit.preview/preview",
            "teambit.compositions/compositions",
            "teambit.docs/docs",
            "teambit.pipelines/builder",
        ],
        "{widget:#}"
    );
    assert_eq!(
        data(&widget, "teambit.preview/preview"),
        &json!({ "doesScaling": true, "onlyOverview": true, "useNameParam": true, "strategyName": "component", "splitComponentBundle": true })
    );

    // legacy: each env's own preview data, with what it supports as an env (calculateDataForEnvComponent)
    for env in ["child-env", "base-env"] {
        let v = version_of(&h, env);
        assert!(names(&v).contains(&"teambit.preview/preview".to_string()), "{env}: {v:#}");
        assert_eq!(
            data(&v, "teambit.preview/preview"),
            &json!({
                "doesScaling": true, "onlyOverview": true, "useNameParam": true, "strategyName": "component", "splitComponentBundle": false,
                "isScaling": true, "supportsOnlyOverview": true, "supportsUseNameParam": true,
            }),
            "{env}"
        );
        // legacy describes a new env as loaded before the snap: with no version, by its bare id
        assert_eq!(data(&v, "teambit.envs/envs")["self"]["services"]["env"]["id"], json!(format!("my-scope/{env}")), "{env}");
    }
}

/// The Version `.bitmap` points `name` at, before a change: `name@<that version>`.
fn bitmap_version(h: &Helper, name: &str) -> String {
    let text = h.read(".bitmap");
    let bitmap: Value = serde_json::from_str(&text[text.find("{\n").unwrap()..]).unwrap();
    bitmap[name]["version"].as_str().unwrap().to_string()
}

/// A snapped env is described at the version it was loaded at (its .bitmap version before the snap), as legacy does.
#[test]
fn a_snapped_env_is_described_at_the_version_it_was_loaded_at() {
    let h = extended_env_workspace();
    h.bit("snap -m first --ignore-issues *");
    let before = bitmap_version(&h, "child-env");
    h.write("child-env/child-env.bit-env.ts", &CHILD_ENV.replace("name = 'child-env';", "name = 'child-env';\n  description = 'changed';"));
    h.bit("compile");
    h.bit("snap -m second --ignore-issues child-env");
    let v = version_of(&h, "child-env");
    assert_eq!(data(&v, "teambit.envs/envs")["self"]["services"]["env"]["id"], json!(format!("my-scope/child-env@{before}")), "{v:#}");
}

/// The env's answer is kept per build of the env - the env class and the envs it extends, not only its entry file
/// (which re-exports the class), nor its version (a new env stays `0.0.1-new` until snapped): a parent env's preview
/// config edited after the env was asked reaches the snap. Legacy (it loads the env as it is) records
/// `splitComponentBundle: false`.
#[test]
fn a_parent_envs_edit_reaches_the_snap_of_a_component_on_the_child_env() {
    let h = extended_env_workspace();
    // the env asked before the edit (show computes the new component's Version)
    h.bit("show widget");
    h.write("base-env/base-env.bit-env.ts", &BASE_ENV.replace("splitComponentBundle: true", "splitComponentBundle: false"));
    h.bit("compile");
    h.bit("snap -m first --ignore-issues *");
    let widget = version_of(&h, "widget");
    assert_eq!(
        data(&widget, "teambit.preview/preview"),
        &json!({ "doesScaling": true, "onlyOverview": true, "useNameParam": true, "strategyName": "component", "splitComponentBundle": false }),
        "{widget:#}"
    );
}

/// Components on one new env snapped together (their Versions are built in parallel) ask the env once: one Bit runtime
/// probe for it, the others wait for its answer.
#[test]
fn components_on_one_new_env_ask_it_once() {
    let h = extended_env_workspace();
    for name in ["gadget", "gizmo", "doohickey"] {
        h.write(&format!("{name}/index.ts"), &format!("export const {name} = () => '{name}';\n"));
        h.bit(&format!("add {name}"));
        h.bit(&format!("env set {name} my-scope/child-env"));
    }
    h.bit("snap -m first --ignore-issues *");
    let log = std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    // (each probe ends answering, or stopped: parallel probes of one env got in each other's way, answering nothing)
    let probes = log.lines().filter(|l| l.contains("my-scope/child-env@") && (l.contains(" answered at ") || l.contains("stopped the probe"))).count();
    assert_eq!(probes, 1, "{log}");
}

/// A sibling on the same env version recorded the env's data as its build was then: after the env's code changes (a
/// workspace env keeps its version until snapped), a new component on it gets the env's answer for the current build,
/// as legacy loads the env as it is - in the UI before a snap, and in the snap. Legacy's values for `gadget` after the
/// base env's preview config moved to the env strategy and it added package.json props: `sideEffects: false`, and the
/// preview data below (the UI: `includesEnvTemplate` for the env strategy).
#[test]
fn a_new_component_gets_the_envs_current_data_not_a_siblings() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = extended_env_workspace();
    h.bit("snap -m first --ignore-issues *");
    let edited = BASE_ENV
        .replace("strategyName: 'component'", "strategyName: 'env'")
        .replace("  preview() {", "  package() {\n    return () => ({ packageJsonProps: { sideEffects: false } });\n  }\n  preview() {");
    h.write("base-env/base-env.bit-env.ts", &edited);
    h.bit("compile");
    h.write("gadget/index.ts", "export const gadget = () => 'gadget';\n");
    h.bit("add gadget");
    h.bit("env set gadget my-scope/child-env");
    assert_eq!(ui_preview(&h, "my-scope/gadget"), json!({ "includesEnvTemplate": true, "isScaling": true, "useNameParam": true }), "new");
    h.bit("snap -m second --ignore-issues gadget");
    let gadget = version_of(&h, "gadget");
    assert_eq!(data(&gadget, "teambit.pkg/pkg")["packageJsonModification"], json!({ "sideEffects": false }), "{gadget:#}");
    assert_eq!(
        data(&gadget, "teambit.preview/preview"),
        &json!({ "doesScaling": true, "onlyOverview": true, "useNameParam": true, "strategyName": "env", "splitComponentBundle": true }),
        "{gadget:#}"
    );
}

/// A preview setting the env no longer gives (its preview config dropped the strategy) leaves the next snap's preview
/// data, as legacy's top-level upsert of calcPreviewData (`strategyName: undefined`) leaves it unset. Legacy's value for
/// `widget` modified and snapped again after that edit.
#[test]
fn a_preview_setting_the_env_drops_leaves_the_next_snap() {
    let h = extended_env_workspace();
    h.bit("snap -m first --ignore-issues *");
    assert_eq!(data(&version_of(&h, "widget"), "teambit.preview/preview")["strategyName"], json!("component"));
    h.write("base-env/base-env.bit-env.ts", &BASE_ENV.replace("strategyName: 'component', ", ""));
    h.bit("compile");
    h.write("widget/index.ts", "export const widget = () => 'widget';\nexport const more = 1;\n");
    h.bit("snap -m second --ignore-issues widget");
    let widget = version_of(&h, "widget");
    assert_eq!(
        data(&widget, "teambit.preview/preview"),
        &json!({ "doesScaling": true, "onlyOverview": true, "useNameParam": true, "splitComponentBundle": true }),
        "{widget:#}"
    );
}

/// The probe lines (an env answered, or its probe stopped) the last bitx command in the case's log wrote for `env`.
fn probes_in_last_command(h: &Helper, env: &str) -> usize {
    let log = std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    let last = log.rfind("] bitx ").map(|i| &log[i..]).unwrap_or("");
    last.lines().filter(|l| l.contains(&format!("{env}@")) && (l.contains(" answered at ") || l.contains("stopped the probe"))).count()
}

/// An exported workspace env snapped again only as a dependent (a component it imports changed) gets a new local
/// version in its package.json, but the probe loads it at its exported head with the same build: the next snap reuses
/// that answer instead of asking the env again.
#[test]
fn a_dependent_snap_of_an_exported_env_doesnt_ask_it_again() {
    let h = Helper::with_remote("remote-scope");
    h.write("shared/index.ts", "export const label = 'shared';\n");
    h.write("my-env/my-env.bit-env.ts", &BASE_ENV.replace("export class BaseEnv {\n  name = 'base-env';", "import { label } from '@remote-scope/shared';\nexport class MyEnv {\n  name = 'my-env';\n  label = label;").replace("new BaseEnv()", "new MyEnv()"));
    h.write("my-env/index.ts", "export { MyEnv } from './my-env.bit-env';\n");
    h.write("widget/index.ts", "export const widget = () => 'widget';\n");
    h.bit("add shared my-env widget");
    h.bit("env set my-env teambit.envs/env");
    h.bit("env set widget remote-scope/my-env");
    h.bit("install");
    h.bit("snap -m first --ignore-issues *");
    h.bit("export");
    // the env snapped again as a dependent of `shared`: a new local version, the same build
    h.write("shared/index.ts", "export const label = 'shared';\nexport const more = 1;\n");
    h.bit("snap -m second --ignore-issues *");
    h.write("widget/index.ts", "export const widget = () => 'widget';\nexport const more = 1;\n");
    h.bit("snap -m third --ignore-issues *");
    assert_eq!(probes_in_last_command(&h, "remote-scope/my-env"), 0, "{}", std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default());
    assert!(names(&version_of(&h, "widget")).contains(&"teambit.preview/preview".to_string()));
}

fn objects_dir(h: &Helper) -> std::path::PathBuf {
    [h.ws.join(".bit"), h.ws.join(".git").join("bit")].into_iter().map(|p| p.join("objects")).find(|p| p.is_dir()).expect("local scope objects")
}

/// Rewrite the Version `.bitmap` points `name` at (in place, under its hash) with `edit`.
fn edit_current_version(h: &Helper, name: &str, edit: impl FnOnce(&mut Value)) {
    use std::io::{Read, Write};
    let comp = plain(h, &format!("cat-component {name}"));
    let v = bitmap_version(h, name);
    let hash = comp["versions"][&v].as_str().map(String::from).unwrap_or(v);
    let path = objects_dir(h).join(&hash[..2]).join(&hash[2..]);
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(std::fs::File::open(&path).unwrap()).read_to_end(&mut bytes).unwrap();
    let nul = bytes.iter().position(|b| *b == 0).unwrap();
    let header = String::from_utf8(bytes[..nul].to_vec()).unwrap();
    let mut value: Value = serde_json::from_slice(&bytes[nul + 1..]).unwrap();
    edit(&mut value);
    let body = serde_json::to_string(&value).unwrap();
    let kind = header.split(' ').next().unwrap();
    let mut out = format!("{kind} {hash} {}\0", body.encode_utf16().count()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&out).unwrap();
    std::fs::write(&path, enc.finish().unwrap()).unwrap();
}

/// A deletion snap is its parent's Version with the removal recorded: legacy runs no load slot for a soft-removed
/// component, so a parent without preview data (an older bitx's) gets none added.
#[test]
fn a_deletion_snap_adds_no_preview_data() {
    let h = extended_env_workspace();
    h.bit("snap -m first --ignore-issues *");
    edit_current_version(&h, "widget", |v| v["extensions"].as_array_mut().unwrap().retain(|e| e["name"] != "teambit.preview/preview"));
    h.bit("delete widget --silent");
    h.bit("snap -m deleted --ignore-issues *");
    // (out of .bitmap now: the component's head)
    let head = plain(&h, "cat-component widget")["head"].as_str().unwrap().to_string();
    let v = plain(&h, &format!("cat-object {head}"));
    assert!(!names(&v).contains(&"teambit.preview/preview".to_string()), "{v:#}");
    assert!(names(&v).contains(&"teambit.component/remove".to_string()), "{v:#}");
}

/// The UI's `preview` of `id`, asked from a `bitx start` (stopped before returning).
fn ui_preview(h: &Helper, id: &str) -> Value {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let log = h.root.join(format!("start-{port}.log"));
    let mut child = Command::new(bin())
        .current_dir(&h.ws)
        .args(["start", "--port", &port.to_string(), "--no-browser", "--skip-compilation"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env("CI", "1")
        .env("BITX_BIT_CLOUD", "off")
        .stdout(Stdio::from(std::fs::File::create(&log).unwrap()))
        .stderr(Stdio::from(std::fs::File::options().append(true).open(&log).unwrap()))
        .spawn()
        .unwrap();
    let query = json!({ "query": format!("{{ getHost {{ get(id: \"{id}\") {{ preview {{ includesEnvTemplate isScaling useNameParam }} }} }} }}") }).to_string();
    let ask = || -> Option<Value> {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(60))).ok()?;
        let req = format!("POST /graphql HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{query}", query.len());
        s.write_all(req.as_bytes()).ok()?;
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        let text = String::from_utf8_lossy(&out).into_owned();
        let body = text.split_once("\r\n\r\n")?.1;
        // (a chunked body: its JSON between the chunk sizes)
        let body = &body[body.find('{')?..=body.rfind('}')?];
        let v: Value = serde_json::from_str(body).ok()?;
        v["data"]["getHost"]["get"]["preview"].is_object().then(|| v["data"]["getHost"]["get"]["preview"].clone())
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut answer = None;
    while answer.is_none() && Instant::now() < deadline && child.try_wait().ok().flatten().is_none() {
        answer = ask();
        if answer.is_none() {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    answer.unwrap_or_else(|| panic!("no preview for {id} from bitx start\nconsole:\n{}", std::fs::read_to_string(&log).unwrap_or_default()))
}

/// Legacy's `bit start` answers `preview` for the component with the env's settings (not the fallbacks: no `name=`
/// in the composition iframe, so switching compositions never changes the preview), before a snap and after one.
#[test]
fn the_ui_serves_the_preview_settings_of_an_env_extending_a_workspace_env() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    // (the prebuilt UI and preview runtime: Bit's runtime's, which the install linked - never written to here)
    let h = extended_env_workspace();
    let legacy = json!({ "includesEnvTemplate": false, "isScaling": true, "useNameParam": true });
    assert_eq!(ui_preview(&h, "my-scope/widget"), legacy, "new");
    h.bit("snap -m first --ignore-issues *");
    assert_eq!(ui_preview(&h, "my-scope/widget"), legacy, "snapped");
}

/// #246: an env extending a workspace env whose compiler() takes `this.tsconfigPath`, with no compiler() of its own
/// and a `config/tsconfig.json` its build task uses, compiles its components with the parent's tsconfig, as legacy
/// does: the parent's `require.resolve('./config/tsconfig.json')` is the parent's file. Overriding `tsconfigPath`
/// switches to the child's.
#[test]
fn an_inherited_compiler_uses_the_parent_env_s_tsconfig() {
    let h = Helper::new();
    h.write(
        "base-env/base-env.bit-env.ts",
        "import { TypescriptCompiler } from '@teambit/typescript.typescript-compiler';
export class BaseEnv {
  name = 'base-env';
  protected tsconfigPath = require.resolve('./config/tsconfig.json');
  compiler() {
    return TypescriptCompiler.from({
      tsconfig: this.tsconfigPath,
    });
  }
}
export default new BaseEnv();
",
    );
    h.write("base-env/index.ts", "export { BaseEnv } from './base-env.bit-env';\n");
    h.write("base-env/config/tsconfig.json", r#"{ "compilerOptions": { "target": "es2020", "module": "commonjs" } }"#);
    let child = |override_tsconfig: bool| {
        format!(
            "import {{ BaseEnv }} from '@my-scope/base-env';
export class ChildEnv extends BaseEnv {{
  name = 'child-env';
{}
}}
export default new ChildEnv();
",
            if override_tsconfig { "  protected tsconfigPath = require.resolve('./config/tsconfig.json');" } else { "" }
        )
    };
    h.write("child-env/child-env.bit-env.ts", &child(false));
    h.write("child-env/index.ts", "export { ChildEnv } from './child-env.bit-env';\n");
    h.write("child-env/config/tsconfig.json", r#"{ "compilerOptions": { "target": "es6", "module": "commonjs" } }"#);
    h.write("widget/index.ts", "export const load = async (x?: { a?: number }) => {\n  await null;\n  return x?.a;\n};\n");
    h.bit("add base-env child-env widget");
    h.bit("env set base-env teambit.envs/env");
    h.bit("env set child-env teambit.envs/env");
    h.bit("env set widget my-scope/child-env");
    h.bit("install");
    h.bit("compile");
    let dist = h.read("node_modules/@my-scope/widget/dist/index.js");
    // es2020 keeps both; es6 lowers them
    assert!(dist.contains("async (") && dist.contains("?.a"), "{dist}");
    h.write("child-env/child-env.bit-env.ts", &child(true));
    h.bit("compile");
    let dist = h.read("node_modules/@my-scope/widget/dist/index.js");
    assert!(!dist.contains("async (") && !dist.contains("?.a"), "{dist}");
}
