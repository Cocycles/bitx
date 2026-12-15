//! Bit Cloud's workspace creation, run with bitx as `bit`: the exact invocations the platform makes, compared with
//! what legacy Bit 2.2.164 writes and prints for them.
//! - `bit init --default-scope=<owner.scope> --name=<name> --generator=<env-ids>` (a blank workspace): a .bitmap
//!   workspace (also with a package.json there), workspace.jsonc's name, defaultScope and `teambit.generator/generator`
//!   envs as legacy's WorkspaceConfig.create writes them; then `install` installs the generator envs (legacy
//!   addConfiguredGeneratorEnvsToWorkspacePolicy), `templates` lists their templates and `create` uses one.
//! - `bit new <starter> "<name>" --default-scope=<s> --env=<env-id>` (a starter workspace): the flags parse as legacy's.
//! - `bit test "<pattern>" --json` (test diagnostics): legacy's TestCmd.json shape - per env
//!   `{ data: { components: [{ componentId, results: { testFiles, success, start, … }, errors }], errors } }` - and
//!   its exit code (1 when a test fails, `[]` and 0 with nothing to test).
//!
//! The legacy side was captured by running legacy 2.2.164 on the same input (its workspace.jsonc and its
//! `test --json` output for a Jest spec on the default env); the expectations below are that output.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::Path;

/// workspace.jsonc without its comments.
fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let b: Vec<char> = s.chars().collect();
    let (mut i, mut in_str) = (0, false);
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// `bit <args>` in `dir` with the case's HOME: (ok, exit code, stdout, stderr).
fn bit_in(h: &Helper, dir: &Path, args: &[&str]) -> (bool, i32, String, String) {
    fs::create_dir_all(dir).unwrap();
    // (the case's environment, as `Helper::command` sets it, in another directory)
    let o = h.command("").current_dir(dir).args(args).output().unwrap();
    (
        o.status.success(),
        o.status.code().unwrap_or(-1),
        strip_ansi(&String::from_utf8_lossy(&o.stdout)),
        strip_ansi(&String::from_utf8_lossy(&o.stderr)),
    )
}

fn ws_config(dir: &Path) -> Value {
    serde_json::from_str(&strip_jsonc(
        &fs::read_to_string(dir.join("workspace.jsonc")).unwrap(),
    ))
    .unwrap()
}

/// legacy 2.2.164's workspace.jsonc for `init --default-scope=acme.demo --name=my-ws
/// --generator=bitdev.node/node-env,bitdev.react/react-env`, its comments aside.
fn legacy_platform_init_config() -> Value {
    json!({
        "$schema": "https://static.bit.dev/teambit/schemas/schema.json",
        "teambit.workspace/workspace": {
            "name": "my-ws",
            "icon": "https://static.bit.dev/brands/bit-logo-min.png",
            "defaultDirectory": "{scope}/{name}",
            "defaultScope": "acme.demo",
            "resolveAspectsFromNodeModules": true,
            "resolveEnvsFromRoots": true
        },
        "teambit.generator/generator": { "envs": ["bitdev.node/node-env", "bitdev.react/react-env"] },
        "teambit.dependencies/dependency-resolver": {
            "allowScripts": {},
            "rootComponents": true,
            "policy": { "dependencies": {}, "peerDependencies": {} }
        },
        "teambit.workspace/workspace-config-files": { "enableWorkspaceConfigWrite": true }
    })
}

const PLATFORM_INIT: &[&str] = &[
    "init",
    "--default-scope=acme.demo",
    "--name=my-ws",
    "--generator=bitdev.node/node-env,bitdev.react/react-env",
];

