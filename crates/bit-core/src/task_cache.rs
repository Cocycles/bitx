//! Per-component results of the slow build tasks kept between builds: the preview bundle (legacy's GeneratePreview)
//! and the env's linter (a teambit.defender/linter task), and `bitx lint`'s. The task still runs - the env's own
//! bundler and linter, never a stand-in - on what changed, and what didn't gets what the task made for the same
//! inputs before: its result for the component and, for the preview, the files it wrote into the component's capsule
//! (`artifacts/preview/…` and the link file in its dist), byte for byte. A linter runs on the components that
//! changed; the preview, whose bundles depend on each other (one compilation: the exports it mangles, its chunks), is
//! reused for an env's components only all together.
//!
//! A component's key is everything the task's output for it can depend on: its capsule as the task finds it (every
//! file but `node_modules` and the other tasks' `artifacts/`, its package.json with its dependencies' versions), the
//! capsules of the build's components it reaches (its dependencies' dists, transitively), its aspects' config, the
//! task, the env (its id and its code), the workspace's install (lockfiles, the install plan: every package version,
//! the bundler's and the linter's plugins among them), the workspace config, Bit's runtime and Node. Anything else
//! changing is a miss. Kept in `~/.bitx/cache/tasks/<workspace>/`, one entry per component and task (a new one
//! replaces the old); `bitx clear-cache` drops it, `BITX_TASK_CACHE=0` turns it off. To see why a component
//! missed: `BITX_TASK_CACHE_DEBUG=1` logs each key (bitx.log), `BITX_TASK_CACHE_DUMP=<dir>` writes each key's input
//! files - two builds' dumps diffed show what changed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{json, Value};

use crate::workspace::Workspace;

/// Bumped when what an entry holds, or how a key is computed, changes.
const FORMAT: &str = "bitx-task-cache-1";
/// A task's own files (other tasks' artifacts aren't an input of the task: a test run's junit report, a schema).
const ARTIFACTS_DIR: &str = "artifacts";

/// Whether the cache is on (`BITX_TASK_CACHE=0|off|false` turns it off).
pub fn enabled() -> bool {
    !std::env::var("BITX_TASK_CACHE").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// The workspace's cache dir (one per workspace, as its capsules root).
pub fn workspace_dir(ws: &Workspace) -> PathBuf {
    let key = crate::hash::sha1_hex(ws.root.to_string_lossy().as_bytes());
    crate::platform::bitx_dir()
        .join("cache")
        .join("tasks")
        .join(&key[..12])
}

/// An incremental sha1 over labelled parts (each part's length goes in first: no two part lists hash alike).
#[derive(Default)]
pub(crate) struct Digest(sha1_smol::Sha1);

impl Digest {
    pub(crate) fn part(&mut self, label: &str, data: &[u8]) -> &mut Self {
        self.0.update(format!("{label}:{}:", data.len()).as_bytes());
        self.0.update(data);
        self
    }

    pub(crate) fn hex(&self) -> String {
        self.0.digest().to_string()
    }
}

/// A JSON value as a key part: objects with their keys sorted, at every level. The host builds config objects as
/// Bit's aspects load, asynchronously: the same config can come with its keys in another order.
pub(crate) fn canonical_json(v: &Value) -> String {
    fn sorted(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|k| (k.clone(), sorted(&m[k])))
                        .collect(),
                )
            }
            Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(v).to_string()
}

/// A dir's files (relative paths with `/`, their content's sha1), not following links, without any `node_modules`.
pub(crate) fn tree(dir: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(kind) = e.file_type() else { continue };
            let r = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if kind.is_dir() {
                if name != "node_modules" {
                    walk(&e.path(), &r, out);
                }
            } else if kind.is_file() {
                out.push((r, e.path()));
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, "", &mut files);
    files
        .into_par_iter()
        .filter_map(|(r, p)| {
            std::fs::read(&p)
                .ok()
                .map(|b| (r, crate::hash::sha1_hex(&b)))
        })
        .collect()
}

/// A link file legacy's preview writes (`preview-<timestamp>.js` in a dist, an env's `compositions-…`/`overview-…`:
/// PreviewMain.writeLinkContents) is named for the process that wrote it - a component built in an earlier env of
/// the same build has them, under a new name each build: as an input its name is `<prefix>-<ts>.js`, its content
/// stays in.
fn stamp_free(rel: &str) -> std::borrow::Cow<'_, str> {
    let (dir, name) = rel
        .rsplit_once('/')
        .map(|(d, n)| (Some(d), n))
        .unwrap_or((None, rel));
    let (stem, ext) = match name.strip_suffix(".js.map") {
        Some(s) => (s, ".js.map"),
        None => match name.strip_suffix(".js") {
            Some(s) => (s, ".js"),
            None => return rel.into(),
        },
    };
    let Some((prefix, ts)) = stem.rsplit_once('-') else {
        return rel.into();
    };
    if ts.len() < 12 || !ts.bytes().all(|b| b.is_ascii_digit()) || prefix.is_empty() {
        return rel.into();
    }
    match dir {
        Some(d) => format!("{d}/{prefix}-<ts>{ext}").into(),
        None => format!("{prefix}-<ts>{ext}").into(),
    }
}

