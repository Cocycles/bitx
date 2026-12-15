//! Workspace config files (legacy's workspace-config-files aspect, `bit ws-config`): the tsconfig,
//! eslint, prettier, oxlint… files editors and tools read, generated from each env's own config writers.
//!
//! The writers are the env's code (`env.workspaceConfig()`): they run in the env host and compute the
//! files. bitx does the rest, as legacy does: per writer kind, the envs' real config files are merged by
//! hash and written into `node_modules/.cache` (or `configsRootDir`); each env gets an "extending" file
//! pointing at its real one, and those are written into the fewest directories that cover the env's
//! components (dedupePaths). A config file the user wrote (not bit-generated) is left alone unless forced.
//!
//! What was written is recorded (`node_modules/.bitx-ws-config.json`: each file and what it points at), so
//! `status` can tell a missing or dangling file - an extending file whose target is gone breaks the
//! editor silently - and a write is skipped when its inputs didn't change.

use crate::platform::Canonical;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use globset::{Glob, GlobSetBuilder};
use serde_json::{json, Value};

use crate::env_host::EnvHost;
use crate::workspace::Workspace;

const ASPECT: &str = "teambit.workspace/workspace-config-files";
const STATE_FILE: &str = ".bitx-ws-config.json";
/// Why a core env's components get no config files (informational: not a failure to act on).
pub const CORE_ENV_NOTE: &str = "a core env: its config writers aren't supported yet";

#[derive(Debug, Default)]
pub struct WsConfigReport {
    /// (writer id, real config files, extending files)
    pub writers: Vec<(String, usize, usize)>,
    /// files written because their content changed (or were missing)
    pub changed: Vec<PathBuf>,
    /// files that were already up to date
    pub unchanged: usize,
    /// config files the user wrote, left as they are
    pub skipped: Vec<PathBuf>,
    /// bit-generated files no longer produced, deleted (`--clean`)
    pub cleaned: Vec<PathBuf>,
    /// envs whose writers couldn't be loaded: (env, why)
    pub envs_failed: Vec<(String, String)>,
    /// nothing changed since the last write
    pub up_to_date: bool,
}

#[derive(Default)]
pub struct WsConfigOptions {
    /// override config files the user wrote
    pub force: bool,
    pub dry_run: bool,
    /// write even when nothing changed since the last write
    pub always: bool,
    /// only these writers (ids: typescript, eslint, prettier, oxlint…)
    pub writers: Option<Vec<String>>,
    /// write the extending files in each component's dir, not the fewest shared dirs
    pub no_dedupe: bool,
    /// afterwards, delete bit-generated files this write didn't produce
    pub clean: bool,
}

/// One env and what the writers need about it.
struct EnvEntry {
    id: String,
    main: PathBuf,
    ids: Vec<String>,
    paths: Vec<String>,
}

/// A writer kind and the envs having it.
struct WriterKind {
    id: String,
    name: String,
    envs: Vec<usize>,
    /// the first env whose writer can merge real config files
    merge_env: Option<usize>,
    /// where its files go (`**/tsconfig.json`): for cleaning
    patterns: Vec<String>,
}

/// The workspace's settings and envs, the writers loaded in the env host.
struct Context {
    host: EnvHost,
    workspace_dir: PathBuf,
    configs_root: PathBuf,
    components_root: Option<String>,
    envs: Vec<EnvEntry>,
    kinds: Vec<WriterKind>,
    envs_failed: Vec<(String, String)>,
    fingerprint: String,
}

/// `teambit.workspace/workspace-config-files.enableWorkspaceConfigWrite`
pub fn enabled(ws: &Workspace) -> bool {
    ws.config()
        .ok()
        .flatten()
        .is_some_and(|c| c[ASPECT]["enableWorkspaceConfigWrite"] == true)
}

fn state_path(ws: &Workspace) -> PathBuf {
    ws.root.join("node_modules").join(STATE_FILE)
}

/// The settings and the envs → components map, and their fingerprint (no env code runs yet).
fn inputs(
    ws: &Workspace,
) -> Result<(
    PathBuf,
    Option<String>,
    BTreeMap<String, (String, Vec<String>, Vec<String>)>,
    String,
)> {
    let config = ws.config()?.unwrap_or(Value::Null);
    let cfg = &config[ASPECT];
    let configs_root = match cfg["configsRootDir"].as_str() {
        Some(d) => ws.root.join(d),
        None => ws.root.join("node_modules").join(".cache"),
    };
    let components_root = components_root_dir(cfg, &config);
    // env → (version, component ids, component dirs)
    let mut by_env: BTreeMap<String, (String, Vec<String>, Vec<String>)> = BTreeMap::new();
    for (id, root_dir, env) in crate::compile::component_envs(ws)? {
        let Some((env_id, ver)) = env else { continue };
        let e = by_env
            .entry(env_id)
            .or_insert_with(|| (ver, Vec::new(), Vec::new()));
        e.1.push(id.to_string());
        e.2.push(root_dir);
    }
    let mut h = String::from("ws-config2\n");
    h.push_str(&format!(
        "{}\n{}\n",
        configs_root.display(),
        components_root.clone().unwrap_or_default()
    ));
    for (env, (ver, ids, paths)) in &by_env {
        h.push_str(&format!(
            "{env}@{ver}:{}:{}\n",
            ids.join(","),
            paths.join(",")
        ));
    }
    Ok((
        configs_root,
        components_root,
        by_env,
        crate::hash::sha1_hex(h.as_bytes()),
    ))
}

