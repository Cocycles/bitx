//! `bit create` (e2e/harmony/create.e2e.ts): outside a workspace, a namespace in the name and in `--namespace`, a
//! directory already in the way, a rollback after an invalid name, an invalid `--scope`, `--scope` recorded as the
//! component's defaultScope (and dropped after export), a bit.cloud-style scope in the name, the env the template
//! sets vs the variants', creating from an inner directory, and external-package-manager mode. Assertions are on
//! state: `.bitmap`, files on disk, the `env` fragment of `show --json`, exit codes.
//!
//! Translation notes:
//! - Legacy creates from `component-generator`, a hidden template Bit's core generator aspect registers
//!   (scopes/generator/generator/templates/component-generator). bitx doesn't have it (see
//!   `core_component_generator_template_is_registered`, ignored). Every bitx core template's env is a bit.cloud
//!   component (bitdev.react/react-env, bitdev.node/node-env, teambit.mdx/mdx-env...), fetched from bit.cloud on
//!   `create`, which these tests must not contact. So the cases use a stand-in with the same name, the same files
//!   that matter here (`index.ts` main, `<name>.ts`, `files/component-file.ts`) and the same config
//!   (`teambit.harmony/aspect` as env): a generator env package in node_modules (`*.bit-env.js` with
//!   `generators()`), listed in workspace.jsonc's `teambit.generator/generator.envs` - the way bitx (and legacy)
//!   take templates from envs. What the cases test is `create` itself, not the template.
//! - `setWorkspaceWithRemoteScope()`: `Helper::with_remote`; `{ addRemoteScopeAsDefaultScope: false }` +
//!   `addDefaultScope(x)`: `Helper::new_with_scope(x)` (+ the remote).
//! - `expectToThrow(..., OutsideWorkspaceError)` / `to.throw(msg)`: the command fails (and leaves the state as
//!   legacy expects).
//! - `bit show` "includes the remote": the `show --json` text includes it.
//! - `external package manager mode` uses legacy's `module` template, whose env (bitdev.node/node-env) only
//!   bit.cloud serves: ignored (needs bit.cloud).

use crate::common;

use common::*;
use std::fs;
use std::process::Command;

const REMOTE: &str = "remote-scope";
const GEN_ENV: &str = "gen.generators/component-generator";

// ---------- helpers ----------

/// workspace.jsonc without its comments.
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

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// The stand-in for legacy's core `component-generator` template (see the header): a generator env package in
/// node_modules, listed in workspace.jsonc's generator envs.
fn with_component_generator(h: &Helper) {
    let pkg = "node_modules/@gen/generators.component-generator";
    h.write(
        &format!("{pkg}/package.json"),
        r#"{"name":"@gen/generators.component-generator","version":"0.0.1","main":"dist/gen.bit-env.js","componentId":{"scope":"gen.generators","name":"component-generator","version":"0.0.1"}}"#,
    );
    h.write(
        &format!("{pkg}/dist/gen.bit-env.js"),
        r#"class GenEnv {
  constructor() { this.name = 'gen'; }
  generators() {
    return [{
      name: 'component-generator',
      description: 'create your own component generator',
      hidden: true,
      env: 'teambit.harmony/aspect',
      generateFiles: (ctx) => [
        { relativePath: 'index.ts', content: `export * from './${ctx.name}';\n`, isMain: true },
        { relativePath: `./${ctx.name}.ts`, content: 'export const template = 1;\n' },
        { relativePath: './files/component-file.ts', content: 'export const componentFile = 2;\n' },
      ],
      config: { 'teambit.harmony/aspect': {}, 'teambit.envs/envs': { env: 'teambit.harmony/aspect' } },
    }];
  }
}
module.exports = GenEnv;
"#,
    );
    edit_workspace_jsonc(h, |v| {
        v["teambit.generator/generator"] = json!({ "envs": [GEN_ENV] })
    });
}

/// `helper.command.create('component-generator', name, flags)`.
fn create(h: &Helper, name: &str, flags: &str) -> Run {
    h.run(&format!("create component-generator {name} {flags}"))
}

fn show_fragment(h: &Helper, id: &str, title: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == title)
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null)
}

fn ws_with_generator() -> Helper {
    let h = Helper::with_remote(REMOTE);
    with_component_generator(&h);
    h
}

// ---------- when running outside the workspace ----------

#[test]
fn outside_a_workspace_fails() {
    let h = Helper::new();
    let outside = h.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let out = Command::new(bin())
        .current_dir(&outside)
        .args(["create", "aspect", "my-aspect"])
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
        !out.status.success(),
        "create outside a workspace succeeded"
    );
    assert!(
        !outside.join("my-aspect").exists() && fs::read_dir(&outside).unwrap().next().is_none(),
        "nothing is written outside a workspace"
    );
}