#[test]
fn platform_init_writes_legacys_workspace_jsonc_and_a_bitmap() {
    let h = Helper::new();
    let dir = h.root.join("blank");
    let (ok, _, out, err) = bit_in(&h, &dir, PLATFORM_INIT);
    assert!(ok, "{out}{err}");
    assert_eq!(ws_config(&dir), legacy_platform_init_config());
    // legacy's generator block layout (comment-json, 2 spaces)
    let src = fs::read_to_string(dir.join("workspace.jsonc")).unwrap();
    assert!(src.contains("  \"teambit.generator/generator\": {\n    \"envs\": [\n      \"bitdev.node/node-env\",\n      \"bitdev.react/react-env\"\n    ]\n  },"), "{src}");
    // a .bitmap workspace, as legacy's: .bitmap and package.json, no bit.lock
    assert!(
        dir.join(".bitmap").is_file() && !dir.join("bit.lock").exists(),
        "not a .bitmap workspace"
    );
    assert_eq!(
        fs::read_to_string(dir.join("package.json")).unwrap(),
        "{\n  \"type\": \"module\"\n}\n"
    );
    assert!(
        dir.join("AGENTS.md").is_file() && dir.join(".mcp.json").is_file(),
        "legacy's agent files"
    );
}

#[test]
fn platform_init_with_a_package_json_is_a_bitmap_workspace_too() {
    let h = Helper::new();
    let dir = h.root.join("with-pkg");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("package.json"),
        "{\n  \"name\": \"my-ws\",\n  \"private\": true,\n  \"workspaces\": [\"packages/*\"]\n}\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("packages/ui")).unwrap();
    fs::write(
        dir.join("packages/ui/package.json"),
        "{ \"name\": \"@acme/ui\", \"version\": \"1.0.0\" }\n",
    )
    .unwrap();
    let (ok, _, out, err) = bit_in(&h, &dir, PLATFORM_INIT);
    assert!(ok, "{out}{err}");
    assert!(
        dir.join(".bitmap").is_file() && !dir.join("bit.lock").exists(),
        "legacy's flags make a .bitmap workspace:\n{out}"
    );
    assert_eq!(
        ws_config(&dir)["teambit.workspace/workspace"]["name"],
        "my-ws"
    );
    // its package.json kept
    assert!(fs::read_to_string(dir.join("package.json"))
        .unwrap()
        .contains("\"workspaces\""));
    // --default-scope alone in an empty directory: a .bitmap workspace, as before
    let plain = h.root.join("plain");
    let (ok, _, out, err) = bit_in(&h, &plain, &["init", "--default-scope=acme.demo"]);
    assert!(
        ok && plain.join(".bitmap").is_file() && !plain.join("bit.lock").exists(),
        "{out}{err}"
    );
    // and with a plain package.json (no packages declared)
    let pj = h.root.join("pj");
    fs::create_dir_all(&pj).unwrap();
    fs::write(
        pj.join("package.json"),
        "{ \"name\": \"app\", \"version\": \"1.0.0\" }\n",
    )
    .unwrap();
    let (ok, _, out, err) = bit_in(&h, &pj, &["init", "--default-scope=acme.demo"]);
    assert!(
        ok && pj.join(".bitmap").is_file() && !pj.join("bit.lock").exists(),
        "{out}{err}"
    );
}

#[test]
fn init_accepts_every_legacy_flag() {
    let h = Helper::new();
    let dir = h.root.join("flags");
    let (ok, code, out, err) = bit_in(
        &h,
        &dir,
        &[
            "init",
            "-n",
            "named",
            "-d",
            "comps/{name}",
            "--default-scope",
            "acme.demo",
            "--skip-interactive",
            "--agent",
            "-T",
        ],
    );
    assert!(ok, "exit {code}: {out}{err}");
    let v = ws_config(&dir);
    assert_eq!(v["teambit.workspace/workspace"]["name"], "named");
    assert_eq!(
        v["teambit.workspace/workspace"]["defaultDirectory"],
        "comps/{name}"
    );
    // (no --generator: the template's commented-out examples, as legacy's)
    assert_eq!(v["teambit.generator/generator"]["envs"], json!([]));
    // the reset flags on the existing workspace
    for flags in [
        &["init", "--reset-scope"][..],
        &["init", "--reset-lane-new"],
        &["init", "--reset-new"],
        &["init", "-r"],
        &["init", "-f"],
    ] {
        let (ok, code, out, err) = bit_in(&h, &dir, flags);
        assert!(ok, "{flags:?} exit {code}: {out}{err}");
    }
    assert!(
        dir.join(".bit").is_dir(),
        "the local scope is written again after --reset-scope"
    );
}