/// Load every env's config writers in the env host.
fn load(ws: &Workspace) -> Result<Context> {
    let (configs_root, components_root, by_env, fingerprint) = inputs(ws)?;
    let nm = ws.root.join("node_modules");
    let host = EnvHost::new();
    let mut envs: Vec<EnvEntry> = Vec::new();
    let mut kinds: Vec<WriterKind> = Vec::new();
    let mut envs_failed = Vec::new();
    for (env_id, (ver, ids, paths)) in &by_env {
        if crate::env_policy::is_core_env(env_id) {
            // core envs ship inside Bit's runtime; their writers aren't loadable on their own (yet)
            envs_failed.push((env_id.clone(), CORE_ENV_NOTE.into()));
            continue;
        }
        let pkg = crate::deps::detect::component_package_name(
            &crate::models::ComponentId::parse_scoped(env_id).0,
        );
        let dir = crate::compile::find_package_version(&nm, &pkg, ver)
            .or_else(|| crate::compile::find_package_version(&nm, &pkg, ""));
        let Some(main) = dir.as_deref().and_then(crate::compile::env_main_file) else {
            // installed but without its build: a workspace env not compiled yet
            let why = if dir.is_some() {
                crate::cmds!("not built yet (run {BIT} compile)")
            } else {
                crate::cmds!("not installed (run {BIT} install)")
            };
            envs_failed.push((env_id.clone(), why.into()));
            continue;
        };
        let r = match host.call(json!({ "type": "ws-writers", "envId": env_id, "envMain": main })) {
            Ok(r) => r,
            Err(e) => {
                envs_failed.push((
                    env_id.clone(),
                    format!("{e:#}")
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                ));
                continue;
            }
        };
        let idx = envs.len();
        for w in r["writers"].as_array().into_iter().flatten() {
            let Some(wid) = w["id"].as_str() else {
                continue;
            };
            let pos = match kinds.iter().position(|k| k.id == wid) {
                Some(p) => p,
                None => {
                    kinds.push(WriterKind {
                        id: wid.into(),
                        name: w["name"].as_str().unwrap_or(wid).into(),
                        envs: vec![],
                        merge_env: None,
                        patterns: vec![],
                    });
                    kinds.len() - 1
                }
            };
            let k = &mut kinds[pos];
            k.envs.push(idx);
            if w["hasMerge"] == true && k.merge_env.is_none() {
                k.merge_env = Some(idx);
            }
            for p in w["patterns"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str())
            {
                if !k.patterns.iter().any(|x| x == p) {
                    k.patterns.push(p.into());
                }
            }
        }
        envs.push(EnvEntry {
            id: env_id.clone(),
            main,
            ids: ids.clone(),
            paths: paths.clone(),
        });
    }
    kinds.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Context {
        host,
        workspace_dir: ws.root.clone(),
        configs_root,
        components_root,
        envs,
        kinds,
        envs_failed,
        fingerprint,
    })
}

impl Context {
    fn call(&self, ty: &str, writer: &str, env: &EnvEntry, extra: Value) -> Result<Value> {
        let mut job = json!({
            "type": ty,
            "envId": env.id,
            "envMain": env.main,
            "writerId": writer,
            "envMap": { "ids": env.ids, "paths": env.paths },
            "configsRootDir": self.configs_root,
            "workspaceDir": self.workspace_dir,
        });
        if let (Some(j), Some(x)) = (job.as_object_mut(), extra.as_object()) {
            for (k, v) in x {
                j.insert(k.clone(), v.clone());
            }
        }
        self.host.call(job)
    }

    /// Whether `path` was generated by bit, as the writer tells (None: the writer can't tell).
    fn is_bit_generated(&self, kind: &WriterKind, path: &Path) -> Result<Option<bool>> {
        let Some(&e) = kind.envs.first() else {
            return Ok(None);
        };
        let r = self.call(
            "ws-is-bit-generated",
            &kind.id,
            &self.envs[e],
            json!({ "filePath": path }),
        )?;
        Ok((r["known"] == true).then(|| r["generated"] == true))
    }

    /// The workspace files matching the writers' patterns (not under node_modules, .git, .bit).
    fn matching_files(&self, kind: &WriterKind) -> Vec<PathBuf> {
        let mut b = GlobSetBuilder::new();
        for p in &kind.patterns {
            if let Ok(g) = Glob::new(p) {
                b.add(g);
            }
        }
        let Ok(set) = b.build() else { return vec![] };
        let walker = ignore::WalkBuilder::new(&self.workspace_dir)
            .hidden(false)
            .git_ignore(false)
            .ignore(false)
            .filter_entry(|e| {
                !matches!(
                    e.file_name().to_str(),
                    Some("node_modules" | ".git" | ".bit")
                )
            })
            .build();
        walker
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .filter(|e| {
                e.path()
                    .strip_prefix(&self.workspace_dir)
                    .is_ok_and(|rel| set.is_match(rel))
            })
            .map(|e| e.into_path())
            .collect()
    }
}

