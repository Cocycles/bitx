//! A workspace env extending another workspace env (`ChildEnv extends BaseEnv`, both new), and a component on it:
//! the preview settings legacy records on every component (PreviewMain.calcPreviewData) come from the env's answer -
//! the batch probe's, which loads a workspace env from its link - on the component's snap and on the envs' own, and
//! the UI's `preview` serves them (the composition iframe gets `name=` only with `useNameParam`).
//!
//! The expected Versions are legacy 2.2.164's (and 2.3.34's, the same) for this workspace: `bit init`, the three
//! components added, `bit env set` as below, `bit install`, `bit snap`. Legacy's loaded aspect list (`bit aspect get`)
//! also lists `teambit.harmony/application` and `teambit.workspace/workspace-root` with empty data - placeholders its
//! load slot adds for aspects that compute nothing here, which the snap doesn't record (no app, no root component).

mod common;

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
    }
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