// ---------- the legacy core template ----------

#[test]
fn core_component_generator_template_is_registered() {
    let h = Helper::with_remote(REMOTE);
    let list = h.json("templates --show-all");
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "component-generator"),
        "{list}"
    );
    h.bit("create component-generator my-aspect");
    assert!(h.path("remote-scope/my-aspect/index.ts").is_file());
}

// ---------- name with namespace as part of the name and namespace flag ----------

fn namespaced() -> Helper {
    let h = ws_with_generator();
    let r = create(&h, "ui/my-aspect", "--namespace another/level");
    assert!(r.ok, "{}", r.out);
    h
}

#[test]
fn namespace_creates_the_directories() {
    let h = namespaced();
    let dir = h.path("remote-scope/another/level/ui/my-aspect");
    assert!(dir.is_dir());
    assert!(dir.join("index.ts").is_file());
    assert!(dir.join("my-aspect.ts").is_file());
    assert!(dir.join("files/component-file.ts").is_file());
}

#[test]
fn namespace_adds_the_component() {
    let h = namespaced();
    assert!(
        h.bitmap().get("another/level/ui/my-aspect").is_some(),
        "{}",
        h.bitmap()
    );
}

// ---------- when a component already exist on that dir ----------

#[test]
fn creating_over_an_existing_dir_fails_and_keeps_it() {
    let h = ws_with_generator();
    assert!(create(&h, "my-aspect", "").ok);
    let r = create(&h, "my-aspect", "");
    assert!(!r.ok, "second create succeeded:\n{}", r.out);
    // the rollback did not delete it
    assert!(h.path("remote-scope/my-aspect").is_dir());
    assert!(h.path("remote-scope/my-aspect/index.ts").is_file());
}

// ---------- when an error is thrown during the add/track phase ----------

#[test]
fn invalid_name_leaves_nothing_behind() {
    let h = ws_with_generator();
    let r = create(&h, "myAspect", "");
    assert!(!r.ok, "create myAspect succeeded:\n{}", r.out);
    assert!(!h.path("remote-scope/my-aspect").exists());
    assert!(
        !h.path("remote-scope/myAspect").exists(),
        "the generated component was rolled back"
    );
    assert!(h.bitmap().get("myAspect").is_none());
}

// ---------- with an invalid scope-name ----------

#[test]
fn invalid_scope_name_fails() {
    let h = ws_with_generator();
    let r = create(&h, "my-aspect", "--scope ui/");
    assert!(!r.ok, "create --scope ui/ succeeded:\n{}", r.out);
    assert!(h.bitmap().get("my-aspect").is_none(), "{}", h.bitmap());
    assert!(!h.path("ui").exists(), "nothing is generated");
}

// ---------- with --scope flag ----------

fn with_scope_flag() -> Helper {
    let h = Helper::new_with_scope("my-scope");
    h.remote(REMOTE);
    with_component_generator(&h);
    let r = create(&h, "my-aspect", &format!("--scope {REMOTE}"));
    assert!(r.ok, "{}", r.out);
    h
}

#[test]
fn scope_flag_is_recorded_as_default_scope() {
    let h = with_scope_flag();
    let bm = h.bitmap();
    assert!(bm.get("my-aspect").is_some(), "{bm}");
    assert_eq!(bm["my-aspect"]["defaultScope"], REMOTE);
}

#[test]
fn scope_flag_shows_in_show() {
    let h = with_scope_flag();
    assert!(h.bit("show my-aspect --json").contains(REMOTE));
}

#[test]
fn scope_flag_default_scope_is_dropped_after_export() {
    let h = with_scope_flag();
    h.bit("tag --ignore-issues *");
    // the export succeeding means .bitmap's defaultScope was used, not workspace.jsonc's "my-scope"
    h.bit("export");
    let bm = h.bitmap();
    assert!(bm.get("my-aspect").is_some(), "{bm}");
    assert!(bm["my-aspect"].get("defaultScope").is_none(), "{bm}");
}

// ---------- with scope as part of the component name (bit.cloud format) ----------

fn scope_in_name() -> Helper {
    let h = Helper::new_with_scope("default-org.default-scope");
    h.remote(REMOTE);
    with_component_generator(&h);
    let r = create(&h, "my-org.my-scope/hooks/my-hook", "");
    assert!(r.ok, "{}", r.out);
    h
}

#[test]
fn scope_in_name_creates_dirs_under_the_scope_name() {
    let h = scope_in_name();
    let dir = h.path("my-scope/hooks/my-hook");
    assert!(dir.is_dir());
    assert!(dir.join("index.ts").is_file());
}

#[test]
fn scope_in_name_is_not_part_of_the_component_name() {
    let h = scope_in_name();
    assert!(h.bitmap().get("hooks/my-hook").is_some(), "{}", h.bitmap());
}

