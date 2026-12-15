//! What a component's build recorded, served for the version the workspace has when it's unmodified: the
//! API schema (the ExtractSchema artifact, Bit's own extraction) and the test results. Artifact files are
//! fetched from the component's scope the first time (as Bit does), then read locally.

use serde_json::Value;

use super::model::Comp;
use super::Ui;
use crate::models::Version;
use crate::repo::Repository;

/// The stored Version the component's data comes from: its version, when the files are that version's
/// (the files decide - a dependency or config change alone leaves the build's schema and tests valid)
fn stored(ui: &Ui, c: &Comp) -> Option<(Repository, Version)> {
    let repo = Repository::open(&ui.model.ws.scope_path).ok()?;
    let hash = c.model.as_ref()?.resolve(&c.version)?;
    let v = Version::load(&repo, &hash).ok()??;
    if c.modified && c.root_dir.is_some() {
        let built: std::collections::BTreeMap<String, String> = v
            .files()
            .into_iter()
            .map(|f| (f.relative_path, f.hash))
            .collect();
        if built != c.hashes {
            return None;
        }
    }
    Some((repo, v))
}

fn builder(v: &Version) -> Option<&Value> {
    v.value["extensions"]
        .as_array()?
        .iter()
        .find(|e| crate::models::ext_id(e).as_deref() == Some("teambit.pipelines/builder"))
        .map(|e| &e["data"])
}

/// an artifact file's content, fetched from the component's scope when it isn't local
fn artifact_file(repo: &Repository, scope: &str, hash: &str) -> Option<Vec<u8>> {
    if !repo.has(hash) && !scope.is_empty() {
        let _ = crate::import::fetch_objects_into(
            repo,
            &crate::remote::Remote::new(),
            scope,
            None,
            &[hash.to_string()],
        );
    }
    repo.load(hash).ok()?.map(|o| o.body)
}

/// The API schema Bit extracted when it built this version (`filterUnimplementedAndAddDefaults` applied)
pub fn schema(ui: &Ui, c: &Comp) -> Option<Value> {
    let (repo, v) = stored(ui, c)?;
    let art = builder(&v)?["artifacts"].as_array()?.iter().find(|a| {
        a["task"]["id"] == "teambit.semantics/schema" && a["task"]["name"] == "ExtractSchema"
    })?;
    let file = art["files"].as_array()?.iter().find(|f| {
        f["relativePath"]
            .as_str()
            .is_some_and(|p| p.ends_with("schema.json"))
    })?;
    let body = artifact_file(&repo, &c.id.scope, file["file"].as_str()?)?;
    let mut schema: Value = serde_json::from_slice(&body).ok()?;
    let unimplemented = |n: &Value| {
        n["__schema"] == "UnImplementedSchema"
            || n["exportNode"]["__schema"] == "UnImplementedSchema"
    };
    if let Some(e) = schema["module"]["exports"].as_array_mut() {
        e.retain(|n| !unimplemented(n));
    }
    if let Some(i) = schema["internals"].as_array_mut() {
        i.retain(|n| !unimplemented(n));
    }
    let tagged_empty = schema["taggedModuleExports"]
        .as_array()
        .is_none_or(|a| a.is_empty());
    if tagged_empty {
        let react: Vec<Value> = schema["module"]["exports"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|n| {
                let node = if n["exportNode"].is_object() {
                    &n["exportNode"]
                } else {
                    *n
                };
                node["__schema"] == "ReactSchema"
            })
            .cloned()
            .collect();
        schema["taggedModuleExports"] = Value::Array(react);
    }
    Some(schema)
}

/// The test results the build recorded (`testsResults`, durations as whole-millisecond strings, as Bit's are)
pub fn tests(ui: &Ui, c: &Comp) -> Option<Value> {
    let (_, v) = stored(ui, c)?;
    let data = builder(&v)?["aspectsData"]
        .as_array()?
        .iter()
        .find(|a| a["aspectId"] == "teambit.defender/tester")?;
    let mut tests = data["data"]["tests"].clone();
    if !tests.is_object() {
        return None;
    }
    let ms = |d: &Value| {
        d.as_f64()
            .map(|n| Value::String(format!("{:.0}", n)))
            .unwrap_or(Value::Null)
    };
    if let Some(files) = tests["testFiles"].as_array_mut() {
        for f in files {
            f["duration"] = ms(&f["duration"]);
            if let Some(ts) = f["tests"].as_array_mut() {
                for t in ts {
                    t["duration"] = ms(&t["duration"]);
                }
            }
        }
    }
    for k in ["testFiles", "success", "start", "coverage"] {
        if tests.get(k).is_none() {
            tests[k] = Value::Null;
        }
    }
    Some(tests)
}