pub fn write(ws: &Workspace, opts: &WsConfigOptions) -> Result<WsConfigReport> {
    let mut report = WsConfigReport::default();
    // skip when nothing changed and every file is still there
    if !opts.always && !opts.dry_run && !opts.clean && opts.writers.is_none() {
        let (_, _, _, fingerprint) = inputs(ws)?;
        if let Some(state) = read_state(ws) {
            if state["fingerprint"] == fingerprint.as_str()
                && state_files(&state)
                    .iter()
                    .all(|(p, t)| p.exists() && t.as_ref().is_none_or(|t| t.exists()))
            {
                report.up_to_date = true;
                return Ok(report);
            }
        }
    }
    let ctx = load(ws)?;
    report.envs_failed = ctx.envs_failed.clone();
    // (path, the real file it extends)
    let mut written: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for kind in ctx
        .kinds
        .iter()
        .filter(|k| opts.writers.as_ref().is_none_or(|w| w.contains(&k.id)))
    {
        let (real, ext) = write_kind(&ctx, kind, opts, &mut report, &mut written)?;
        report.writers.push((kind.id.clone(), real, ext));
    }
    if opts.clean {
        let keep: BTreeSet<&PathBuf> = written.iter().map(|(p, _)| p).collect();
        for kind in ctx
            .kinds
            .iter()
            .filter(|k| opts.writers.as_ref().is_none_or(|w| w.contains(&k.id)))
        {
            for path in ctx.matching_files(kind) {
                if keep.contains(&path) || ctx.is_bit_generated(kind, &path)? != Some(true) {
                    continue;
                }
                if !opts.dry_run {
                    fs::remove_file(&path)?;
                }
                report.cleaned.push(path);
            }
        }
    }
    // complete despite a core env (its writers aren't supported: else every install would write again);
    // an env that failed otherwise (not built or installed yet) leaves it incomplete: no fingerprint, so
    // the next write runs again instead of taking these files for all of them
    if !opts.dry_run && opts.writers.is_none() {
        let files: Vec<Value> = written
            .iter()
            .map(|(p, t)| json!({ "path": p, "target": t }))
            .collect();
        let failed: Vec<&(String, String)> = ctx
            .envs_failed
            .iter()
            .filter(|(_, w)| w != CORE_ENV_NOTE)
            .collect();
        let fingerprint = if failed.is_empty() {
            Value::from(ctx.fingerprint.as_str())
        } else {
            Value::Null
        };
        fs::write(
            state_path(ws),
            serde_json::to_vec_pretty(
                &json!({ "fingerprint": fingerprint, "files": files, "envsFailed": failed }),
            )?,
        )?;
    }
    Ok(report)
}