/// A generator env on the case's registry (`@ci/envs.gen-env`, the package of `ci.envs/gen-env`): a `*.bit-env.js`
/// whose `generators()` has one template, `ci-module`.
fn publish_gen_env(reg: &NpmRegistry, h: &Helper) {
    let env = Package::new("@ci/envs.gen-env", "1.0.0")
        .manifest(json!({ "main": "dist/gen-env.bit-env.js", "componentId": { "scope": "ci.envs", "name": "gen-env", "version": "1.0.0" } }))
        .file(
            "dist/gen-env.bit-env.js",
            r#"class GenEnv {
  constructor() { this.name = 'gen-env'; }
  generators() {
    return [{
      name: 'ci-module',
      description: 'a module, from the stand-in generator env',
      generateFiles: (ctx) => [
        { relativePath: 'index.js', content: `export * from './${ctx.name}.js';\n`, isMain: true },
        { relativePath: `${ctx.name}.js`, content: `export const ${ctx.namePascalCase || 'x'} = 1;\n` },
      ],
    }];
  }
}
module.exports = GenEnv;
"#,
        );
    reg.publish(h, &env);
}

#[test]
fn init_generator_then_install_templates_and_create() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    publish_gen_env(&reg, &h);
    let dir = h.root.join("gen-ws");
    let (ok, _, out, err) = bit_in(
        &h,
        &dir,
        &[
            "init",
            "--default-scope=acme.demo",
            "--name=gen-ws",
            "--generator=ci.envs/gen-env",
        ],
    );
    assert!(ok, "{out}{err}");
    assert_eq!(
        ws_config(&dir)["teambit.generator/generator"]["envs"],
        json!(["ci.envs/gen-env"])
    );
    // install installs the generator env (legacy: added to the root policy, workspace.jsonc unchanged)
    let (ok, _, out, err) = bit_in(&h, &dir, &["install"]);
    assert!(ok, "{out}{err}");
    assert!(
        dir.join("node_modules/@ci/envs.gen-env/dist/gen-env.bit-env.js")
            .is_file(),
        "the generator env isn't installed:\n{out}{err}"
    );
    assert_eq!(
        ws_config(&dir)["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"],
        json!({})
    );
    // templates lists its templates, grouped under the env (legacy listEnvComponentTemplateDescriptors)
    let (ok, _, out, err) = bit_in(&h, &dir, &["templates", "--json"]);
    assert!(ok, "{out}{err}");
    let list: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}{err}"));
    let t = list
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "ci-module")
        .unwrap_or_else(|| panic!("{list}"));
    assert_eq!(t["aspectId"], "ci.envs/gen-env", "{t}");
    let (ok, _, text, err) = bit_in(&h, &dir, &["templates"]);
    assert!(
        ok && text.contains("ci-module") && text.contains("gen-env"),
        "{text}{err}"
    );
    // create uses it
    let (ok, _, out, err) = bit_in(&h, &dir, &["create", "ci-module", "my-mod"]);
    assert!(ok, "{out}{err}");
    assert!(
        dir.join("demo/my-mod/index.js").is_file() && dir.join("demo/my-mod/my-mod.js").is_file(),
        "{out}{err}"
    );
    let bitmap = fs::read_to_string(dir.join(".bitmap")).unwrap();
    assert!(bitmap.contains("\"my-mod\""), "{bitmap}");
}