/// The digest of a tree's files as a task's input, `skip`: a top-level dir left out.
pub(crate) fn tree_digest(files: &BTreeMap<String, String>, skip: Option<&str>) -> String {
    let mut d = Digest::default();
    let mut inputs: Vec<(std::borrow::Cow<'_, str>, &String)> = files
        .iter()
        .filter(|(rel, _)| !skip.is_some_and(|s| rel.split('/').next() == Some(s)))
        .map(|(rel, h)| (stamp_free(rel), h))
        .collect();
    inputs.sort();
    for (rel, hash) in inputs {
        d.part("f", rel.as_bytes()).part("h", hash.as_bytes());
    }
    d.hex()
}

/// A dir an env or a tool runs from: its path when it's an install's immutable copy (a `.pnpm` or bitx store dir,
/// whose path has its version), else its files' digest (a workspace component's dir, compiled in place).
pub(crate) fn code_digest(dir: &Path) -> String {
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let immutable = real.components().any(|c| c.as_os_str() == ".pnpm")
        || real.starts_with(crate::platform::bitx_dir());
    if immutable {
        return format!("path:{}", real.display());
    }
    format!(
        "tree:{}:{}",
        real.display(),
        tree_digest(&tree(&real), None)
    )
}

/// What every entry of a workspace depends on: the cache's format, the workspace's install (its lockfiles and bitx's
/// install plan - every package's version), its config, and the platform.
pub(crate) fn workspace_digest(ws: &Workspace) -> Digest {
    let mut d = Digest::default();
    d.part("format", FORMAT.as_bytes())
        .part("os", std::env::consts::OS.as_bytes())
        .part("arch", std::env::consts::ARCH.as_bytes());
    for f in [
        "workspace.jsonc",
        "package.json",
        "pnpm-lock.yaml",
        "bit.lock",
        "node_modules/.bitx-install.json",
        "node_modules/.pnpm/lock.yaml",
    ] {
        let bytes = std::fs::read(ws.root.join(f)).unwrap_or_default();
        d.part(f, &bytes);
    }
    d
}

/// Entries on disk: `<root>/<task>/<component>/<key>/` with `entry.json` (the result, the files written, the files
/// removed) and `files/` (the files' bytes).
pub(crate) struct Store {
    root: PathBuf,
}

fn slug(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl Store {
    pub(crate) fn new(root: PathBuf) -> Self {
        Store { root }
    }

    fn entry_dir(&self, task: &str, id: &str, key: &str) -> PathBuf {
        self.root.join(slug(task)).join(slug(id)).join(key)
    }

    /// The entry's record (None: no entry for this key).
    pub(crate) fn get(&self, task: &str, id: &str, key: &str) -> Option<Value> {
        let bytes = std::fs::read(self.entry_dir(task, id, key).join("entry.json")).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Whether the entry has all its files.
    pub(crate) fn complete(&self, task: &str, id: &str, key: &str, record: &Value) -> bool {
        let from = self.entry_dir(task, id, key).join("files");
        record["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .all(|f| from.join(f).is_file())
    }

    /// Writes the entry's files into `dir` (and removes what the task removed). False: the entry is incomplete.
    pub(crate) fn restore(
        &self,
        task: &str,
        id: &str,
        key: &str,
        record: &Value,
        dir: &Path,
    ) -> bool {
        let from = self.entry_dir(task, id, key).join("files");
        let files: Vec<&str> = record["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !self.complete(task, id, key, record) {
            return false;
        }
        for f in files {
            let to = dir.join(f);
            let _ = std::fs::create_dir_all(to.parent().unwrap_or(dir));
            let _ = std::fs::remove_file(&to);
            if std::fs::copy(from.join(f), &to).is_err() {
                return false;
            }
        }
        for f in record["removed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let _ = std::fs::remove_file(dir.join(f));
        }
        true
    }

    /// Stores an entry (its files read from `dir`), replacing the component's other entries for the task.
    /// `hashes`: each file's sha1 as the task left it - a copy that doesn't match (a file still being written) isn't
    /// kept.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put(
        &self,
        task: &str,
        id: &str,
        key: &str,
        result: &Value,
        dir: Option<&Path>,
        files: &[String],
        removed: &[String],
        hashes: &serde_json::Map<String, Value>,
    ) -> Result<()> {
        let comp = self.root.join(slug(task)).join(slug(id));
        std::fs::create_dir_all(&comp)?;
        let tmp = comp.join(format!(".{key}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp)?;
        if let Some(dir) = dir {
            for f in files {
                let to = tmp.join("files").join(f);
                std::fs::create_dir_all(to.parent().unwrap_or(&tmp))?;
                std::fs::copy(dir.join(f), &to).with_context(|| format!("caching {f}"))?;
                if let Some(want) = hashes.get(f).and_then(Value::as_str) {
                    if crate::hash::sha1_hex(&std::fs::read(&to)?) != want {
                        let _ = std::fs::remove_dir_all(&tmp);
                        anyhow::bail!("{f} changed while it was cached");
                    }
                }
            }
        }
        let record = json!({ "key": key, "result": result, "files": files, "removed": removed });
        std::fs::write(tmp.join("entry.json"), serde_json::to_vec(&record)?)?;
        for e in std::fs::read_dir(&comp)?.flatten() {
            if e.path() != tmp {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        std::fs::rename(&tmp, comp.join(key))?;
        Ok(())
    }
}

/// The build pipeline's side of the cache, answering the build host's `cache` messages: `lookup` (each component's
/// key, its entry when there's one, the entry's files written into the capsule) and `store` (the task's result for
/// components it ran on, with what it wrote into their capsules since the lookup).
pub struct BuildCache {
    store: Option<Store>,
    base: String,
    capsules: HashMap<String, PathBuf>,
    /// the capsule files every component of the last lookup was keyed on (it and the capsules it reaches)
    inputs: HashMap<String, BTreeMap<String, String>>,
    /// each missed component's key inputs at its lookup, by task: the capsules (it and those it reaches)
    keyed_on: HashMap<(String, String), BTreeSet<String>>,
}

impl BuildCache {
    /// `bit`: the Bit package running the pipeline; `node`: the Node binary.
    pub fn new(
        ws: &Workspace,
        bit: &Path,
        node: &Path,
        capsules: &[crate::build_pipeline::Capsule],
    ) -> Self {
        let mut d = workspace_digest(ws);
        let bit_version = std::fs::read(bit.join("package.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["version"].as_str().map(String::from))
            .unwrap_or_default();
        d.part("bit", bit.to_string_lossy().as_bytes())
            .part("bit-version", bit_version.as_bytes());
        d.part(
            "node",
            std::fs::canonicalize(node)
                .unwrap_or_else(|_| node.to_path_buf())
                .to_string_lossy()
                .as_bytes(),
        );
        BuildCache {
            store: enabled().then(|| Store::new(workspace_dir(ws).join("build"))),
            base: d.hex(),
            capsules: capsules
                .iter()
                .map(|c| (c.id.to_string(), c.dir.clone()))
                .collect(),
            inputs: HashMap::new(),
            keyed_on: HashMap::new(),
        }
    }

    #[cfg(test)]
    fn for_test(store: PathBuf, capsules: HashMap<String, PathBuf>) -> Self {
        BuildCache {
            store: Some(Store::new(store)),
            base: "test".into(),
            capsules,
            inputs: HashMap::new(),
            keyed_on: HashMap::new(),
        }
    }

    pub fn handle(&mut self, msg: &Value) -> Value {
        let r = match msg["op"].as_str() {
            Some("lookup") => self.lookup(msg),
            Some("store") => self.put(msg),
            other => Err(anyhow::anyhow!("unknown cache op {other:?}")),
        };
        r.unwrap_or_else(|e| {
            crate::progress::log(&format!("task cache: {e:#}"));
            json!({ "error": format!("{e:#}") })
        })
    }

    fn task_of(msg: &Value) -> String {
        format!(
            "{}:{}",
            msg["task"]["aspectId"].as_str().unwrap_or_default(),
            msg["task"]["name"].as_str().unwrap_or_default()
        )
    }

    fn lookup(&mut self, msg: &Value) -> Result<Value> {
        let Some(store) = &self.store else {
            return Ok(json!({ "off": true }));
        };
        let task = Self::task_of(msg);
        let with_files = msg["files"] == true;
        let together = msg["together"] == true;
        // the task's inputs every component shares: the env (its id, its code) and what the host adds
        let mut d = Digest::default();
        d.part("base", self.base.as_bytes())
            .part("task", task.as_bytes())
            .part("env", msg["env"].as_str().unwrap_or_default().as_bytes());
        if let Some(dir) = msg["envDir"].as_str().filter(|d| !d.is_empty()) {
            d.part("env-code", code_digest(Path::new(dir)).as_bytes());
        }
        d.part("extra", canonical_json(&msg["extra"]).as_bytes());
        let shared = d.hex();
        let debug = std::env::var_os("BITX_TASK_CACHE_DEBUG").is_some();
        if debug {
            crate::progress::log(&format!(
                "task cache {task}: shared {shared} (base {}, env {}, extra {})",
                self.base, msg["env"], msg["extra"]
            ));
        }
        // the build's dependency graph (in-build ids), each component's closure of it
        let graph: HashMap<String, Vec<String>> = msg["graph"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect(),
                )
            })
            .collect();
        let components: Vec<&Value> = msg["components"].as_array().into_iter().flatten().collect();
        let ids: Vec<String> = components
            .iter()
            .filter_map(|c| c["id"].as_str().map(String::from))
            .collect();
        let closure = |id: &str| -> BTreeSet<String> {
            let mut seen = BTreeSet::new();
            let mut stack: Vec<String> = graph.get(id).cloned().unwrap_or_default();
            while let Some(n) = stack.pop() {
                if n != id && seen.insert(n.clone()) {
                    stack.extend(graph.get(&n).cloned().unwrap_or_default());
                }
            }
            seen
        };
        let closures: HashMap<String, BTreeSet<String>> =
            ids.iter().map(|id| (id.clone(), closure(id))).collect();
        // every capsule involved, hashed once
        let mut involved: BTreeSet<String> = ids.iter().cloned().collect();
        involved.extend(closures.values().flatten().cloned());
        let trees: HashMap<String, BTreeMap<String, String>> = involved
            .par_iter()
            .filter_map(|id| Some((id.clone(), tree(self.capsules.get(id)?))))
            .collect();
        let digests: HashMap<&String, String> = trees
            .iter()
            .map(|(id, t)| (id, tree_digest(t, Some(ARTIFACTS_DIR))))
            .collect();
        let mut keyed: Vec<(String, PathBuf, String)> = Vec::new();
        for c in components {
            let Some(id) = c["id"].as_str() else { continue };
            let Some(dir) = self.capsules.get(id) else {
                continue;
            };
            let Some(own) = digests.get(&id.to_string()) else {
                continue;
            };
            let mut k = Digest::default();
            k.part("shared", shared.as_bytes())
                .part("id", id.as_bytes())
                .part("dir", dir.to_string_lossy().as_bytes())
                .part("tree", own.as_bytes());
            k.part("config", canonical_json(&c["config"]).as_bytes());
            for dep in &closures[id] {
                k.part("dep", dep.as_bytes()).part(
                    "dep-tree",
                    digests
                        .get(dep)
                        .map(String::as_str)
                        .unwrap_or("outside the build")
                        .as_bytes(),
                );
            }
            if let Some(dump) = std::env::var_os("BITX_TASK_CACHE_DUMP") {
                // every input file of the key, for comparing two builds' keys
                let mut lines = vec![
                    format!("shared {shared}"),
                    format!("config {}", c["config"]),
                ];
                for n in std::iter::once(&id.to_string()).chain(closures[id].iter()) {
                    for (rel, h) in trees.get(n).into_iter().flatten() {
                        lines.push(format!("{n} {rel} {h}"));
                    }
                }
                let _ = std::fs::create_dir_all(&dump);
                let _ = std::fs::write(
                    Path::new(&dump).join(format!("{}.txt", slug(&format!("{task}-{id}")))),
                    lines.join("\n"),
                );
            }
            if debug {
                crate::progress::log(&format!(
                    "task cache {task} {id}: key {} (tree {own}, {} deps)",
                    k.hex(),
                    closures[id].len()
                ));
            }
            keyed.push((id.to_string(), dir.clone(), k.hex()));
        }
        // a task whose output for a component depends on the others it runs with (a bundler's compilation: which
        // exports it mangles, its chunks) is cached as a whole: every component's key has the set's, and it's reused
        // only when every component is
        if together {
            let mut set = Digest::default();
            let mut sorted: Vec<&(String, PathBuf, String)> = keyed.iter().collect();
            sorted.sort();
            for (id, _, key) in sorted {
                set.part(id, key.as_bytes());
            }
            let set = set.hex();
            for (_, _, key) in keyed.iter_mut() {
                *key = Digest::default()
                    .part("component", key.as_bytes())
                    .part("set", set.as_bytes())
                    .hex();
            }
        }
        self.inputs = trees.clone();
        let records: Vec<Option<Value>> = keyed
            .iter()
            .map(|(id, _, key)| {
                store
                    .get(&task, id, key)
                    .filter(|rec| !with_files || store.complete(&task, id, key, rec))
            })
            .collect();
        let all = records.iter().all(Option::is_some);
        let mut entries = serde_json::Map::new();
        let (mut hits, total) = (0, keyed.len());
        for ((id, dir, key), rec) in keyed.iter().zip(records) {
            let rec = rec
                .filter(|_| all || !together)
                .filter(|rec| !with_files || store.restore(&task, id, key, rec, dir));
            match rec {
                Some(rec) => {
                    hits += 1;
                    entries.insert(
                        id.clone(),
                        json!({ "key": key, "hit": true, "result": rec["result"] }),
                    );
                }
                None => {
                    let mut on = closures.get(id).cloned().unwrap_or_default();
                    on.insert(id.clone());
                    self.keyed_on.insert((task.clone(), id.clone()), on);
                    entries.insert(id.clone(), json!({ "key": key, "hit": false }));
                }
            }
        }
        crate::progress::log(&format!(
            "task cache {task}: {hits} of {total} components reused"
        ));
        Ok(json!({ "entries": entries }))
    }

    fn put(&mut self, msg: &Value) -> Result<Value> {
        let Some(store) = &self.store else {
            return Ok(json!({ "off": true }));
        };
        let task = Self::task_of(msg);
        let with_files = msg["files"] == true;
        let mut stored = 0;
        // the capsules as the task left them, read once
        let mut now: HashMap<String, BTreeMap<String, String>> = HashMap::new();
        for c in msg["components"].as_array().into_iter().flatten() {
            let (Some(id), Some(key)) = (c["id"].as_str(), c["key"].as_str()) else {
                continue;
            };
            let Some(dir) = self.capsules.get(id) else {
                continue;
            };
            let Some(on) = self.keyed_on.remove(&(task.clone(), id.to_string())) else {
                continue;
            };
            for n in &on {
                if !now.contains_key(n) {
                    if let Some(d) = self.capsules.get(n) {
                        now.insert(n.clone(), tree(d));
                    }
                }
            }
            // what the key was computed on must be what the task ran on: a file of its inputs that changed since the
            // lookup (still being written then, or the task's own change of an input) leaves the key unreliable -
            // the result isn't kept. (The task's new files and other tasks' artifacts aren't inputs.)
            let changed = on.iter().find_map(|n| {
                let (before, after) = (self.inputs.get(n)?, now.get(n)?);
                before
                    .iter()
                    .find(|(rel, hash)| {
                        rel.split('/').next() != Some(ARTIFACTS_DIR)
                            && after.get(*rel) != Some(*hash)
                    })
                    .map(|(rel, _)| format!("{n}: {rel}"))
            });
            if let Some(what) = changed {
                crate::progress::log(&format!("task cache {task} {id}: not stored: an input changed while the task ran ({what})"));
                continue;
            }
            let (mut files, mut removed) = (Vec::new(), Vec::new());
            let mut hashes = serde_json::Map::new();
            if with_files {
                let (Some(before), Some(after)) = (self.inputs.get(id), now.get(id)) else {
                    continue;
                };
                files = after
                    .iter()
                    .filter(|(rel, hash)| before.get(*rel) != Some(*hash))
                    .map(|(rel, _)| rel.clone())
                    .collect();
                removed = before
                    .keys()
                    .filter(|rel| !after.contains_key(*rel))
                    .cloned()
                    .collect();
                hashes = files.iter().map(|f| (f.clone(), json!(after[f]))).collect();
            }
            match store.put(
                &task,
                id,
                key,
                &c["result"],
                with_files.then_some(dir.as_path()),
                &files,
                &removed,
                &hashes,
            ) {
                Ok(()) => stored += 1,
                Err(e) => {
                    crate::progress::log(&format!("task cache {task} {id}: not stored: {e:#}"))
                }
            }
        }
        Ok(json!({ "stored": stored }))
    }
}

/// A config file a linter (or the TypeScript program a type-aware one builds) looks up from a component's dir to the
/// workspace root.
fn is_tool_config(name: &str) -> bool {
    const PREFIXES: [&str; 9] = [
        ".eslint",
        "eslint.config",
        ".oxlint",
        "oxlint",
        "tsconfig",
        "jsconfig",
        ".prettier",
        "prettier.config",
        "biome",
    ];
    name == "package.json"
        || name == ".editorconfig"
        || name == ".browserslistrc"
        || PREFIXES.iter().any(|p| name.starts_with(p))
}

/// `bitx lint`'s results kept per component: its key is the component's dir (every file but node_modules: its
/// files and the config files written into it) and its package's (a workspace component's compiled files), the
/// config files in the dirs above it, the same for every workspace component it depends on (transitively: what a
/// type-aware rule reads), the env (its id, version and code), the workspace's install (the linter's plugins) and
/// config. `--fix` is never cached.
pub struct LintCache {
    store: Store,
    base: Digest,
    root: PathBuf,
    /// id → root dir, every workspace component
    dirs: HashMap<String, String>,
    /// id → its workspace component dependencies (status's), read on first use
    deps: Option<HashMap<String, Vec<String>>>,
    digests: HashMap<String, String>,
    configs: HashMap<String, String>,
}

impl LintCache {
    /// None: the cache is off.
    pub fn new(ws: &Workspace) -> Option<Self> {
        if !enabled() {
            return None;
        }
        let bitmap = ws.bitmap().ok()?;
        Some(LintCache {
            store: Store::new(workspace_dir(ws).join("lint")),
            base: workspace_digest(ws),
            root: ws.root.clone(),
            dirs: bitmap
                .entries
                .iter()
                .map(|e| (e.id().to_string(), e.root_dir().to_string()))
                .collect(),
            deps: None,
            digests: HashMap::new(),
            configs: HashMap::new(),
        })
    }

    fn deps(&mut self, ws: &Workspace) -> &HashMap<String, Vec<String>> {
        if self.deps.is_none() {
            let st = crate::status::status(ws);
            let dirs = &self.dirs;
            let map = match st {
                Ok(st) => st
                    .components
                    .iter()
                    .map(|c| {
                        (
                            c.id.to_string(),
                            c.issues
                                .ordered
                                .components
                                .iter()
                                .map(|d| d.id.to_string())
                                .filter(|d| dirs.contains_key(d))
                                .collect(),
                        )
                    })
                    .collect(),
                Err(e) => {
                    crate::progress::log(&format!("lint cache: no dependencies ({e:#}): every component depends on every other"));
                    let all: Vec<String> = dirs.keys().cloned().collect();
                    dirs.keys().map(|k| (k.clone(), all.clone())).collect()
                }
            };
            self.deps = Some(map);
        }
        self.deps.as_ref().unwrap()
    }

    /// A workspace component's own digest: its dir and its package's dir.
    fn digest(&mut self, id: &str) -> String {
        if let Some(d) = self.digests.get(id) {
            return d.clone();
        }
        let dir = self.dirs.get(id).cloned().unwrap_or_default();
        let pkg = crate::deps::detect::component_package_name(
            &crate::models::ComponentId::parse_scoped(id).0,
        );
        let (own, package) = rayon::join(
            || tree_digest(&tree(&self.root.join(&dir)), None),
            || tree_digest(&tree(&self.root.join("node_modules").join(&pkg)), None),
        );
        let d = format!("{own}:{package}");
        self.digests.insert(id.to_string(), d.clone());
        d
    }

    /// The config files of the dirs from the workspace root down to `dir`'s parent.
    fn configs(&mut self, dir: &str) -> String {
        let parent = Path::new(dir)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if let Some(c) = self.configs.get(&parent) {
            return c.clone();
        }
        let mut d = Digest::default();
        let mut at = self.root.clone();
        let mut levels = vec![at.clone()];
        for part in parent.split('/').filter(|p| !p.is_empty()) {
            at = at.join(part);
            levels.push(at.clone());
        }
        for level in levels {
            let mut names: Vec<String> = std::fs::read_dir(&level)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| is_tool_config(n))
                .collect();
            names.sort();
            for n in names {
                d.part("config", level.join(&n).to_string_lossy().as_bytes())
                    .part(
                        "content",
                        &std::fs::read(level.join(&n)).unwrap_or_default(),
                    );
            }
        }
        let c = d.hex();
        self.configs.insert(parent, c.clone());
        c
    }

    /// A component's key; `env`: what the env host loads the env from (its id, version, main and dirs).
    pub fn key(&mut self, ws: &Workspace, id: &str, env: &Value) -> String {
        let mut closure = BTreeSet::new();
        let mut stack: Vec<String> = self.deps(ws).get(id).cloned().unwrap_or_default();
        while let Some(n) = stack.pop() {
            if n != id && closure.insert(n.clone()) {
                stack.extend(self.deps(ws).get(&n).cloned().unwrap_or_default());
            }
        }
        let mut d = Digest::default();
        d.part("base", self.base.hex().as_bytes())
            .part("tool", b"lint")
            .part("env", env.to_string().as_bytes());
        for k in ["envMain", "coreReactDir", "aspectEnvDir"] {
            if let Some(p) = env[k].as_str().filter(|p| !p.is_empty()) {
                let p = Path::new(p);
                // (an env's main is in its package's dist: the package is the env's code)
                let code = if k == "envMain" {
                    p.ancestors()
                        .find(|a| a.join("package.json").is_file())
                        .unwrap_or(p)
                } else {
                    p
                };
                d.part(k, code_digest(code).as_bytes());
            }
        }
        let dir = self.dirs.get(id).cloned().unwrap_or_default();
        d.part("id", id.as_bytes())
            .part("own", self.digest(id).as_bytes())
            .part("configs", self.configs(&dir).as_bytes());
        for dep in closure {
            d.part("dep", dep.as_bytes())
                .part("dep-digest", self.digest(&dep).as_bytes());
        }
        d.hex()
    }

    pub fn get(&self, id: &str, key: &str) -> Option<Value> {
        self.store.get("lint", id, key).map(|r| r["result"].clone())
    }

    pub fn put(&self, id: &str, key: &str, result: &Value) {
        if let Err(e) = self.store.put(
            "lint",
            id,
            key,
            result,
            None,
            &[],
            &[],
            &serde_json::Map::new(),
        ) {
            crate::progress::log(&format!("lint cache {id}: not stored: {e:#}"));
        }
    }
}

/// A linter's totals over its components' results, as its own are (`legacy`: each component's result): a count is
/// the sum of the components' counts, a `totalComponentsWith<X>` the number of components with a `total<X>`.
pub fn lint_totals<'a>(
    rows: impl Iterator<Item = &'a Value> + Clone,
    keys: &[String],
) -> serde_json::Map<String, Value> {
    keys.iter()
        .map(|k| {
            let n: u64 = match k.strip_prefix("totalComponentsWith") {
                Some(rest) => rows
                    .clone()
                    .filter(|r| r[format!("total{rest}")].as_u64().unwrap_or(0) > 0)
                    .count() as u64,
                None => rows.clone().map(|r| r[k].as_u64().unwrap_or(0)).sum(),
            };
            (k.clone(), json!(n))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_restores_its_files_and_replaces_the_older_one() {
        let tmp =
            std::env::temp_dir().join(format!("bitx-task-cache-{}", uuid::Uuid::new_v4().simple()));
        let capsule = tmp.join("capsule");
        std::fs::create_dir_all(capsule.join("artifacts/preview")).unwrap();
        std::fs::write(capsule.join("artifacts/preview/a.js"), "bundle").unwrap();
        std::fs::write(capsule.join("gone.txt"), "x").unwrap();
        let store = Store::new(tmp.join("store"));
        store
            .put(
                "t",
                "s/c",
                "k1",
                &json!({ "n": 1 }),
                Some(&capsule),
                &["artifacts/preview/a.js".into()],
                &[],
                &Default::default(),
            )
            .unwrap();
        store
            .put(
                "t",
                "s/c",
                "k2",
                &json!({ "n": 2 }),
                Some(&capsule),
                &["artifacts/preview/a.js".into()],
                &["gone.txt".into()],
                &Default::default(),
            )
            .unwrap();
        assert!(
            store.get("t", "s/c", "k1").is_none(),
            "the older entry is replaced"
        );
        let rec = store.get("t", "s/c", "k2").unwrap();
        assert_eq!(rec["result"]["n"], 2);
        let other = tmp.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("gone.txt"), "x").unwrap();
        assert!(store.restore("t", "s/c", "k2", &rec, &other));
        assert_eq!(
            std::fs::read_to_string(other.join("artifacts/preview/a.js")).unwrap(),
            "bundle"
        );
        assert!(!other.join("gone.txt").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_tree_digest_leaves_out_node_modules_and_the_skipped_dir() {
        let tmp =
            std::env::temp_dir().join(format!("bitx-task-tree-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(tmp.join("node_modules/x")).unwrap();
        std::fs::create_dir_all(tmp.join("artifacts")).unwrap();
        std::fs::write(tmp.join("index.js"), "1").unwrap();
        let before = tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR));
        std::fs::write(tmp.join("node_modules/x/index.js"), "2").unwrap();
        std::fs::write(tmp.join("artifacts/out.txt"), "3").unwrap();
        assert_eq!(tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR)), before);
        std::fs::write(tmp.join("preview-1795278221776.js"), "a link file").unwrap();
        let linked = tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR));
        std::fs::rename(
            tmp.join("preview-1795278221776.js"),
            tmp.join("preview-1795278229999.js"),
        )
        .unwrap();
        assert_eq!(
            tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR)),
            linked,
            "a link file's timestamp isn't an input"
        );
        std::fs::write(tmp.join("preview-1795278229999.js"), "another link").unwrap();
        assert_ne!(
            tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR)),
            linked,
            "its content is"
        );
        std::fs::write(tmp.join("index.js"), "changed").unwrap();
        assert_ne!(tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR)), before);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The preview's lookup message for comp1 (reaching comp2) and comp2, with each one's config in `order`.
    fn preview_lookup(reversed: bool) -> Value {
        let config = if reversed {
            json!([["teambit.envs/envs", { "env": "x", "options": { "b": 2, "a": 1 } }]])
        } else {
            json!([["teambit.envs/envs", { "options": { "a": 1, "b": 2 }, "env": "x" }]])
        };
        json!({
            "op": "lookup", "task": { "aspectId": "teambit.preview/preview", "name": "GeneratePreview" }, "env": "teambit.harmony/node",
            "files": true, "together": true, "graph": { "s/comp1": ["s/comp2"], "s/comp2": [] },
            "components": [{ "id": "s/comp1", "config": config }, { "id": "s/comp2", "config": config }],
        })
    }

    fn keys(answer: &Value) -> Vec<String> {
        ["s/comp1", "s/comp2"]
            .iter()
            .map(|id| answer["entries"][id]["key"].as_str().unwrap().to_string())
            .collect()
    }

    /// A build: lookup, the task writing its bundles (and `meanwhile` run while it does), store.
    fn build(cache: &mut BuildCache, caps: &Path, reversed: bool, meanwhile: impl Fn()) -> Value {
        let answer = cache.handle(&preview_lookup(reversed));
        let all_hit = ["s/comp1", "s/comp2"]
            .iter()
            .all(|id| answer["entries"][id]["hit"] == true);
        if !all_hit {
            for c in ["comp1", "comp2"] {
                std::fs::create_dir_all(caps.join(c).join("artifacts/preview")).unwrap();
                std::fs::write(
                    caps.join(c).join("artifacts/preview/bundle.js"),
                    format!("bundle of {c} {}", uuid::Uuid::new_v4()),
                )
                .unwrap();
            }
            meanwhile();
            let components: Vec<Value> = ["s/comp1", "s/comp2"].iter().map(|id| json!({ "id": id, "key": answer["entries"][id]["key"], "result": { "metadata": {} } })).collect();
            cache.handle(&json!({ "op": "store", "task": { "aspectId": "teambit.preview/preview", "name": "GeneratePreview" }, "files": true, "components": components }));
        }
        answer
    }

    fn two_capsules() -> (PathBuf, BuildCache) {
        let tmp = std::env::temp_dir().join(format!(
            "bitx-task-cache-build-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let caps = tmp.join("capsules");
        for c in ["comp1", "comp2"] {
            std::fs::create_dir_all(caps.join(c).join("dist")).unwrap();
            std::fs::write(
                caps.join(c).join("dist/index.js"),
                format!("module.exports = '{c}';"),
            )
            .unwrap();
        }
        let capsules = ["comp1", "comp2"]
            .iter()
            .map(|c| (format!("s/{c}"), caps.join(c)))
            .collect();
        (
            tmp.clone(),
            BuildCache::for_test(tmp.join("store"), capsules),
        )
    }

    /// The key is the same whatever order the host's config objects come in (Bit loads aspects asynchronously), and
    /// a second build reuses the first one's bundles byte for byte.
    #[test]
    fn a_key_doesnt_depend_on_config_key_order_and_a_second_build_reuses_the_bundles() {
        let (tmp, mut cache) = two_capsules();
        let caps = tmp.join("capsules");
        let first = build(&mut cache, &caps, false, || {});
        let bundle = std::fs::read(caps.join("comp1/artifacts/preview/bundle.js")).unwrap();
        std::fs::remove_dir_all(caps.join("comp1/artifacts")).unwrap();
        std::fs::remove_dir_all(caps.join("comp2/artifacts")).unwrap();
        let second = build(&mut cache, &caps, true, || {
            panic!("the second build bundled again")
        });
        assert_eq!(keys(&first), keys(&second));
        assert_eq!(second["entries"]["s/comp1"]["hit"], true, "{second}");
        assert_eq!(
            std::fs::read(caps.join("comp1/artifacts/preview/bundle.js")).unwrap(),
            bundle
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// An input still being written when the key was computed (here: changed while the task ran) leaves the key
    /// unreliable: nothing is kept, and the next build bundles again rather than reuse what another input made.
    #[test]
    fn a_result_whose_inputs_changed_while_the_task_ran_isnt_kept() {
        let (tmp, mut cache) = two_capsules();
        let caps = tmp.join("capsules");
        let dep = caps.join("comp2/dist/index.js");
        build(&mut cache, &caps, false, || {
            std::fs::write(&dep, "module.exports = 'comp2, written late';").unwrap()
        });
        let second = build(&mut cache, &caps, false, || {});
        assert_eq!(second["entries"]["s/comp1"]["hit"], false, "{second}");
        // (this build's inputs held still: the third reuses it)
        let third = build(&mut cache, &caps, false, || {
            panic!("the third build bundled again")
        });
        assert_eq!(third["entries"]["s/comp1"]["hit"], true, "{third}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_level() {
        assert_eq!(
            canonical_json(&json!({ "b": [{ "y": 1, "x": 2 }], "a": null })),
            canonical_json(&json!({ "a": null, "b": [{ "x": 2, "y": 1 }] }))
        );
        assert_ne!(
            canonical_json(&json!([1, 2])),
            canonical_json(&json!([2, 1]))
        );
    }
}