const EXTRACTOR: &str = include_str!("schema_host.js");

/// bitx's own extraction (TypeScript's checker, in Bit's schema format) for a component without a built
/// schema; cached per component until its files change
pub fn extract(ui: &Ui, c: &Comp) -> Option<Value> {
    let key = format!(
        "{}@{}#{}",
        c.key(),
        c.version,
        crate::hash::sha1_hex(
            serde_json::to_string(&c.hashes)
                .unwrap_or_default()
                .as_bytes()
        )
    );
    if let Some(v) = ui.schemas.lock().unwrap().get(&key) {
        return Some(v.clone());
    }
    let dir = ui.model.ws.root.join(c.root_dir.as_deref()?);
    let id = serde_json::json!({ "scope": c.id.scope, "name": c.id.name, "version": c.version });
    let schema = match extract_dir(&ui.model.ws.root, &dir, &c.main_file, &id) {
        Ok(s) => s,
        Err(e) => {
            super::console::get().detail(&format!("schema of {}: {e:#}", c.key()));
            return None;
        }
    };
    ui.schemas.lock().unwrap().insert(key, schema.clone());
    Some(schema)
}

/// bitx's extraction of the component in `dir` (its main file, its id as `{scope, name, version}`), with the
/// workspace's TypeScript: the UI's API reference, and the build pipeline's ExtractSchema task.
pub fn extract_dir(
    ws_root: &std::path::Path,
    dir: &std::path::Path,
    main_file: &str,
    id: &Value,
) -> anyhow::Result<Value> {
    use anyhow::{anyhow, Context};
    let (node, script, ts) = extractor(ws_root)?;
    let out = crate::env_host::node_command(node)
        .arg(&script)
        .arg(&ts)
        .arg(dir)
        .arg(main_file)
        .arg(id.to_string())
        .env("BITX_CORE_ASPECTS", core_aspects_env())
        .current_dir(dir)
        .output()
        .context("running the schema extractor")?;
    if !out.status.success() {
        return Err(anyhow!(
            "{}",
            extractor_error(&String::from_utf8_lossy(&out.stderr))
        ));
    }
    serde_json::from_slice(&out.stdout).context("reading the extracted schema")
}

/// The extractor's node, its script (written once per process) and the workspace's TypeScript.
fn extractor(
    ws_root: &std::path::Path,
) -> anyhow::Result<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)> {
    use anyhow::anyhow;
    let ts = super::runtime::typescript(ws_root)
        .ok_or_else(|| anyhow!("no TypeScript to extract the schema with"))?;
    let node = crate::env_host::node_binary()
        .ok_or_else(|| anyhow!("Node.js is needed to extract the schema"))?;
    let script = std::env::temp_dir().join(format!(
        "bitx-schema-{}-{}.cjs",
        std::process::id(),
        crate::hash::sha1_hex(EXTRACTOR.as_bytes())
            .get(..8)
            .unwrap_or("")
    ));
    if !script.exists() {
        // written whole, then moved in place: extractions run in parallel (the build's ExtractSchema)
        let tmp = script.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
        std::fs::write(&tmp, EXTRACTOR)?;
        std::fs::rename(&tmp, &script)?;
    }
    Ok((node, script, ts))
}

fn core_aspects_env() -> String {
    serde_json::to_string(&crate::deps::core_aspects::CORE_ASPECT_IDS.to_vec()).unwrap_or_default()
}

/// What an extraction's error output says: its `Error` line, else its last line.
fn extractor_error(err: &str) -> String {
    err.lines()
        .find(|l| l.trim_start().starts_with("Error") || l.contains("Error:"))
        .or_else(|| err.lines().rfind(|l| !l.trim().is_empty()))
        .unwrap_or("the schema extractor failed")
        .trim()
        .to_string()
}

/// One extractor process for many components (the build's ExtractSchema): TypeScript loaded once, and the files
/// under node_modules (its libs, `@types/react`, packages' declarations) parsed once for all of them - a process
/// per component spent most of its time on those, again for every component (minutes on Windows).
pub struct SchemaExtractor {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: std::io::BufReader<std::process::ChildStdout>,
}