#[test]
fn templates_installs_a_missing_generator_env_and_skips_one_that_cant_load() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    publish_gen_env(&reg, &h);
    let dir = h.root.join("gen-missing");
    // ci.envs/nope isn't on the registry
    let (ok, _, out, err) = bit_in(
        &h,
        &dir,
        &[
            "init",
            "--default-scope=acme.demo",
            "--generator=ci.envs/gen-env",
        ],
    );
    assert!(ok, "{out}{err}");
    // templates without an install first: the env is installed for it (legacy loads it, importing what's missing)
    let (ok, _, out, err) = bit_in(&h, &dir, &["templates", "--json"]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("\"ci-module\""), "{out}{err}");
    // an env that can't load: legacy's warning, the others' templates still listed, exit 0
    let mut v = ws_config(&dir);
    v["teambit.generator/generator"]["envs"] = json!(["ci.envs/gen-env", "ci.envs/not-a-package"]);
    fs::write(
        dir.join("workspace.jsonc"),
        serde_json::to_string_pretty(&v).unwrap(),
    )
    .unwrap();
    let (ok, code, out, err) = bit_in(&h, &dir, &["templates", "--json"]);
    assert!(ok, "exit {code}: {out}{err}");
    assert!(out.contains("\"ci-module\""), "{out}{err}");
    assert!(
        err.contains("Bit received an error loading \"ci.envs/not-a-package\""),
        "{err}"
    );
}

/// A generator env as the real ones are (bitdev.react/react-env): its `*.bit-env.js` requires its tester, an ES module
/// importing one of Bit's core aspects it doesn't declare (`import … from '@teambit/workspace'`, as
/// @teambit/vite.vitest-tester does). `@ci/envs.esm-env`, the package of `ci.envs/esm-env`, with a template
/// (`esm-module`) and a starter (`esm-starter`) whose workspace.jsonc names the env from the starter's
/// `aspectComponent`, as bitdev.react's starters do.
fn publish_esm_env(reg: &NpmRegistry, h: &Helper) {
    let tester = Package::new("@ci/envs.esm-tester", "1.0.0").manifest(json!({ "type": "module", "main": "index.js" })).file(
        "index.js",
        "import { WorkspaceAspect } from '@teambit/workspace';\nexport const workspaceAspectId = WorkspaceAspect.id;\n",
    );
    reg.publish(h, &tester);
    let env = Package::new("@ci/envs.esm-env", "1.0.0")
        .manifest(json!({
            "main": "dist/esm-env.bit-env.js",
            "dependencies": { "@ci/envs.esm-tester": "1.0.0" },
            "componentId": { "scope": "ci.envs", "name": "esm-env", "version": "1.0.0" }
        }))
        .file(
            "dist/esm-env.bit-env.js",
            r#"const { workspaceAspectId } = require('@ci/envs.esm-tester');
class EsmEnv {
  constructor() { this.name = 'esm-env'; this.tester = workspaceAspectId; }
  generators() {
    return [{
      name: 'esm-module',
      description: 'a module, from an env whose tester imports @teambit/workspace',
      generateFiles: (ctx) => [{ relativePath: 'index.js', content: `export const ${ctx.nameCamelCase} = '${workspaceAspectId}';\n`, isMain: true }],
    }];
  }
  starters() {
    return [{
      name: 'esm-starter',
      description: 'a workspace, from an env whose tester imports @teambit/workspace',
      generateFiles: ({ name, defaultScope, aspectComponent }) => {
        if (!aspectComponent) throw new Error('env is required when aspectComponent is not provided');
        const config = {
          'teambit.workspace/workspace': { name, defaultScope },
          'teambit.generator/generator': { envs: [aspectComponent.id.toStringWithoutVersion()] },
        };
        return [
          { relativePath: 'workspace.jsonc', content: JSON.stringify(config, null, 2) + '\n' },
          { relativePath: 'env-version.txt', content: aspectComponent.id.version },
        ];
      },
    }];
  }
}
module.exports = EsmEnv;
"#,
        );
    reg.publish(h, &env);
}

