//! `--build` runs legacy's whole build pipeline: the env's own tasks (a stand-in env, offline: a pre-build task at
//! `location: start` and a custom task writing an artifact, failing a component whose source says FAIL) among Bit's
//! core tasks, in legacy's order, their artifacts stored in the new versions. And the parity check: the same build
//! with every task run by its own code (`BITX_BUILD_RUNTIME_ONLY=1`, legacy's builder end to end) records the same
//! pipeline and artifacts as bitx's (whose ExtractSchema is native).

use crate::common;

use common::*;
use std::process::Command;

const R: &str = "pipe-scope";
const ENV: &str = "stand-in-env";

const STAND_IN_ENV: &str = r#"import * as fs from 'fs';
import * as path from 'path';

const ASPECT = 'pipe-scope/stand-in-env';

/** runs first (location start); its pre-build marks each capsule before any task runs */
class Prepare {
  readonly aspectId = ASPECT;
  readonly name = 'Prepare';
  readonly description = 'prepares the capsules';
  readonly location = 'start';
  async preBuild(context: any) {
    for (const c of context.capsuleNetwork.seedersCapsules) fs.writeFileSync(path.join(c.path, '.pre-build'), 'yes');
  }
  async execute(context: any) {
    return { componentsResults: context.capsuleNetwork.seedersCapsules.map((c: any) => ({ component: c.component })) };
  }
}

/** writes an artifact per component (saying whether the pre-build ran first); fails a component whose source says FAIL */
class WriteArtifact {
  readonly aspectId = ASPECT;
  readonly name = 'WriteArtifact';
  readonly description = 'writes the stand-in artifact';
  async execute(context: any) {
    const componentsResults = context.capsuleNetwork.seedersCapsules.map((c: any) => {
      const src = fs.readFileSync(path.join(c.path, 'index.js'), 'utf8');
      if (src.includes('FAIL')) return { component: c.component, errors: [new Error(`stand-in failure in ${c.component.id.toStringWithoutVersion()}`)] };
      const pre = fs.existsSync(path.join(c.path, '.pre-build'));
      fs.mkdirSync(path.join(c.path, 'artifacts', 'stand-in'), { recursive: true });
      fs.writeFileSync(path.join(c.path, 'artifacts', 'stand-in', 'out.txt'), `built ${c.component.id.toStringWithoutVersion()} pre-build:${pre}`);
      return { component: c.component };
    });
    return { componentsResults, artifacts: [{ name: 'stand-in', globPatterns: ['artifacts/stand-in/**'] }] };
  }
}

export class StandInEnv {
  name = 'stand-in-env';
  build() {
    return { compute: () => [new Prepare(), new WriteArtifact()] };
  }
}

export default new StandInEnv();
"#;

/// A workspace with the stand-in env (compiled, installed) and comp1 -> comp2 on it.
fn stand_in_ws() -> Helper {
    let h = Helper::with_remote(R);
    h.write(&format!("{ENV}/{ENV}.bit-env.ts"), STAND_IN_ENV);
    h.write(
        &format!("{ENV}/index.ts"),
        "export { StandInEnv } from './stand-in-env.bit-env';\n",
    );
    h.bit(&format!("add {ENV}"));
    h.bit(&format!("env set {ENV} teambit.envs/env"));
    h.populate_in(R, 2);
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set comp1 {R}/{ENV}"));
    h.bit(&format!("env set comp2 {R}/{ENV}"));
    h.bit("install");
    h
}

/// The builder data of a component's latest version.
fn builder_data(h: &Helper, id: &str) -> Value {
    let v = h.json(&format!("cat-component {id}@latest"));
    v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.pipelines/builder")
        .map(|e| e["data"].clone())
        .unwrap_or_else(|| panic!("no builder data: {v}"))
}

fn task_ids(data: &Value) -> Vec<String> {
    data["pipeline"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            format!(
                "{}:{}",
                t["taskId"].as_str().unwrap(),
                t["taskName"].as_str().unwrap()
            )
        })
        .collect()
}