/// One writer kind: real files, then extending files. Returns (real, extending) counts.
fn write_kind(
    ctx: &Context,
    kind: &WriterKind,
    opts: &WsConfigOptions,
    report: &mut WsConfigReport,
    written: &mut Vec<(PathBuf, Option<PathBuf>)>,
) -> Result<(usize, usize)> {
    let wid = kind.id.as_str();
    // real config files: per env, merged by hash (mergeConfigFiles of the first writer having one)
    let mut real: BTreeMap<String, (Vec<usize>, Value)> = BTreeMap::new();
    let mut real_order: Vec<String> = Vec::new();
    for &i in &kind.envs {
        let r = ctx.call("ws-calc", wid, &ctx.envs[i], json!({}))?;
        for f in r["files"].as_array().into_iter().flatten() {
            let content = f["content"].as_str().unwrap_or_default().to_string();
            let hash = f["hash"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| crate::hash::sha1_hex(content.as_bytes()));
            let file = json!({ "name": f["name"], "content": content, "hash": hash });
            match real.get_mut(&hash) {
                Some((ids, current)) => {
                    ids.push(i);
                    if let Some(m) = kind.merge_env {
                        let merged = ctx.call(
                            "ws-merge",
                            wid,
                            &ctx.envs[m],
                            json!({ "a": current, "b": file }),
                        )?;
                        if let Some(c) = merged["content"].as_str() {
                            current["content"] = c.into();
                        }
                    }
                }
                None => {
                    real_order.push(hash.clone());
                    real.insert(hash, (vec![i], file));
                }
            }
        }
    }
    let mut written_real: BTreeMap<String, (Vec<usize>, Value)> = BTreeMap::new();
    for hash in &real_order {
        let (ids, file) = &real[hash];
        let name = file["name"]
            .as_str()
            .unwrap_or_default()
            .replace("{hash}", hash);
        let path = ctx.configs_root.join(&name);
        put(
            &path,
            file["content"].as_str().unwrap_or_default(),
            opts.dry_run,
            report,
        )?;
        written.push((path.clone(), None));
        written_real.insert(
            hash.clone(),
            (
                ids.clone(),
                json!({ "name": name, "hash": hash, "content": file["content"], "filePath": path }),
            ),
        );
    }

    // extending files: per env, indexed by hash
    let mut extending: BTreeMap<String, (Vec<usize>, Value)> = BTreeMap::new();
    for &i in &kind.envs {
        let mine: Vec<Value> = written_real
            .values()
            .filter(|(ids, _)| ids.contains(&i))
            .map(|(_, f)| f.clone())
            .collect();
        let r = ctx.call(
            "ws-extending",
            wid,
            &ctx.envs[i],
            json!({ "writtenConfigFiles": mine }),
        )?;
        let Some(f) = r["file"].as_object() else {
            continue;
        };
        let content = f
            .get("content")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_string();
        let hash = f
            .get("hash")
            .and_then(|h| h.as_str())
            .map(String::from)
            .unwrap_or_else(|| crate::hash::sha1_hex(content.as_bytes()));
        let mut file = Value::Object(f.clone());
        file["hash"] = hash.clone().into();
        match extending.get_mut(&hash) {
            Some((ids, _)) => ids.push(i),
            None => {
                extending.insert(hash, (vec![i], file));
            }
        }
    }
    // the dirs: the fewest covering each env's components, or each component's own (--no-dedupe)
    let comp_hash: BTreeMap<String, String> = extending
        .iter()
        .flat_map(|(hash, (ids, _))| {
            ids.iter()
                .flat_map(|&i| ctx.envs[i].paths.iter().map(|p| (p.clone(), hash.clone())))
        })
        .collect();
    let mut deduped: Vec<(String, Vec<String>)> = if opts.no_dedupe {
        let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (p, h) in &comp_hash {
            m.entry(h.clone()).or_default().push(p.clone());
        }
        m.into_iter().collect()
    } else {
        dedupe_paths(&comp_hash, ctx.components_root.as_deref())
    };

    // postProcessExtendingConfigFiles: a writer may change the file, or give some paths their own
    for &i in &kind.envs {
        let Some(hash) = extending
            .iter()
            .find(|(_, (ids, _))| ids.contains(&i))
            .map(|(h, _)| h.clone())
        else {
            continue;
        };
        let Some(pos) = deduped.iter().position(|(h, _)| *h == hash) else {
            continue;
        };
        let paths = deduped[pos].1.clone();
        let file = extending[&hash].1.clone();
        let r = ctx.call(
            "ws-postprocess",
            wid,
            &ctx.envs[i],
            json!({ "extendingConfigFile": file, "paths": paths }),
        )?;
        match &r["result"] {
            Value::String(content) => {
                if let Some((_, f)) = extending.get_mut(&hash) {
                    f["content"] = content.clone().into();
                }
            }
            Value::Array(per_path) => {
                for one in per_path {
                    let (Some(path), Some(content)) =
                        (one["path"].as_str(), one["content"].as_str())
                    else {
                        continue;
                    };
                    deduped[pos].1.retain(|p| p != path);
                    let new_hash = crate::hash::sha1_hex(content.as_bytes());
                    let mut copy = extending[&hash].clone();
                    copy.1["content"] = content.into();
                    extending.insert(new_hash.clone(), copy);
                    match deduped.iter_mut().find(|(h, _)| *h == new_hash) {
                        Some((_, ps)) => ps.push(path.to_string()),
                        None => deduped.push((new_hash, vec![path.to_string()])),
                    }
                }
            }
            _ => {}
        }
    }

    // the extending files, leaving the user's own config files alone
    let mut n_ext = 0;
    for (hash, paths) in &deduped {
        let Some((_, file)) = extending.get(hash) else {
            continue;
        };
        let name = file["name"]
            .as_str()
            .unwrap_or_default()
            .replace("{hash}", hash);
        let target = &file["extendingTarget"];
        let target_path = PathBuf::from(target["filePath"].as_str().unwrap_or_default());
        let target_name = target["name"].as_str().unwrap_or_default();
        for p in paths {
            let path = ctx.workspace_dir.join(p).join(&name);
            let reference = if file["useAbsPaths"] == true {
                target_path.to_string_lossy().to_string()
            } else {
                // legacy writes `./${relative}` (also before `../`)
                format!(
                    "./{}",
                    relative(path.parent().unwrap_or(&ctx.workspace_dir), &target_path)
                )
            };
            let content = file["content"]
                .as_str()
                .unwrap_or_default()
                .replace(&format!("{{{target_name}}}"), &reference);
            if !opts.force && path.exists() && ctx.is_bit_generated(kind, &path)? == Some(false) {
                report.skipped.push(path);
                continue;
            }
            put(&path, &content, opts.dry_run, report)?;
            written.push((path, Some(target_path.clone())));
            n_ext += 1;
        }
    }
    Ok((real_order.len(), n_ext))
}

/// Write a file unless its content is already there (editors' TS servers restart on every write).
fn put(path: &Path, content: &str, dry_run: bool, report: &mut WsConfigReport) -> Result<()> {
    if fs::read_to_string(path).is_ok_and(|c| c == content) {
        report.unchanged += 1;
        return Ok(());
    }
    if !dry_run {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(path, content).map_err(|e| anyhow!("writing {}: {e}", path.display()))?;
    }
    report.changed.push(path.to_path_buf());
    Ok(())
}

pub struct CleanOptions {
    pub writers: Option<Vec<String>>,
    pub dry_run: bool,
}