/// `init --generator <env>` then `create <its template>`, the env's tester importing `@teambit/workspace`: Bit's core
/// aspects resolve from Bit's runtime when bitx loads the env (legacy loads envs inside Bit, which has them), also
/// where the workspace has no link to them (an install made before the runtime was there leaves them pending).
#[test]
fn create_from_a_generator_env_importing_bits_core_aspects() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    publish_esm_env(&reg, &h);
    let dir = h.root.join("esm-ws");
    let (ok, _, out, err) = bit_in(
        &h,
        &dir,
        &[
            "init",
            "--default-scope=acme.demo",
            "--name=esm-ws",
            "--generator=ci.envs/esm-env",
        ],
    );
    assert!(ok, "{out}{err}");
    let (ok, _, out, err) = bit_in(&h, &dir, &["install"]);
    assert!(ok, "{out}{err}");
    // (the workspace's links to the runtime's core aspects not there: only the runtime has @teambit/workspace)
    let link = dir.join("node_modules/@teambit/workspace");
    if fs::symlink_metadata(&link).is_ok() {
        fs::remove_file(&link)
            .or_else(|_| fs::remove_dir_all(&link))
            .unwrap();
    }
    let (ok, _, out, err) = bit_in(&h, &dir, &["templates", "--json"]);
    assert!(ok && out.contains("\"esm-module\""), "{out}{err}");
    assert!(!err.contains("Cannot find package"), "{err}");
    let (ok, _, out, err) = bit_in(&h, &dir, &["create", "esm-module", "my-mod"]);
    assert!(ok, "{out}{err}");
    // the template ran with the env loaded: its tester's import resolved to the runtime's WorkspaceAspect
    assert_eq!(
        fs::read_to_string(dir.join("demo/my-mod/index.js")).unwrap(),
        "export const myMod = 'teambit.workspace/workspace';\n"
    );
    // --aspect names the env with or without its version (legacy findTemplateByAspectIdAndName)
    for aspect in ["ci.envs/esm-env", "ci.envs/esm-env@1.0.0"] {
        let name = format!(
            "by-aspect-{}",
            if aspect.contains('@') {
                "versioned"
            } else {
                "plain"
            }
        );
        let (ok, _, out, err) = bit_in(
            &h,
            &dir,
            &["create", "esm-module", &name, "--aspect", aspect],
        );
        assert!(ok, "--aspect {aspect}: {out}{err}");
    }
    let (ok, _, out, err) = bit_in(
        &h,
        &dir,
        &["templates", "--aspect", "ci.envs/esm-env@1.0.0", "--json"],
    );
    assert!(ok && out.contains("\"esm-module\""), "{out}{err}");
}