/// (task, artifact name, its files) of each artifact
fn artifacts(data: &Value) -> Vec<(String, String, Vec<String>)> {
    data["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            let files = a["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["relativePath"].as_str().unwrap().to_string())
                .collect();
            (
                format!(
                    "{}:{}",
                    a["task"]["id"].as_str().unwrap(),
                    a["task"]["name"].as_str().unwrap()
                ),
                a["name"].as_str().unwrap().to_string(),
                files,
            )
        })
        .collect()
}

#[test]
fn the_envs_own_tasks_run_in_legacys_order_and_their_artifacts_are_stored() {
    let h = stand_in_ws();
    let out = h.bit("snap --build -m built");
    // legacy's order: the start task before the env's middle tasks, Bit's end tasks (schema, pack) after
    let at = |s: &str| {
        out.find(s)
            .unwrap_or_else(|| panic!("{s} didn't run: {out}"))
    };
    assert!(
        at("[Stand In Env: Prepare]") < at("[Stand In Env: WriteArtifact]"),
        "{out}"
    );
    assert!(
        at("[Stand In Env: WriteArtifact]") < at("[Schema: ExtractSchema]")
            && at("[Schema: ExtractSchema]") < at("[Pkg: PackComponents]"),
        "{out}"
    );
    let data = builder_data(&h, &format!("{R}/comp1"));
    let tasks = task_ids(&data);
    let pos = |t: &str| {
        tasks
            .iter()
            .position(|x| x == t)
            .unwrap_or_else(|| panic!("{t} isn't in the pipeline report: {tasks:?}"))
    };
    assert!(
        pos(&format!("{R}/{ENV}:Prepare")) < pos(&format!("{R}/{ENV}:WriteArtifact")),
        "{tasks:?}"
    );
    assert!(
        pos(&format!("{R}/{ENV}:WriteArtifact")) < pos("teambit.pkg/pkg:PackComponents"),
        "{tasks:?}"
    );
    // the custom artifact, stored: its file is an object of the version, its content written after the pre-build
    let mine = artifacts(&data)
        .into_iter()
        .find(|(t, ..)| t == &format!("{R}/{ENV}:WriteArtifact"))
        .unwrap_or_else(|| panic!("{data}"));
    assert_eq!(
        (mine.1.as_str(), mine.2.clone()),
        ("stand-in", vec!["artifacts/stand-in/out.txt".to_string()]),
        "{data}"
    );
    let dir = h.root.join("saved");
    h.bit(&format!(
        "artifacts {R}/comp1 --aspect {R}/{ENV} --out-dir {}",
        dir.display()
    ));
    let saved = std::fs::read_to_string(
        dir.join(format!("{R}_comp1"))
            .join("artifacts/stand-in/out.txt"),
    )
    .unwrap();
    assert_eq!(saved, format!("built {R}/comp1 pre-build:true"));
    assert_eq!(
        h.json(&format!("cat-component {R}/comp1@latest"))["buildStatus"],
        "succeed"
    );
}

#[test]
fn skip_tasks_leaves_a_task_out() {
    let h = stand_in_ws();
    let out = h.bit("snap --build --skip-tasks WriteArtifact -m built");
    assert!(
        !out.contains("WriteArtifact") && out.contains("[Stand In Env: Prepare]"),
        "{out}"
    );
    let tasks = task_ids(&builder_data(&h, &format!("{R}/comp1")));
    assert!(
        !tasks.iter().any(|t| t.ends_with(":WriteArtifact")),
        "{tasks:?}"
    );
}

// ---------------------------------------------------------------- ci pr --build with a failing custom task

fn git(h: &Helper, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .env_remove("GITHUB_HEAD_REF")
        .env_remove("CIRCLE_BRANCH")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The stand-in workspace tagged, exported and pushed, then a branch whose commit makes comp1's custom task fail.
fn failing_branch() -> Helper {
    let h = stand_in_ws();
    h.bit("tag -m initial");
    h.bit("export");
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    let origin = h.root.join("origin.git");
    Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .output()
        .unwrap();
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "initial"]);
    git(&h, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&h, &["push", "-q", "-u", "origin", "main"]);
    git(&h, &["checkout", "-q", "-b", "feature/fails"]);
    h.write("comp1/index.js", "// FAIL\nconst comp2 = require('@pipe-scope/comp2');\nmodule.exports = () => 'comp1 and ' + comp2();\n");
    git(&h, &["commit", "-q", "-am", "feat: fails the custom task"]);
    h
}