/// The bit-generated config files in the workspace (only those their writer confirms as bit-generated -
/// stricter than legacy, which deletes every match when a writer can't tell). Deleted unless `dry_run`.
pub fn clean(ws: &Workspace, opts: &CleanOptions) -> Result<(Vec<PathBuf>, Vec<(String, String)>)> {
    let ctx = load(ws)?;
    let mut paths = Vec::new();
    for kind in ctx
        .kinds
        .iter()
        .filter(|k| opts.writers.as_ref().is_none_or(|w| w.contains(&k.id)))
    {
        for path in ctx.matching_files(kind) {
            if ctx.is_bit_generated(kind, &path)? == Some(true) {
                paths.push(path);
            }
        }
    }
    // the base files bitx recorded writing (in the configs root: always bit's own)
    if opts.writers.is_none() {
        if let Some(state) = read_state(ws) {
            for (p, target) in state_files(&state) {
                if target.is_none() && p.starts_with(&ctx.configs_root) && p.exists() {
                    paths.push(p);
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    if !opts.dry_run {
        for p in &paths {
            fs::remove_file(p)?;
        }
        let _ = fs::remove_file(state_path(ws));
    }
    Ok((paths, ctx.envs_failed))
}

/// Each env's config writers: (env, [(writer id, name)]), and envs that couldn't be loaded.
pub fn list(
    ws: &Workspace,
) -> Result<(Vec<(String, Vec<(String, String)>)>, Vec<(String, String)>)> {
    let ctx = load(ws)?;
    let out = ctx
        .envs
        .iter()
        .enumerate()
        .map(|(i, e)| {
            (
                e.id.clone(),
                ctx.kinds
                    .iter()
                    .filter(|k| k.envs.contains(&i))
                    .map(|k| (k.id.clone(), k.name.clone()))
                    .collect(),
            )
        })
        .collect();
    Ok((out, ctx.envs_failed))
}

#[derive(Debug, Default)]
pub struct WsConfigStatus {
    pub enabled: bool,
    /// a write was recorded
    pub written: bool,
    /// the envs or component dirs changed since the last write
    pub stale: bool,
    pub files: usize,
    /// recorded files that are gone
    pub missing: Vec<PathBuf>,
    /// extending files whose target is gone (the editor falls back to defaults)
    pub dangling: Vec<(PathBuf, PathBuf)>,
    /// envs whose files the last write couldn't produce, and why
    pub envs_failed: Vec<(String, String)>,
}

/// What the last write left, without running env code.
pub fn status(ws: &Workspace) -> Result<WsConfigStatus> {
    let mut st = WsConfigStatus {
        enabled: enabled(ws),
        ..Default::default()
    };
    let Some(state) = read_state(ws) else {
        return Ok(st);
    };
    st.written = true;
    let (_, _, _, fingerprint) = inputs(ws)?;
    st.envs_failed = state["envsFailed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some((e[0].as_str()?.to_string(), e[1].as_str()?.to_string())))
        .collect();
    st.stale = st.envs_failed.is_empty() && state["fingerprint"] != fingerprint.as_str();
    for (path, target) in state_files(&state) {
        st.files += 1;
        if !path.exists() {
            st.missing.push(path);
        } else if let Some(t) = target.filter(|t| !t.exists()) {
            st.dangling.push((path, t));
        }
    }
    Ok(st)
}

fn read_state(ws: &Workspace) -> Option<Value> {
    serde_json::from_slice(&fs::read(state_path(ws)).ok()?).ok()
}

/// (file, the real file it extends) as recorded (older records: paths only).
fn state_files(state: &Value) -> Vec<(PathBuf, Option<PathBuf>)> {
    state["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| match f {
            Value::String(p) => Some((PathBuf::from(p), None)),
            Value::Object(o) => Some((
                PathBuf::from(o.get("path")?.as_str()?),
                o.get("target").and_then(|t| t.as_str()).map(PathBuf::from),
            )),
            _ => None,
        })
        .collect()
}

/// `componentsRootDir`, else (with `useDefaultDirectory`) `defaultDirectory` up to its first `{…}`.
fn components_root_dir(cfg: &Value, config: &Value) -> Option<String> {
    if let Some(d) = cfg["componentsRootDir"].as_str() {
        let d = d
            .trim_start_matches("./")
            .trim_start_matches('/')
            .trim_end_matches('/');
        if !d.is_empty() {
            return Some(d.to_string());
        }
    }
    if cfg["useDefaultDirectory"] != true {
        return None;
    }
    let default_dir = config["teambit.workspace/workspace"]["defaultDirectory"].as_str()?;
    let fixed: Vec<&str> = default_dir
        .split('/')
        .take_while(|s| !s.starts_with('{'))
        .collect();
    Some(fixed.join("/")).filter(|s| !s.is_empty())
}

/// legacy's dedupePaths: for each dir above the components, the env (file hash) most of its components
/// use (none on a tie); a file goes where its env differs from the parent dir's. Returns (hash, dirs).
fn dedupe_paths(
    comp_hash: &BTreeMap<String, String>,
    components_root: Option<&str>,
) -> Vec<(String, Vec<String>)> {
    if comp_hash.is_empty() {
        return Vec::new();
    }
    let all: Vec<&String> = comp_hash.keys().collect();
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for p in &all {
        let mut cur = p.to_string();
        while cur != "." && !cur.is_empty() {
            dirs.insert(cur.clone());
            cur = parent(&cur);
        }
    }
    let dirs: Vec<String> = match components_root {
        None => {
            let mut d: Vec<String> = dirs.into_iter().collect();
            d.push(".".into());
            d
        }
        Some(root) => dirs.into_iter().filter(|d| d.starts_with(root)).collect(),
    };
    let mut best: BTreeMap<String, Option<String>> = BTreeMap::new();
    for dir in &dirs {
        if let Some(h) = comp_hash.get(dir) {
            best.insert(dir.clone(), Some(h.clone()));
            continue;
        }
        let under: Vec<&&String> = if dir == "." {
            all.iter().collect()
        } else {
            all.iter()
                .filter(|p| p.starts_with(&format!("{dir}/")))
                .collect()
        };
        let mut count: BTreeMap<&String, usize> = BTreeMap::new();
        for p in under {
            *count.entry(&comp_hash[p.as_str()]).or_default() += 1;
        }
        let max = count.values().copied().max().unwrap_or(0);
        let top: Vec<&&String> = count
            .iter()
            .filter(|(_, n)| **n == max)
            .map(|(h, _)| h)
            .collect();
        best.insert(
            dir.clone(),
            if top.len() == 1 {
                Some((*top[0]).clone())
            } else {
                None
            },
        );
    }
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (dir, h) in &best {
        let Some(h) = h else { continue };
        let parent_h = best.get(&parent(dir)).cloned().flatten();
        if dir == "." || parent_h.as_ref() != Some(h) {
            out.entry(h.clone()).or_default().push(dir.clone());
        }
    }
    out.into_iter().collect()
}

fn parent(p: &str) -> String {
    match p.rfind('/') {
        Some(i) => p[..i].to_string(),
        None => ".".into(),
    }
}

/// `to` relative to the directory `from` (both absolute).
fn relative(from: &Path, to: &Path) -> String {
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = std::iter::repeat_n("..".to_string(), f.len() - common).collect();
    parts.extend(
        t[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().to_string()),
    );
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupes_like_legacy() {
        // legacy's example: ui/* on env 1, p/a* on env 2, p/n1 on env 3
        let m: BTreeMap<String, String> = [
            ("ui/button", "h1"),
            ("ui/form", "h1"),
            ("p/a1", "h2"),
            ("p/a2", "h2"),
            ("p/n1", "h3"),
        ]
        .iter()
        .map(|(p, h)| (p.to_string(), h.to_string()))
        .collect();
        let d: BTreeMap<String, Vec<String>> = dedupe_paths(&m, None).into_iter().collect();
        assert_eq!(d["h1"], vec!["ui".to_string()]);
        assert_eq!(d["h2"], vec!["p".to_string()]);
        assert_eq!(d["h3"], vec!["p/n1".to_string()]);
    }

    #[test]
    fn relative_paths() {
        assert_eq!(
            relative(
                Path::new("/w/a/b"),
                Path::new("/w/node_modules/.cache/t.json")
            ),
            "../../node_modules/.cache/t.json"
        );
        assert_eq!(
            relative(Path::new("/w"), Path::new("/w/node_modules/.cache/t.json")),
            "node_modules/.cache/t.json"
        );
    }

    #[test]
    fn reads_old_and_new_state() {
        let s = json!({ "files": ["/a", { "path": "/b", "target": "/c" }] });
        let f = state_files(&s);
        assert_eq!(f[0], (PathBuf::from("/a"), None));
        assert_eq!(f[1], (PathBuf::from("/b"), Some(PathBuf::from("/c"))));
    }
}

const TS_PROJECTS_FILE: &str = "bitx-ts-projects.json";
/// bump when what ts_projects adds to the env's config changes (types, paths…)
const TS_PROJECTS_VERSION: &str = "10";

/// Each component dir → the tsconfig of its env's TypeScript project (the env writer's real file, in the configs
/// dir). Written automatically and cached by the workspace's envs fingerprint, so a check doesn't load envs
/// again until they or their components change. Only the real files are written (never into component dirs), so
/// it works with workspace config writing off too. `compilerOptions.types` is set when the env leaves it out:
/// every installed `@types` package, as TypeScript 5 included them (6 includes none by default).
pub fn ts_projects(ws: &Workspace) -> Result<(BTreeMap<String, PathBuf>, Vec<(String, String)>)> {
    let (configs_root, _, by_env, fingerprint) = inputs(ws)?;
    // what bitx adds to the env's config is part of it too, and so is the installed Bit: core envs' tsconfigs
    // point into its package (an upgrade leaves the old typings' paths dangling)
    let bit = ws
        .root
        .join("node_modules")
        .join(crate::install::BIT_RUNTIME)
        .canonical()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let fingerprint = format!("{fingerprint}:{TS_PROJECTS_VERSION}:{bit}");
    let state_path = ws
        .root
        .join("node_modules")
        .join(".cache")
        .join(TS_PROJECTS_FILE);
    if let Some(state) = crate::repo::read_json_opt(&state_path).ok().flatten() {
        if state["fingerprint"] == fingerprint.as_str() {
            let map: BTreeMap<String, PathBuf> = state["projects"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), PathBuf::from(v.as_str()?))))
                .collect();
            if map.values().all(|p| p.exists()) {
                let failed = state["envsFailed"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| Some((x[0].as_str()?.to_string(), x[1].as_str()?.to_string())))
                    .collect();
                return Ok((map, failed));
            }
        }
    }
    let ctx = load(ws)?;
    let mut projects: BTreeMap<String, PathBuf> = BTreeMap::new();
    let all_types = installed_types(&ws.root.join("node_modules"));
    let mut envs_failed = ctx.envs_failed.clone();
    // core envs: their tsconfig from the installed Bit runtime
    for (env_id, (_, _, paths)) in &by_env {
        if !crate::env_policy::is_core_env(env_id) {
            continue;
        }
        let Some(t) = core_env_tsconfig(ws, &configs_root, env_id, &all_types)? else {
            continue;
        };
        envs_failed.retain(|(e, _)| e != env_id);
        for p in paths {
            projects.insert(p.clone(), t.clone());
        }
    }
    // aspect-based envs (an older env: an aspect whose provider registers an env built on React's, no *.bit-env.js -
    // no config writers to ask): checked with the React env's tsconfig, as legacy checks them (their `useTypescript`
    // dev config isn't what legacy's check-types reads). Without one they were checked with TypeScript's defaults
    // (ES5: "can only be iterated ... with a '--target' of es2015" where legacy reports nothing)
    {
        let nm = ws.root.join("node_modules");
        let bitmap = ws.bitmap()?;
        for (env_id, (ver, _, paths)) in &by_env {
            if crate::env_policy::is_core_env(env_id)
                || paths.iter().all(|p| projects.contains_key(p))
            {
                continue;
            }
            let Ok(job) = crate::defender::env_job_base(ws, &nm, &bitmap, env_id, ver) else {
                continue;
            };
            if job["aspectEnvDir"].is_null() {
                continue;
            }
            let Some(t) = core_env_tsconfig(ws, &configs_root, "teambit.react/react", &all_types)?
            else {
                continue;
            };
            envs_failed.retain(|(e, _)| e != env_id);
            for p in paths {
                projects.insert(p.clone(), t.clone());
            }
        }
    }
    let Some(kind) = ctx.kinds.iter().find(|k| k.id == "typescript") else {
        return save_ts_projects(&state_path, &fingerprint, projects, envs_failed);
    };
    for &i in &kind.envs {
        let env = &ctx.envs[i];
        let r = match ctx.call("ws-calc", &kind.id, env, json!({})) {
            Ok(r) => r,
            Err(_) => continue,
        };
        // TypeScript 5's default: every installed @types (skipLibCheck keeps overlapping ones quiet)
        let env_types = all_types.clone();
        let mut tsconfig: Option<PathBuf> = None;
        for f in r["files"].as_array().into_iter().flatten() {
            let content = f["content"].as_str().unwrap_or_default().to_string();
            let hash = f["hash"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| crate::hash::sha1_hex(content.as_bytes()));
            let name = f["name"]
                .as_str()
                .unwrap_or_default()
                .replace("{hash}", &hash);
            let mut content = content;
            if name.ends_with(".json") {
                if let Ok(mut v) = crate::workspace::jsonc::parse(&content) {
                    if v["compilerOptions"].is_object()
                        && v["compilerOptions"].get("types").is_none()
                    {
                        v["compilerOptions"]["types"] = json!(env_types);
                    }
                    // one copy of React's types: Bit's own aspects (linked from the installed Bit) carry theirs,
                    // which may be another major than the workspace's - every `react` resolves to the workspace's
                    if v["compilerOptions"].is_object()
                        && v["compilerOptions"].get("paths").is_none()
                    {
                        let paths = single_copy_paths(ws);
                        if !paths.is_empty() {
                            v["compilerOptions"]["paths"] = Value::Object(paths);
                        }
                    }
                    content = serde_json::to_string_pretty(&v)?;
                }
            }
            let name = if name.ends_with(".json") {
                name.replace(
                    ".json",
                    &format!(".{}.json", &crate::hash::sha1_hex(env.id.as_bytes())[..8]),
                )
            } else {
                name
            };
            let path = configs_root.join(&name);
            let mut report = WsConfigReport::default();
            put(&path, &content, false, &mut report)?;
            if name.ends_with(".json") && tsconfig.is_none() {
                tsconfig = Some(path);
            }
        }
        if let Some(t) = tsconfig {
            for p in &env.paths {
                projects.insert(p.clone(), t.clone());
            }
        }
    }
    save_ts_projects(&state_path, &fingerprint, projects, envs_failed)
}

fn save_ts_projects(
    state_path: &Path,
    fingerprint: &str,
    projects: BTreeMap<String, PathBuf>,
    envs_failed: Vec<(String, String)>,
) -> Result<(BTreeMap<String, PathBuf>, Vec<(String, String)>)> {
    let failed: Vec<Value> = envs_failed.iter().map(|(e, w)| json!([e, w])).collect();
    fs::create_dir_all(state_path.parent().unwrap())?;
    fs::write(
        state_path,
        serde_json::to_vec_pretty(
            &json!({ "fingerprint": fingerprint, "projects": projects, "envsFailed": failed }),
        )?,
    )?;
    Ok((projects, envs_failed))
}

/// A core env's tsconfig for type checking: its compilerOptions from the installed Bit runtime (the aspect
/// env's own; react's for react and node), with the react env's global declarations (style/asset modules).
/// Only the options: the runtime file's `include` would pull Bit's own sources into every check.
fn core_env_tsconfig(
    ws: &Workspace,
    configs_root: &Path,
    env_id: &str,
    types: &[String],
) -> Result<Option<PathBuf>> {
    let Ok(bit) = ws
        .root
        .join("node_modules")
        .join(crate::install::BIT_RUNTIME)
        .canonical()
    else {
        return Ok(None);
    };
    let Some(teambit) = bit.parent() else {
        return Ok(None);
    };
    let file = match env_id {
        "teambit.harmony/aspect" | "teambit.harmony/envs/core-aspect-env" | "teambit.envs/env" => {
            teambit.join("aspect/dist/typescript/tsconfig.json")
        }
        _ => teambit.join("react/dist/typescript/tsconfig.json"),
    };
    let Ok(text) = fs::read_to_string(&file) else {
        return Ok(None);
    };
    let Ok(base) = crate::workspace::jsonc::parse(&text) else {
        return Ok(None);
    };
    let mut options = base["compilerOptions"].clone();
    if !options.is_object() {
        return Ok(None);
    }
    if options.get("types").is_none() {
        options["types"] = json!(types);
    }
    let paths = single_copy_paths(ws);
    if options.get("paths").is_none() && !paths.is_empty() {
        options["paths"] = Value::Object(paths);
    }
    let files: Vec<String> = ["style.d.ts", "asset.d.ts"]
        .iter()
        .map(|f| teambit.join("react/dist/typescript").join(f))
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let content =
        serde_json::to_string_pretty(&json!({ "compilerOptions": options, "files": files }))?;
    let path = configs_root.join(format!(
        "tsconfig.bit.core.{}.json",
        &crate::hash::sha1_hex(format!("{env_id}\n{content}").as_bytes())[..8]
    ));
    put(&path, &content, false, &mut WsConfigReport::default())?;
    Ok(Some(path))
}

/// `@types/*` packages in a node_modules (scoped ones as `scope__name`, how TypeScript names them), ordered.
/// Without a declaration of their own, Jasmine's globals aren't included next to Jest's: Jest re-exports a
/// Jasmine-like API, and the two `expect`s together break Jest specs (an installed @types/jasmine is usually
/// some package's dependency hoisted to the root, not what the components test with).
pub(crate) fn installed_types(nm: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(nm.join("@types"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.'))
        .collect();
    if out.iter().any(|t| t == "jest") {
        out.retain(|t| t != "jasmine");
    }
    order_types(out)
}

/// When two type packages declare the same global (`it`, `expect`: jest, mocha, jasmine), the first one loaded
/// wins (skipLibCheck hides the clash): Jest's first (what Bit envs test with), then the rest by name.
pub(crate) fn order_types(mut types: Vec<String>) -> Vec<String> {
    let rank = |t: &str| match t {
        "jest" => 0,
        "testing-library__jest-dom" => 1,
        "jasmine" | "mocha" => 3,
        _ => 2,
    };
    types.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.cmp(b)));
    types.dedup();
    types
}

/// `paths` pinning `react`/`react-dom` (and their subpaths) to the workspace's own `@types`, when installed: one copy
/// of React's types, whatever another package (Bit's own aspects…) brings.
pub(crate) fn single_copy_paths(ws: &Workspace) -> serde_json::Map<String, Value> {
    let nm = ws.root.join("node_modules");
    let mut out = serde_json::Map::new();
    for pkg in ["react", "react-dom"] {
        let dir = nm.join("@types").join(pkg);
        if dir.join("package.json").is_file() {
            out.insert(pkg.into(), json!([dir]));
            out.insert(format!("{pkg}/*"), json!([dir.join("*")]));
        }
    }
    out
}

/// `paths` pinning `@teambit/harmony` (and its subpaths) to the copy Bit itself runs with, when the workspace links Bit:
/// legacy links the workspace's `node_modules/@teambit/harmony` to Bit's own (DependencyLinker's harmonyLink), and Bit
/// loads every aspect with its own harmony - so a component's aspect manifest typed against the workspace's copy (or a
/// package's nested older one) doesn't clash with the core aspects' (`Types have separate declarations of a private
/// property 'registerFn'`). Applies to every project, the envs' tsconfigs included.
pub(crate) fn bit_harmony_paths(ws: &Workspace) -> serde_json::Map<String, Value> {
    bit_harmony_paths_at(&ws.root)
}

fn bit_harmony_paths_at(root: &std::path::Path) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    let Ok(bit) = root.join("node_modules/@teambit/bit").canonical() else {
        return out;
    };
    let Some(harmony) = bit
        .parent()
        .map(|d| d.join("harmony"))
        .and_then(|h| h.canonical().ok())
    else {
        return out;
    };
    if harmony.join("package.json").is_file() {
        out.insert("@teambit/harmony".into(), json!([harmony]));
        out.insert("@teambit/harmony/*".into(), json!([harmony.join("*")]));
    }
    out
}