#[test]
fn scope_in_name_is_the_default_scope() {
    let h = scope_in_name();
    assert_eq!(
        h.bitmap()["hooks/my-hook"]["defaultScope"],
        "my-org.my-scope"
    );
}

// ---------- env inside the template vs the variants ----------

#[test]
fn variant_env_wins_over_the_template_env() {
    let h = ws_with_generator();
    edit_workspace_jsonc(&h, |v| {
        v["teambit.workspace/variants"] = json!({ "*": { "teambit.react/react": {} } })
    });
    assert!(create(&h, "my-aspect", &format!("--scope {REMOTE}")).ok);
    assert_eq!(show_fragment(&h, "my-aspect", "env"), "teambit.react/react");
}

#[test]
fn template_env_applies_without_a_variant() {
    let h = ws_with_generator();
    assert!(create(&h, "my-aspect", &format!("--scope {REMOTE}")).ok);
    assert_eq!(
        show_fragment(&h, "my-aspect", "env"),
        "teambit.harmony/aspect"
    );
}

// ---------- from an inner dir ----------

#[test]
fn create_from_an_inner_dir() {
    let h = ws_with_generator();
    fs::create_dir_all(h.path("inner-dir")).unwrap();
    let out = Command::new(bin())
        .current_dir(h.path("inner-dir"))
        .args(["create", "component-generator", "my-aspect"])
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
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(h.bitmap().get("my-aspect").is_some());
}

// ---------- external package manager mode ----------

fn external_pm() -> (Helper, Value) {
    let h = Helper::new();
    let ws = h.root.join("ext");
    fs::create_dir_all(&ws).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(bin())
            .current_dir(&ws)
            .args(args)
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
            "{args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "--external-package-manager"]);
    run(&["create", "module", "simple"]);
    let pkg: Value =
        serde_json::from_str(&fs::read_to_string(ws.join("package.json")).unwrap()).unwrap();
    (h, pkg)
}

#[test]
#[ignore = "needs: bit.cloud (the module template's env bitdev.node/node-env)"]
fn external_pm_writes_component_dependencies_to_package_json() {
    let (_h, pkg) = external_pm();
    assert!(
        !pkg["dependencies"]["@bitdev/node.node-env"].is_null(),
        "{pkg}"
    );
}

#[test]
#[ignore = "needs: bit.cloud (the module template's env bitdev.node/node-env)"]
fn external_pm_does_not_write_env_dependencies() {
    let (_h, pkg) = external_pm();
    assert!(pkg["dependencies"]["eslint"].is_null(), "{pkg}");
}

#[test]
#[ignore = "needs: bit.cloud (the module template's env bitdev.node/node-env)"]
fn external_pm_does_not_install() {
    let (h, _pkg) = external_pm();
    assert!(!h.root.join("ext/node_modules/eslint").exists());
}

// ---------- a new user's first build ----------

/// The first steps of a new user, in a new directory: `init`, `create react ui/button` (the template's env,
/// bitdev.react/react-env), `install`, `build`. Legacy 2.2.164 builds it clean (TypeScript, Vitest, lint, preview).
/// bitx's install resolved the workspace's react to the latest the component's peer range allows (19.3.1) while
/// react-dom stayed at the env's version (19.2.4), and the template's spec failed: React refuses to render with the
/// two at different versions. The env's own version (what legacy's capsule installs) is the workspace's now.
#[test]
#[ignore = "needs: bit.cloud (the react template's env bitdev.react/react-env and its packages): run with BITX_BIT_CLOUD=on and --ignored"]
fn a_new_react_component_builds_in_a_new_workspace() {
    let h = Helper::new();
    let ws = h.root.join("first-run");
    fs::create_dir_all(&ws).unwrap();
    let run = |args: &[&str]| -> String {
        let out = Command::new(bin())
            .current_dir(&ws)
            .args(args)
            .env("HOME", h.root.join("home"))
            .env("USERPROFILE", h.root.join("home"))
            .env(
                "LOCALAPPDATA",
                h.root.join("home").join("AppData").join("Local"),
            )
            .env("CI", "1")
            .output()
            .unwrap();
        let text = strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
        assert!(out.status.success(), "bitx {args:?} failed:\n{text}");
        text
    };
    run(&["init"]);
    run(&["create", "react", "ui/button"]);
    run(&["install"]);
    let version = |pkg: &str| -> String {
        let pj: Value = serde_json::from_str(
            &fs::read_to_string(ws.join("node_modules").join(pkg).join("package.json")).unwrap(),
        )
        .unwrap();
        pj["version"].as_str().unwrap_or_default().to_string()
    };
    assert_eq!(
        version("react"),
        version("react-dom"),
        "react and react-dom at different versions"
    );
    let built = run(&["build"]);
    assert!(!built.contains("error TS"), "{built}");
}