fn remote_lanes(h: &Helper) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(h.root.join(R).join("index.json")) else {
        return Vec::new();
    };
    let v: Value = serde_json::from_str(&text).unwrap();
    v["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["id"]["name"].as_str().map(String::from))
        .collect()
}

#[test]
fn a_failing_custom_task_fails_ci_pr_build_with_a_rollback_and_skip_tasks_skips_it() {
    let h = failing_branch();
    let r = h.run("ci pr --build");
    assert!(!r.ok, "the failing task fails the run:\n{}", r.out);
    assert!(
        r.out
            .contains(&format!("Failed task 1: \"{R}/{ENV}:WriteArtifact\""))
            && r.out.contains(&format!("stand-in failure in {R}/comp1")),
        "{}",
        r.out
    );
    assert!(
        r.out.contains("Rolling Back") && r.out.contains("workspace restored"),
        "{}",
        r.out
    );
    assert!(remote_lanes(&h).is_empty(), "nothing exported");
    assert!(
        h.json("status")["modifiedComponents"]
            .to_string()
            .contains("comp1"),
        "the snap was reset: comp1 is modified again"
    );

    let r = h.run("ci pr --build --skip-tasks WriteArtifact");
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("WriteArtifact"), "{}", r.out);
    assert_eq!(remote_lanes(&h), vec!["feature-fails"]);
}

// ---------------------------------------------------------------- parity with legacy's builder

/// `bit <line>` with extra environment variables.
fn run_with(h: &Helper, line: &str, env: &[(&str, &str)]) -> String {
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .args(line.split_whitespace())
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env_remove("BITX_DEBUG");
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "bit {line} failed:\n{text}");
    text
}

