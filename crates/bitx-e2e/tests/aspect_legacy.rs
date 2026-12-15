//! `bit aspect` (e2e/harmony/aspect.e2e.ts): `aspect set` then `eject-conf` (the aspect moves to component.json),
//! `aspect unset`, aspect loading failures (a workspace aspect configured in workspace.jsonc that can't load), and
//! `aspect update` (comp1's aspect moved to the aspect's latest version). Assertions are on state: `.bitmap`,
//! component.json, the `configuration` fragment of `show --json`, the Version object (`cat-component`), exit codes.
//!
//! Translation notes:
//! - `fixtures.createAspect(name)`: the files legacy writes (`index.ts`, `<name>.aspect.ts`,
//!   `<name>.main.runtime.ts`) under `<scope>/<name>`, `add <dir> -i <name>` and `env set <name>
//!   teambit.harmony/aspect`.
//! - `setAspect(pattern, id, config)`: `aspect set <pattern> <id> '<json>'` (the JSON passed as one argument).
//! - `showComponent` "has string": the `show --json` text; `catComponent` text having `scope/name@version`: the
//!   ids of `cat-component --json`'s extensions and flattened dependencies (stored as objects).
//! - `showAspectConfig(comp, aspect)`: the `configuration` fragment of `show --json`, the entry with that id.
//! - `tagAllWithoutBuild()` / `tagWithoutBuild(id, flags)`: `tag [id] [flags]` (bitx doesn't build on tag).
//! - "the same command again should say already up to date" (console): `.bitmap`'s config unchanged by it.

use crate::common;

use common::*;

const REMOTE: &str = "remote-scope";
const FORKING: &str = "teambit.component/forking";

// ---------- helpers ----------

fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// `workspaceJsonc.addKeyVal(key, val)`: a top-level key of workspace.jsonc.
fn add_workspace_key(h: &Helper, key: &str, val: Value) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    v[key] = val;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `fixtures.createAspect(name)` in a workspace whose default scope is `scope`.
fn create_aspect(h: &Helper, scope: &str, name: &str) {
    let pascal: String = name
        .split('-')
        .map(|p| p[..1].to_uppercase() + &p[1..])
        .collect();
    let dir = format!("{}/{name}", scope.split('.').next_back().unwrap());
    h.write(
        &format!("{dir}/index.ts"),
        &format!("import {{ {pascal}Aspect }} from './{name}.aspect';\n\nexport type {{ {pascal}Main }} from './{name}.main.runtime';\nexport default {pascal}Aspect;\nexport {{ {pascal}Aspect }};\n"),
    );
    h.write(&format!("{dir}/{name}.aspect.ts"), &format!("import {{ Aspect }} from '@teambit/harmony';\n\nexport const {pascal}Aspect = Aspect.create({{\n  id: '{scope}/{name}',\n}});\n"));
    h.write(
        &format!("{dir}/{name}.main.runtime.ts"),
        &format!("import {{ MainRuntime }} from '@teambit/cli';\nimport {{ {pascal}Aspect }} from './{name}.aspect';\n\nexport class {pascal}Main {{\n  static slots = [];\n  static dependencies = [];\n  static runtime = MainRuntime;\n\n  static async provider() {{\n    return new {pascal}Main();\n  }}\n}}\n\n{pascal}Aspect.addRuntime({pascal}Main);\n\nexport default {pascal}Main;\n"),
    );
    h.bit(&format!("add {dir} -i {name}"));
    h.bit(&format!("env set {name} teambit.harmony/aspect"));
}

fn component_json(h: &Helper, dir: &str) -> Value {
    serde_json::from_str(&h.read(&format!("{dir}/component.json"))).unwrap()
}

/// `showAspectConfig(comp, aspect)`.
fn aspect_config(h: &Helper, comp: &str, aspect: &str) -> Option<Value> {
    let show = h.json(&format!("show {comp}"));
    let conf = show
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null);
    conf.as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == aspect)
        .cloned()
}