/// `new <starter> --env <env-id>` (Bit Cloud's starter workspaces) with an env that isn't one of Bit's core aspects:
/// legacy imports the env (findWorkspaceTemplateInGlobalScope) and runs its own starter, the env's component as the
/// starter's `aspectComponent`; with or without a version, `--env` or `--aspect`. `templates --aspect` outside a
/// workspace lists the core starters, every one of them, as legacy's (no host to load an env from there).
#[test]
fn new_with_the_env_of_its_starter() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    publish_esm_env(&reg, &h);
    for (dir, flag) in [
        ("by-env", "--env=ci.envs/esm-env"),
        ("by-aspect", "--aspect=ci.envs/esm-env@1.0.0"),
    ] {
        let dir = h.root.join(dir);
        let (ok, code, out, err) = bit_in(
            &h,
            &dir,
            &[
                "new",
                "esm-starter",
                "acme",
                "--default-scope=acme.demo",
                flag,
                "--skip-git",
                "--current-dir",
            ],
        );
        assert!(ok, "{flag}: exit {code}: {out}{err}");
        let v = ws_config(&dir);
        assert_eq!(
            v["teambit.generator/generator"]["envs"],
            json!(["ci.envs/esm-env"]),
            "{flag}: {v}"
        );
        assert_eq!(
            fs::read_to_string(dir.join("env-version.txt")).unwrap(),
            "1.0.0",
            "{flag}"
        );
        assert_eq!(
            v["teambit.workspace/workspace"]["defaultScope"], "acme.demo",
            "{flag}: {v}"
        );
    }
    // a starter the env doesn't have: legacy's not found
    let (ok, _, out, err) = bit_in(
        &h,
        &h.root.join("none"),
        &[
            "new",
            "no-such-starter",
            "acme",
            "--env=ci.envs/esm-env",
            "--skip-git",
            "--current-dir",
        ],
    );
    assert!(
        !ok && format!("{out}{err}").contains("template \"no-such-starter\" was not found"),
        "{out}{err}"
    );
    let outside = h.root.join("outside");
    let (ok, _, all, err) = bit_in(&h, &outside, &["templates", "--json"]);
    assert!(ok, "{all}{err}");
    let (ok, _, filtered, err) = bit_in(
        &h,
        &outside,
        &["templates", "--aspect", "bitdev.react/react-env", "--json"],
    );
    assert!(ok, "{filtered}{err}");
    let names = |s: &str| -> Vec<String> {
        serde_json::from_str::<Value>(s)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert!(names(&all).contains(&"react".to_string()), "{all}");
    assert_eq!(names(&filtered), names(&all));
}