/// The same component built by bitx (native ExtractSchema) and by legacy's builder alone records the same pipeline
/// report (tasks, order, errors) and artifacts (task, name, files): for a core env (node) and a custom env with its
/// own tasks.
fn assert_parity(setup: fn() -> Helper, ids: &[&str]) {
    let (a, b) = (setup(), setup());
    run_with(&a, "snap --build -m built", &[]);
    run_with(
        &b,
        "snap --build -m built",
        &[("BITX_BUILD_RUNTIME_ONLY", "1")],
    );
    for id in ids {
        let (da, db) = (builder_data(&a, id), builder_data(&b, id));
        assert_eq!(task_ids(&da), task_ids(&db), "{id}: the pipelines differ");
        let errors = |d: &Value| {
            d["pipeline"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["errors"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(errors(&da), errors(&db), "{id}: the tasks' errors differ");
        // (the tarball's name has the snap's hash, each workspace's own)
        let unhashed = |d: &Value| {
            artifacts(d)
                .into_iter()
                .map(|(t, n, f)| {
                    (
                        t,
                        n,
                        f.into_iter()
                            .map(|p| without_hashes(&p))
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(unhashed(&da), unhashed(&db), "{id}: the artifacts differ");
        let aspects = |d: &Value| {
            d["aspectsData"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["aspectId"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(aspects(&da), aspects(&db), "{id}: the aspectsData differ");
    }
}

/// `p` with each 40-hex run as `<hash>`.
fn without_hashes(p: &str) -> String {
    let (mut out, mut run) = (String::new(), String::new());
    for c in p.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_hexdigit() {
            run.push(c);
            continue;
        }
        out.push_str(if run.len() == 40 { "<hash>" } else { &run });
        run.clear();
        out.push(c);
    }
    out.pop();
    out
}

fn node_ws() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.write(
        "comp2/comp2.spec.js",
        "describe('comp2', () => { it('passes', () => { expect(1).toBe(1); }); });\n",
    );
    h
}

/// A built version as legacy's tag writes it: the schema's JSDoc tags in legacy's shapes (`@param` a
/// PropertyLikeTagSchema "parameter" with its name, `@returns` a ReturnTagSchema "return"), the packed package.json
/// without what only the workspace link has (`exported`, `source`) and without `types` (RemoveTypesProp), and the package.json only in the pkg task's
/// aspectsData - the pkg aspect's own data unchanged by the build.
#[test]
fn a_built_version_records_what_legacys_build_does() {
    let h = Helper::with_remote(R);
    h.write("trim/index.ts", "/**\n * trims the text\n * @param text the text to trim\n * @returns the trimmed text\n */\nexport function trim(text: string): string {\n  return text.trim();\n}\n");
    h.bit("add trim");
    h.bit("install");
    run_with(&h, "snap --build -m built", &[]);
    let id = format!("{R}/trim");

    let dir = h.root.join("saved");
    h.bit(&format!(
        "artifacts {id} --aspect teambit.semantics/schema --out-dir {}",
        dir.display()
    ));
    let schema =
        std::fs::read_to_string(dir.join(format!("{R}_trim")).join("artifacts/schema.json"))
            .unwrap();
    let schema: Value = serde_json::from_str(&schema).unwrap();
    let tags = |v: &Value| -> Option<Value> {
        fn find(v: &Value) -> Option<Value> {
            match v {
                Value::Object(m) if m.get("__schema") == Some(&Value::from("DocSchema")) => {
                    m.get("tags").cloned()
                }
                Value::Object(m) => m.values().find_map(find),
                Value::Array(a) => a.iter().find_map(find),
                _ => None,
            }
        }
        find(v)
    };
    let tags = tags(&schema).unwrap_or_else(|| panic!("no JSDoc tags in the schema: {schema}"));
    let shape: Vec<(String, String, Option<String>)> = tags
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["__schema"].as_str().unwrap().to_string(),
                t["tagName"].as_str().unwrap().to_string(),
                t["name"].as_str().map(String::from),
            )
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            (
                "PropertyLikeTagSchema".into(),
                "parameter".into(),
                Some("text".into())
            ),
            ("ReturnTagSchema".into(), "return".into(), None)
        ],
        "{tags}"
    );

    let v = h.json(&format!("cat-component {id}@latest"));
    let pkg = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.pkg/pkg")
        .cloned()
        .unwrap_or(Value::Null);
    assert!(
        pkg["data"].get("pkgJson").is_none(),
        "the build put a pkgJson in the pkg aspect's data: {pkg}"
    );
    let data = builder_data(&h, &id);
    let pj = data["aspectsData"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["aspectId"] == "teambit.pkg/pkg")
        .map(|a| a["data"]["pkgJson"].clone())
        .unwrap_or_else(|| panic!("no pkg aspectsData: {data}"));
    assert_eq!(pj["name"], format!("@{R}/trim"), "{pj}");
    for k in ["exported", "source", "_bit_local"] {
        assert!(
            pj.get(k).is_none(),
            "the packed package.json has the workspace link's {k}: {pj}"
        );
    }
    // legacy's RemoveTypesProp runs before the pack: no `types` (the env's `{main}.ts`), as Ripple publishes it
    assert!(
        pj.get("types").is_none() && pj["main"].is_string(),
        "the packed package.json has `types`: {pj}"
    );
}

/// A snap to a directory scope without `--build` is still built and packed (bitx's own compile and pack, nothing else
/// builds it): its package has no top-level `types` either - legacy's RemoveTypesProp runs before every snap and tag
/// pack, whatever the component's own `packageJson` config sets `types` to - and keeps the `exports` map's.
#[test]
fn a_package_packed_without_the_pipeline_has_no_types_as_ripples() {
    let h = Helper::with_remote(R);
    h.write(
        "trim/index.ts",
        "export function trim(text: string): string {\n  return text.trim();\n}\n",
    );
    h.bit("add trim");
    let exports = json!({ ".": { "types": "./dist/index.d.ts", "default": "./dist/index.js" } });
    let text = h.read(".bitmap");
    let header = text[..text.find('{').unwrap()].to_string();
    let mut bitmap = h.bitmap();
    bitmap["trim"]["config"] = json!({ "teambit.pkg/pkg": { "packageJson": { "types": "dist/index.d.ts", "exports": exports } } });
    h.write(
        ".bitmap",
        &format!("{header}{}", serde_json::to_string_pretty(&bitmap).unwrap()),
    );
    h.bit("install");
    let out = run_with(&h, "snap -m packed", &[]);
    let id = format!("{R}/trim");
    let data = builder_data(&h, &id);
    let pj = data["aspectsData"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["aspectId"] == "teambit.pkg/pkg")
        .map(|a| a["data"]["pkgJson"].clone())
        .unwrap_or_else(|| panic!("not packed: {out}\n{data}"));
    assert!(
        pj.get("types").is_none() && pj["main"].is_string(),
        "the packed package.json has `types`: {pj}"
    );
    assert_eq!(pj["exports"], exports, "{pj}");
}

#[test]
fn parity_with_legacys_builder_on_a_core_env() {
    assert_parity(node_ws, &[&format!("{R}/comp1"), &format!("{R}/comp2")]);
}

#[test]
fn parity_with_legacys_builder_on_a_custom_env() {
    assert_parity(stand_in_ws, &[&format!("{R}/comp1"), &format!("{R}/comp2")]);
}

/// The build pipeline loads the workspace through Bit's runtime too, so it reads Bit's dependencies cache as `bitx run`
/// does. An entry another Bit version wrote with one of the runtime's core aspects as a component dependency
/// (teambit.dependencies/yarn, which Bit 2.3 no longer has as a core aspect) is recomputed. Otherwise the builder
/// would load the core aspect and its dependencies as the workspace's aspects. The stand-in runtime
/// (common/deps_cache.rs) records what its cache gave it, then ends the build.
#[test]
fn build_recomputes_dependency_cache_entries_another_bit_wrote_with_core_aspects_as_components() {
    if Command::new("node")
        .arg("--version")
        .output()
        .map(|o| !o.status.success())
        .unwrap_or(true)
    {
        return;
    }
    let h = Helper::new();
    deps_cache_stand_in(&h);
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    // (the stand-in ends the host before the pipeline runs: the build itself fails)
    let _ = h.run_with("build comp1", &[("BITX_BIT_CLOUD", "off")]);
    assert_deps_cache_guarded(&h);
}

// ---------------------------------------------------------------- an ESM env's package.json, built from the model

/// An env as bitdev's React env is for the build: its `package()` sets `type: module` (its components' package.json is
/// an ES module package), and its build task fails a component using `import.meta` whose capsule package.json isn't -
/// what TypeScript reports compiling it as CommonJS (TS1470).
const ESM_ENV: &str = r#"import * as fs from 'fs';
import * as path from 'path';

/** fails a component whose sources use import.meta in a capsule that isn't an ES module package */
class ModuleCheck {
  readonly aspectId = 'pipe-scope/esm-env';
  readonly name = 'ModuleCheck';
  readonly description = 'checks the capsules are ES module packages';
  async execute(context: any) {
    const componentsResults = context.capsuleNetwork.seedersCapsules.map((c: any) => {
      const type = JSON.parse(fs.readFileSync(path.join(c.path, 'package.json'), 'utf8')).type;
      const sources = fs.readdirSync(c.path).filter((f: string) => f.endsWith('.js'));
      const meta = sources.some((f: string) => fs.readFileSync(path.join(c.path, f), 'utf8').includes('import.meta'));
      if (meta && type !== 'module') return { component: c.component, errors: [new Error(`TS1470: The 'import.meta' meta-property is not allowed in files which will build into CommonJS output (package.json type: ${type})`)] };
      return { component: c.component };
    });
    return { componentsResults };
  }
}

export class EsmEnv {
  name = 'esm-env';
  package() {
    return () => ({ packageJsonProps: { type: 'module', main: 'dist/{main}.js', types: '{main}.ts' }, npmIgnore: [] });
  }
  build() {
    return { compute: () => [new ModuleCheck()] };
  }
}

export default new EsmEnv();
"#;

/// Rewrite a JSON object of the local scope (in place, under its hash) with `edit`.
fn edit_object(h: &Helper, hash: &str, edit: impl FnOnce(&mut Value)) {
    use std::io::{Read, Write};
    let path =
        h.ws.join(".bit")
            .join("objects")
            .join(&hash[..2])
            .join(&hash[2..]);
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(std::fs::File::open(&path).unwrap())
        .read_to_end(&mut raw)
        .unwrap();
    let nul = raw.iter().position(|b| *b == 0).unwrap();
    let kind = String::from_utf8(raw[..nul].to_vec())
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .to_string();
    let mut value: Value = serde_json::from_slice(&raw[nul + 1..]).unwrap();
    edit(&mut value);
    let body = serde_json::to_string(&value).unwrap();
    let mut out = format!("{kind} {hash} {}\0", body.encode_utf16().count()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&out).unwrap();
    std::fs::write(&path, enc.finish().unwrap()).unwrap();
}

/// The Version `.bitmap` points `name` at, through `edit` (in place): what an older bitx would have recorded.
fn edit_current_version(h: &Helper, name: &str, edit: impl FnOnce(&mut Value)) {
    let v = h.bitmap()[name]["version"].as_str().unwrap().to_string();
    let comp = h.json(&format!("cat-component {R}/{name}"));
    let hash = comp["versions"][&v].as_str().map(String::from).unwrap_or(v);
    edit_object(h, &hash, edit);
}

/// comp1 (using import.meta) → comp2, both on esm-env (compiled, installed), tagged and exported - comp1's Version
/// without the pkg aspect's data, as an older bitx tagged it - then a branch changing comp2 only.
fn esm_branch() -> Helper {
    esm_branch_with(ESM_ENV, &[])
}

/// [`esm_branch`] with `env` as esm-env's source, and `files` of its own.
fn esm_branch_with(env: &str, files: &[(&str, &str)]) -> Helper {
    let h = Helper::with_remote(R);
    // (the env's own files are CommonJS: no workspace package.json making them ES modules)
    h.remove("package.json");
    h.write("esm-env/esm-env.bit-env.ts", env);
    for (path, content) in files {
        h.write(&format!("esm-env/{path}"), content);
    }
    h.write(
        "esm-env/index.ts",
        "export { EsmEnv } from './esm-env.bit-env';\n",
    );
    h.bit("add esm-env");
    h.bit("env set esm-env teambit.envs/env");
    h.populate_in(R, 2);
    h.write("comp1/where.js", "export const here = import.meta.url;\n");
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set comp1 {R}/esm-env"));
    h.bit(&format!("env set comp2 {R}/esm-env"));
    h.bit("install");
    h.bit("tag --skip-build -m initial");
    edit_current_version(&h, "comp1", |v| {
        v["extensions"]
            .as_array_mut()
            .unwrap()
            .retain(|e| e["name"] != "teambit.pkg/pkg")
    });
    h.bit("export");
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    let origin = h.root.join("origin.git");
    Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .output()
        .unwrap();
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "initial"]);
    git(&h, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&h, &["push", "-q", "-u", "origin", "main"]);
    git(&h, &["checkout", "-q", "-b", "feature/comp2"]);
    h.write(
        "comp2/index.js",
        "module.exports = () => 'comp2, changed';\n",
    );
    git(&h, &["commit", "-q", "-am", "feat: change comp2"]);
    h
}

/// The CI failure: comp1, exported without the pkg aspect's data, is an auto-snapped dependent in a pull request's
/// `ci pr --build`, built in a capsule from its Version. Its capsule package.json has the env's `type: module` (the
/// new Version records the env's package.json props, as legacy recomputes them when it loads a Version without
/// them), so its ES module build passes - before, it had none and failed as CommonJS (TS1470).
#[test]
fn an_auto_snapped_dependent_exported_without_pkg_data_builds_as_its_envs_es_module_package() {
    let h = esm_branch();
    let r = h.run("ci pr --build");
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("TS1470"), "{}", r.out);
    // comp1's snap on the pull request's lane, as exported
    let lane = h.json(&format!(
        "cat-lane feature-comp2 --scope {}",
        h.root.join(R).display()
    ));
    let head = lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == "comp1")
        .and_then(|c| c["head"].as_str())
        .unwrap_or_else(|| panic!("comp1 isn't on the lane: {lane}"));
    let v: Value = serde_json::from_str(&h.bit(&format!("cat-object {head}"))).unwrap();
    let exts = v["extensions"].as_array().unwrap();
    let pkg = exts
        .iter()
        .find(|e| e["name"] == "teambit.pkg/pkg")
        .unwrap_or_else(|| panic!("no pkg aspect: {v}"));
    assert_eq!(
        pkg["data"]["packageJsonModification"],
        json!({ "type": "module", "main": "dist/{main}.js", "types": "{main}.ts" }),
        "{v}"
    );
    let data = exts
        .iter()
        .find(|e| e["name"] == "teambit.pipelines/builder")
        .map(|e| e["data"].clone())
        .unwrap_or_else(|| panic!("no builder data: {v}"));
    let tasks = task_ids(&data);
    assert!(
        tasks.contains(&format!("{R}/esm-env:ModuleCheck")),
        "{tasks:?}"
    );
    let pj = data["aspectsData"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["aspectId"] == "teambit.pkg/pkg")
        .map(|a| a["data"]["pkgJson"].clone())
        .unwrap_or_else(|| panic!("no pkg aspectsData: {data}"));
    assert_eq!(pj["type"], "module", "{pj}");
}

/// A workspace link of a component whose Version has no pkg aspect data (an older bitx's) gets the env's package.json
/// props, as legacy computes them when it loads the component: `type: module`.
#[test]
fn a_link_of_a_version_without_pkg_data_has_its_envs_package_json_props() {
    let h = esm_branch();
    h.bit("link");
    let pj: Value =
        serde_json::from_str(&h.read(&format!("node_modules/@{R}/comp1/package.json"))).unwrap();
    assert_eq!(pj["type"], "module", "{pj}");
}

/// The CI condition: an install on a runner without Bit's runtime leaves Bit's core aspects unlinked (waiting for the
/// runtime), and an env whose code imports one (as bitdev's envs' testers import `@teambit/workspace`) fails to load in
/// the env host - here, `bitx link` asks it for a component whose Version records no package.json props while the core
/// aspects aren't linked, and links them only afterwards. The env host links them from Bit's runtime and asks again: the
/// link has the env's `type: module`, and `ci verify` builds the auto-tag dependent comp1 (comp2 changed) as an ES
/// module package. Before, the failed answer was kept for the rest of the process: no `type`, TS1470.
#[test]
fn an_env_importing_core_aspects_before_they_are_linked_still_gives_its_package_json_props() {
    let env = ESM_ENV.replace(
        "import * as path from 'path';",
        "import * as path from 'path';\n\ndeclare const require: any;\ndeclare const __dirname: string;\n// an ES module importing one of Bit's core aspects, as bitdev's envs' tester (@teambit/vite.vitest-tester) does\nrequire(path.join(__dirname, '..', 'esm-tester.mjs'));",
    );
    let h = esm_branch_with(
        &env,
        &[(
            "esm-tester.mjs",
            "import '@teambit/workspace';\nexport const loaded = true;\n",
        )],
    );
    // as an install without Bit's runtime leaves the workspace: no core aspect links, waiting for the runtime
    let nm = h.ws.join("node_modules");
    for e in std::fs::read_dir(nm.join("@teambit")).unwrap().flatten() {
        let into_runtime = std::fs::canonicalize(e.path()).is_ok_and(|t| {
            t.to_string_lossy()
                .contains(&format!(".bitx{}runtime", std::path::MAIN_SEPARATOR))
        });
        if e.path()
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
            && into_runtime
        {
            // (on Windows a junction, which remove_file refuses)
            unlink(&e.path());
        }
    }
    assert!(!nm.join("@teambit/workspace").exists());
    std::fs::write(nm.join(".bitx-core-aspects-pending"), "").unwrap();
    // and nothing asked through Bit's runtime yet (a fresh runner's ~/.bitx)
    let _ = std::fs::remove_dir_all(h.root.join("home/.bitx/env-data"));
    h.bit("link");
    let pj: Value =
        serde_json::from_str(&h.read(&format!("node_modules/@{R}/comp1/package.json"))).unwrap();
    assert_eq!(pj["type"], "module", "{pj}");
    let r = h.run("ci verify");
    assert!(r.ok, "{}", r.out);
    assert!(
        !r.out.contains("TS1470") && r.out.contains("ModuleCheck"),
        "{}",
        r.out
    );
}