/// `setAspect(pattern, id, config)`: `bit aspect set` with the config as one argument (the helper's command line
/// can't carry a JSON string's quotes).
fn set_aspect(h: &Helper, pattern: &str, id: &str, config: &Value) {
    let out = std::process::Command::new(bin())
        .current_dir(&h.ws)
        .args(["aspect", "set", pattern, id, &config.to_string()])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "aspect set failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

// ---------- run bit aspect set then generate component.json ----------

fn set_then_eject() -> Helper {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    set_aspect(&h, "comp1", FORKING, &json!({ "configKey": "configVal" }));
    h.bit("eject-conf comp1");
    h
}

#[test]
fn aspect_set_then_eject_writes_it_to_component_json() {
    let h = set_then_eject();
    assert!(component_json(&h, "comp1")["extensions"]
        .get(FORKING)
        .is_some());
}

#[test]
fn eject_removes_the_config_from_bitmap() {
    let h = set_then_eject();
    assert!(
        h.bitmap()["comp1"].get("config").is_none(),
        "{}",
        h.bitmap()
    );
}

#[test]
fn aspect_unset_removes_it_from_component_json() {
    let h = set_then_eject();
    h.bit(&format!("aspect unset comp1 {FORKING}"));
    assert!(component_json(&h, "comp1")["extensions"]
        .get(FORKING)
        .is_none());
}

// ---------- aspect loading failures ----------

fn failing_aspect() -> Helper {
    let h = Helper::new_with_scope("my-scope");
    h.remote(REMOTE);
    create_aspect(&h, "my-scope", "my-aspect");
    add_workspace_key(&h, "my-scope/my-aspect", json!({}));
    h
}

#[test]
#[ignore = "bitx missing: loading workspace aspects configured in workspace.jsonc (UNABLE_TO_LOAD_EXTENSION)"]
fn status_shows_a_descriptive_aspect_loading_error() {
    let h = failing_aspect();
    let out = h.run("status").out;
    assert!(
        out.contains(r#"error: Bit received an error loading "my-scope/my-aspect", due to the error "Cannot find module '@teambit/harmony'""#),
        "{out}"
    );
}

#[test]
fn list_does_not_show_the_stacktrace() {
    let h = failing_aspect();
    let out = h.run("list").out;
    assert!(!out.contains("Require stack"), "{out}");
}

#[test]
#[ignore = "bitx missing: loading workspace aspects, and the --log flag"]
fn list_with_log_error_shows_the_stacktrace() {
    let h = failing_aspect();
    let out = h.run("list --log=error").out;
    assert!(out.contains("Require stack"), "{out}");
}

// ---------- bit aspect update command ----------

/// my-aspect tagged twice (0.0.2 with comp1 left on 0.0.1), exported; comp1 imported into a fresh workspace.
fn aspect_update() -> (Helper, Helper, String) {
    let h = Helper::with_remote(REMOTE);
    create_aspect(&h, REMOTE, "my-aspect");
    h.bit("compile");
    h.bit("install");
    h.bit("tag");
    h.populate_in(REMOTE, 1);
    h.bit(&format!("aspect set comp1 {REMOTE}/my-aspect"));
    h.bit("tag comp1");
    h.bit("tag my-aspect --unmodified --skip-auto-tag");
    h.bit("export");

    let other = h.another_workspace("other", REMOTE);
    other.bit(&format!("import {REMOTE}/comp1"));
    // intermediate step: comp1 has my-aspect at its first version
    let show = other.bit("show comp1 --json");
    assert!(
        show.contains(&format!("{REMOTE}/my-aspect@0.0.1")),
        "{show}"
    );
    assert!(
        !show.contains(&format!("{REMOTE}/my-aspect@0.0.2")),
        "{show}"
    );

    let out = other.bit(&format!("aspect update {REMOTE}/my-aspect"));
    (h, other, out)
}

#[test]
fn aspect_update_reports_the_affected_components() {
    let (_h, _o, out) = aspect_update();
    assert!(out.contains(&format!("{REMOTE}/comp1@0.0.1")), "{out}");
}

#[test]
fn aspect_update_does_not_leave_the_old_version_in_bitmap() {
    let (_h, o, _out) = aspect_update();
    let cfg = &o.bitmap()["comp1"]["config"];
    assert!(
        cfg.get(format!("{REMOTE}/my-aspect@0.0.1")).is_none(),
        "{cfg}"
    );
    assert!(
        cfg.get(format!("{REMOTE}/my-aspect@0.0.2")).is_some(),
        "{cfg}"
    );
}

#[test]
fn aspect_update_shows_the_new_aspect() {
    let (_h, o, _out) = aspect_update();
    let show = o.bit("show comp1 --json");
    assert!(
        show.contains(&format!("{REMOTE}/my-aspect@0.0.2")),
        "{show}"
    );
    assert!(
        !show.contains(&format!("{REMOTE}/my-aspect@0.0.1")),
        "{show}"
    );
}

#[test]
fn aspect_update_again_is_up_to_date() {
    let (_h, o, _out) = aspect_update();
    let before = o.bitmap();
    o.bit(&format!("aspect update {REMOTE}/my-aspect"));
    assert_eq!(o.bitmap(), before);
}

#[test]
fn tag_after_aspect_update_saves_only_the_new_aspect() {
    let (_h, o, _out) = aspect_update();
    o.bit(&format!("import {REMOTE}/my-aspect"));
    o.bit("tag");
    let cmp = o.json(&format!("cat-component {REMOTE}/comp1@latest"));
    // (the Version's ids are objects: `scope/name@version` strings built from them)
    let ids: Vec<String> = cmp["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| &e["extensionId"])
        .chain(
            cmp["flattenedDependencies"]
                .as_array()
                .into_iter()
                .flatten(),
        )
        .filter(|i| i.is_object())
        .map(|i| {
            format!(
                "{}/{}@{}",
                i["scope"].as_str().unwrap_or(""),
                i["name"].as_str().unwrap_or(""),
                i["version"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert!(
        ids.contains(&format!("{REMOTE}/my-aspect@0.0.2")),
        "{ids:?}"
    );
    assert!(
        !ids.contains(&format!("{REMOTE}/my-aspect@0.0.1")),
        "{ids:?}"
    );
}

// ---------- bit aspect unset command ----------

#[test]
fn aspect_unset_without_a_version() {
    let h = Helper::with_remote(REMOTE);
    create_aspect(&h, REMOTE, "my-aspect");
    h.bit("compile");
    h.bit("install");
    h.bit("tag");
    h.populate_in(REMOTE, 1);
    h.bit(&format!("aspect set comp1 {REMOTE}/my-aspect"));
    h.bit("tag comp1");
    h.bit("export");
    h.bit(&format!("aspect unset comp1 {REMOTE}/my-aspect"));
    assert!(aspect_config(&h, "comp1", &format!("{REMOTE}/my-aspect@0.0.1")).is_none());
}

// ---------- a configured aspect is a dependency of the component ----------

/// legacy's ComponentDependencyFactory records every component aspect of a component (each extension with an
/// extensionId, not only its env) as its dev dependency: isExtension, source auto, after its component dependencies.
#[test]
fn tag_records_a_configured_aspect_as_an_extension_dependency() {
    let h = Helper::with_remote(REMOTE);
    create_aspect(&h, REMOTE, "my-aspect");
    h.bit("compile");
    h.bit("install");
    h.bit("tag");
    h.populate_in(REMOTE, 1);
    h.bit(&format!("aspect set comp1 {REMOTE}/my-aspect"));
    h.bit("tag comp1");
    let v: Value =
        serde_json::from_str(&h.bit(&format!("cat-component {REMOTE}/comp1@latest"))).unwrap();
    let dr = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.dependencies/dependency-resolver")
        .cloned()
        .unwrap_or_else(|| panic!("{v}"));
    let deps = dr["data"]["dependencies"].as_array().unwrap();
    let aspect = deps
        .iter()
        .find(|d| d["componentId"]["name"] == "my-aspect")
        .unwrap_or_else(|| panic!("no extension dependency: {dr}"));
    assert_eq!(
        *aspect,
        json!({
            "id": format!("{REMOTE}/my-aspect@0.0.1"),
            "version": "0.0.1",
            "__type": "component",
            "lifecycle": "dev",
            "source": "auto",
            "componentId": { "scope": REMOTE, "name": "my-aspect", "version": "0.0.1" },
            "isExtension": true,
            "packageName": format!("@{REMOTE}/my-aspect"),
        })
    );
}