/// The two commands Bit Cloud runs first in a new workspace, with the real React env (bitdev.react/react-env, from
/// bit.cloud): `init --generator` then `create react-app`, and `new react --env`. Legacy 2.2.164 creates both
/// (the app at acme/acme-website on bitdev.react/react-env; the starter's six components).
#[test]
#[ignore = "needs: bit.cloud (bitdev.react/react-env and its packages): run with BITX_BIT_CLOUD=on and --ignored"]
fn platform_create_and_new_with_the_real_react_env() {
    let h = Helper::new();
    let blank = h.root.join("blank");
    let (ok, _, out, err) = bit_in(
        &h,
        &blank,
        &[
            "init",
            "--default-scope=teambit.acme",
            "--name=acme",
            "--generator=bitdev.react/react-env",
        ],
    );
    assert!(ok, "{out}{err}");
    let (ok, code, out, err) = bit_in(
        &h,
        &blank,
        &[
            "create",
            "react-app",
            "acme-website",
            "--scope",
            "teambit.acme",
        ],
    );
    assert!(ok, "exit {code}: {out}{err}");
    let bitmap: Value = serde_json::from_str(
        &fs::read_to_string(blank.join(".bitmap"))
            .unwrap()
            .lines()
            .filter(|l| {
                !l.trim_start().starts_with("//")
                    && !l.trim_start().starts_with("/*")
                    && !l.trim_start().starts_with('*')
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    assert_eq!(
        bitmap["acme-website"]["rootDir"], "acme/acme-website",
        "{bitmap}"
    );
    assert_eq!(
        bitmap["acme-website"]["config"]["teambit.envs/envs"]["env"], "bitdev.react/react-env",
        "{bitmap}"
    );
    let starter = h.root.join("starter");
    let (ok, code, out, err) = bit_in(
        &h,
        &starter,
        &[
            "new",
            "react",
            "acme",
            "--default-scope=teambit.acme",
            "--env=bitdev.react/react-env",
            "--skip-git",
            "--current-dir",
        ],
    );
    assert!(ok, "exit {code}: {out}{err}");
    let bitmap = fs::read_to_string(starter.join(".bitmap")).unwrap();
    assert_eq!(bitmap.matches("\"rootDir\"").count(), 6, "{bitmap}");
    assert_eq!(
        ws_config(&starter)["teambit.generator/generator"]["envs"],
        json!(["bitdev.react/react-env", "bitdev.node/node-env"])
    );
}

#[test]
fn platform_new_invocation_parses_as_legacys() {
    let h = Helper::new();
    let empty = h.root.join("empty");
    // `--env` is `--aspect` (legacy: options.aspect ?? options.env ?? options.template); `--agent` takes no value
    let (ok, code, out, err) = bit_in(
        &h,
        &empty,
        &[
            "new",
            "react-workspace",
            "My Workspace",
            "--default-scope=acme.demo",
            "--env=acme.envs/my-env",
            "--agent",
            "--load-from",
            "/non/exist/workspace",
        ],
    );
    assert!(!ok && code != 2, "a usage error (exit {code}): {out}{err}");
    assert!(
        format!("{out}{err}").contains("\"/non/exist/workspace\" is not a valid Bit workspace"),
        "{out}{err}"
    );
}

/// comp1 with `comp1.spec.js` (a passing and, with `failing`, a failing test) and comp2 without specs, on the default
/// env's Jest - legacy's fixture.
fn with_specs(failing: bool) -> Helper {
    let h = Helper::new();
    h.populate(2);
    let mut spec = String::from("it('passes', () => { expect(1).toBe(1); });\n");
    if failing {
        spec.push_str("it('fails', () => { expect(1).toBe(2); });\n");
    }
    spec.push_str("describe('outer', () => { describe('inner', () => { it.skip('skipped', () => {}); }); });\n");
    h.write("comp1/comp1.spec.js", &spec);
    h
}

#[test]
fn test_json_has_legacys_shape_and_exit_code() {
    let h = with_specs(true);
    let r = h.run("test comp1 --json");
    assert!(!r.ok, "a failing test exits 1: {}", r.out);
    let v: Value = serde_json::from_str(
        &h.command("test comp1 --json")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap(),
    )
    .unwrap_or_else(|e| panic!("not JSON ({e}): {}", r.out));
    let envs = v.as_array().unwrap();
    assert_eq!(envs.len(), 1, "{v}");
    assert_eq!(
        envs[0].as_object().unwrap().keys().collect::<Vec<_>>(),
        vec!["data"],
        "{v}"
    );
    let data = &envs[0]["data"];
    let comps = data["components"].as_array().unwrap();
    assert_eq!(comps.len(), 1, "comp2 has no tests: {v}");
    let c = &comps[0];
    assert!(c["componentId"].as_str().unwrap().ends_with("comp1"), "{c}");
    let mut keys: Vec<&String> = c["results"].as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        vec!["coverage", "start", "success", "testFiles"],
        "{c}"
    );
    assert_eq!(c["results"]["success"], false);
    assert!(c["results"]["start"].is_u64(), "{c}");
    assert_eq!(
        c["results"]["coverage"]["total"]["lines"],
        json!({ "total": 0, "covered": 0, "skipped": 0, "pct": 0 })
    );
    let f = &c["results"]["testFiles"][0];
    assert_eq!(f["file"], "comp1.spec.js");
    assert_eq!(
        (
            f["pass"].as_u64(),
            f["failed"].as_u64(),
            f["pending"].as_u64()
        ),
        (Some(1), Some(1), Some(1)),
        "{f}"
    );
    assert!(f["duration"].is_number() && f["slow"].is_boolean(), "{f}");
    let tests = f["tests"].as_array().unwrap();
    let passed = tests.iter().find(|t| t["name"] == "passes").unwrap();
    assert_eq!(passed["ancestor"], json!([]));
    assert_eq!(passed["status"], "passed");
    assert!(
        passed.get("failureErrOrStr").is_none() && passed.get("error").is_none(),
        "{passed}"
    );
    let failed = tests.iter().find(|t| t["name"] == "fails").unwrap();
    assert_eq!(failed["status"], "failed");
    let msg = failed["failureErrOrStr"].as_str().unwrap();
    assert!(
        msg.starts_with("  ● fails") && msg.contains("Expected: 2") && msg.contains("Received: 1"),
        "{msg}"
    );
    let skipped = tests.iter().find(|t| t["name"] == "skipped").unwrap();
    assert_eq!(skipped["ancestor"], json!(["outer", "inner"]));
    assert_eq!(skipped["status"], "pending");
    // a failure is an error of its component (legacy's JestError, serialized as {}) and of the env's run
    assert_eq!(c["errors"], json!([{}]));
    assert_eq!(data["errors"], json!([{}]));
}

#[test]
fn test_json_passing_nothing_to_test_and_summary() {
    let h = with_specs(false);
    let r = h.run("test comp1 --json");
    assert!(r.ok, "{}", r.out);
    let out = h.command("test comp1 --json").output().unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        v[0]["data"]["components"][0]["results"]["success"], true,
        "{v}"
    );
    assert_eq!(v[0]["data"]["components"][0]["errors"], json!([]));
    assert_eq!(v[0]["data"]["errors"], json!([]));
    // --summary --json: legacy's aggregated totals (comp2 selected, without tests)
    let out = h
        .command("test --unmodified --json --summary")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        s["totals"],
        json!({ "totalComponents": 2, "tested": 1, "withoutTests": 1, "affectedByEnvError": 0, "testsPassed": 1, "testsFailed": 0, "testsPending": 1 }),
        "{s}"
    );
    assert!(
        s["componentsWithTests"][0]["id"]
            .as_str()
            .unwrap()
            .ends_with("comp1")
            && s["componentsWithTests"][0]["hasError"] == false,
        "{s}"
    );
    assert!(
        s["componentsWithoutTests"][0]
            .as_str()
            .unwrap()
            .ends_with("comp2"),
        "{s}"
    );
    assert_eq!(
        (
            s["componentsAffectedByEnvError"].clone(),
            s["envErrors"].clone()
        ),
        (json!([]), json!([]))
    );
    // nothing to test: `[]`, exit 0
    let out = h.command("test comp2 --json").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!([])
    );
}