impl SchemaExtractor {
    pub fn start(ws_root: &std::path::Path) -> anyhow::Result<Self> {
        use anyhow::Context;
        let (node, script, ts) = extractor(ws_root)?;
        let mut child = crate::env_host::node_command(node)
            .arg(&script)
            .arg(&ts)
            .arg("--batch")
            .env("BITX_CORE_ASPECTS", core_aspects_env())
            .current_dir(ws_root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            // (a declaration the extractor skips is noted there; as before, not shown)
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("running the schema extractor")?;
        let stdin = child.stdin.take().context("the schema extractor's input")?;
        let stdout = std::io::BufReader::new(
            child
                .stdout
                .take()
                .context("the schema extractor's output")?,
        );
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// As [`extract_dir`]. An error that stopped the process (it can take no more) is `Err` too: start another.
    pub fn extract(
        &mut self,
        dir: &std::path::Path,
        main_file: &str,
        id: &Value,
    ) -> anyhow::Result<Value> {
        use anyhow::{anyhow, Context};
        use std::io::{BufRead, Write};
        let job = serde_json::json!({ "dir": dir, "mainFile": main_file, "id": id });
        writeln!(self.stdin, "{job}")
            .and_then(|()| self.stdin.flush())
            .context("the schema extractor stopped")?;
        let mut line = String::new();
        if self
            .stdout
            .read_line(&mut line)
            .context("reading the extracted schema")?
            == 0
        {
            return Err(anyhow!("the schema extractor stopped"));
        }
        let mut r: Value = serde_json::from_str(&line).context("reading the extracted schema")?;
        match r["error"].as_str() {
            Some(e) => Err(anyhow!("{}", extractor_error(e))),
            None => Ok(r["schema"].take()),
        }
    }

    /// Whether the process is still running (it can take another component).
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for SchemaExtractor {
    fn drop(&mut self) {
        // (between components: nothing of it is pending)
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// legacy's TypeScript schema extractor (teambit/bit's TypeScriptExtractor, its transformers and React's API
/// transformer), bundled without Bit's runtime: crates/bit-core/schema-extractor, `node build.mjs`
const LEGACY_EXTRACTOR: &str = include_str!("schema_extractor.cjs");

/// A component's schema as legacy's ExtractSchema writes it (the exact text: `JSON.stringify(schema, null, 2)`),
/// from legacy's own extractor run on the component's files in `dir` - tsserver's session in-process, with Bit's
/// TypeScript when bitx's runtime has it (what legacy's TypeScript aspect extracts with), else the workspace's.
/// `deps`: the component's component dependencies (`{"id", "packageName"}`), as legacy's dependency resolver lists
/// them; the core aspects come without versions, as legacy's scope resolves them; `formatter`: the env's snippet formatter
/// (`{"prettier", "options"}`, from the env host) or null.
pub fn extract_component_schema(
    ws_root: &std::path::Path,
    dir: &std::path::Path,
    main_file: &str,
    files: &[String],
    id: &Value,
    deps: &[Value],
    formatter: &Value,
) -> anyhow::Result<String> {
    use anyhow::{anyhow, Context};
    let runtime = super::runtime::installed_bit_core();
    // the TypeScript Bit's TypeScript aspect resolves (its runtime is pnpm-laid-out: no top-level typescript)
    let ts = runtime
        .as_ref()
        .and_then(|nm| {
            crate::compile::resolve_package(&nm.join("@teambit/typescript"), "typescript")
        })
        .or_else(|| {
            runtime
                .as_ref()
                .map(|nm| nm.join("typescript"))
                .filter(|d| d.join("package.json").exists())
        })
        .or_else(|| super::runtime::typescript(ws_root))
        .ok_or_else(|| anyhow!("no TypeScript to extract the schema with"))?;
    let node = crate::env_host::node_binary()
        .ok_or_else(|| anyhow!("Node.js is needed to extract the schema"))?;
    let script = std::env::temp_dir().join(format!(
        "bitx-schema-extractor-{}-{}.cjs",
        std::process::id(),
        crate::hash::sha1_hex(LEGACY_EXTRACTOR.as_bytes())
            .get(..8)
            .unwrap_or("")
    ));
    if !script.exists() {
        let tmp = script.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
        std::fs::write(&tmp, LEGACY_EXTRACTOR)?;
        std::fs::rename(&tmp, &script)?;
    }
    let core: Vec<Value> = crate::deps::core_aspects::CORE_ASPECT_IDS
        .iter()
        .map(|id| {
            let pkg = format!(
                "@teambit/{}",
                id.split_once('/')
                    .map(|(_, n)| n.replace('/', "."))
                    .unwrap_or_default()
            );
            // (no version: legacy's scope resolves a core aspect's id without one)
            let _ = (&runtime, &pkg);
            serde_json::json!({ "id": id, "version": Value::Null })
        })
        .collect();
    let job = serde_json::json!({ "root": dir, "mainFile": main_file, "files": files, "id": id, "deps": deps, "coreAspects": core, "formatter": formatter });
    let mut child = crate::env_host::node_command(node)
        .arg(&script)
        .env("BITX_TS", &ts)
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("starting the schema extractor")?;
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(serde_json::to_string(&job)?.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!(
            "{}",
            err.lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("the schema extractor failed")
                .trim()
        ));
    }
    Ok(String::from_utf8(out.stdout)?)
}