#[cfg(all(test, unix))]
mod harmony_paths_tests {
    use crate::platform::Canonical;

    #[test]
    fn harmony_resolves_to_the_copy_bit_runs_with() {
        let t = std::env::temp_dir().join(format!("bitx-harmony-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let store = t.join("store/node_modules/@teambit");
        std::fs::create_dir_all(store.join("bit")).unwrap();
        std::fs::create_dir_all(store.join("harmony")).unwrap();
        std::fs::write(store.join("harmony/package.json"), "{}").unwrap();
        let ws = t.join("ws");
        std::fs::create_dir_all(ws.join("node_modules/@teambit")).unwrap();
        // no Bit linked: nothing pinned
        assert!(super::bit_harmony_paths_at(&ws).is_empty());
        std::os::unix::fs::symlink(store.join("bit"), ws.join("node_modules/@teambit/bit"))
            .unwrap();
        let paths = super::bit_harmony_paths_at(&ws);
        let harmony = store.join("harmony").canonical().unwrap();
        assert_eq!(paths["@teambit/harmony"], serde_json::json!([harmony]));
        assert_eq!(
            paths["@teambit/harmony/*"],
            serde_json::json!([harmony.join("*")])
        );
        let _ = std::fs::remove_dir_all(&t);
    }
}