/// `templates --json` has an env template's `installMissingDependencies` when the template sets it (legacy spreads the
/// env's template object into each entry), and no such key when it doesn't
#[test]
fn templates_json_has_install_missing_dependencies() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    let env = Package::new("@ci/envs.gen-env", "1.0.0")
        .manifest(json!({ "main": "dist/gen-env.bit-env.js", "componentId": { "scope": "ci.envs", "name": "gen-env", "version": "1.0.0" } }))
        .file(
            "dist/gen-env.bit-env.js",
            r#"const files = (ctx) => [{ relativePath: 'index.js', content: 'module.exports = 1;\n', isMain: true }];
class GenEnv {
  constructor() { this.name = 'gen-env'; }
  generators() {
    return [
      { name: 'with-install', description: 'installs', installMissingDependencies: true, generateFiles: files },
      { name: 'without-install', description: 'leaves them', installMissingDependencies: false, generateFiles: files },
      { name: 'unset', description: 'says nothing', generateFiles: files },
    ];
  }
}
module.exports = GenEnv;
"#,
        );
    reg.publish(&h, &env);
    let dir = h.root.join("gen-ws");
    let (ok, _, out, err) = bit_in(
        &h,
        &dir,
        &[
            "init",
            "--default-scope=acme.demo",
            "--name=gen-ws",
            "--generator=ci.envs/gen-env",
        ],
    );
    assert!(ok, "{out}{err}");
    let (ok, _, out, err) = bit_in(&h, &dir, &["install"]);
    assert!(ok, "{out}{err}");
    let (ok, _, out, err) = bit_in(&h, &dir, &["templates", "--json"]);
    assert!(ok, "{out}{err}");
    let list: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}{err}"));
    let of = |name: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{list}"))
    };
    assert_eq!(
        of("with-install")["installMissingDependencies"],
        true,
        "{list}"
    );
    assert_eq!(
        of("without-install")["installMissingDependencies"],
        false,
        "{list}"
    );
    assert!(
        of("unset").get("installMissingDependencies").is_none(),
        "{list}"
    );
}
