//! `bitx lint` / `bitx format` (legacy defender: LinterService, FormatterService): each component's env runs its own
//! linter (ESLint with the env's config) or formatter (Prettier) on the component's files, in the env host; core envs
//! with the React env's tools built from Bit's runtime. Envs the host can't load (not installed, not built) are
//! returned as unsupported, with why.

use crate::program::BIT;
use std::collections::BTreeMap;

use anyhow::Result;
use serde_json::{json, Value};

use crate::env_host::EnvHost;
use crate::models::ComponentId;
use crate::workspace::files::WorkspaceIgnore;
use crate::workspace::Workspace;

#[derive(Debug, Clone)]
pub enum Tool {
    Lint {
        fix: bool,
        fix_types: Option<Vec<String>>,
    },
    Format {
        check: bool,
    },
}

pub struct ComponentResult {
    pub id: String,
    pub env: String,
    /// lint: the env's formatter output (stylish by default)
    pub output: String,
    pub errors: usize,
    pub warnings: usize,
    pub fixable: usize,
    /// format: files that weren't formatted (fixed unless `check`)
    pub unformatted: Vec<String>,
    /// lint: the linter's result for the component as legacy's JSON has it (without the component object)
    pub legacy: Value,
    /// lint: the env version the component uses (empty: the workspace's copy of the env, or a core env)
    pub env_version: String,
    /// lint: whether the env's build pipeline lints (a teambit.defender/linter task), so a build - Ripple CI - fails
    /// the component on these errors; None: unknown. Legacy's `bit lint` lints either way
    pub build_lints: Option<bool>,
}

#[derive(Default)]
pub struct DefenderReport {
    pub results: Vec<ComponentResult>,
    /// (component, env, why the env couldn't run here)
    pub unsupported: Vec<(ComponentId, String, String)>,
    pub selected: usize,
    /// lint: each env's totals (`totalErrorCount`, `totalComponentsWithWarningCount`, …)
    pub env_totals: Vec<Value>,
    /// a tool that failed an env's whole batch (a file it can't parse): legacy's JSON `errors`, and their messages
    pub errors: Vec<Value>,
    pub error_messages: Vec<(String, String)>,
}

/// The components `bitx lint|format [pattern] [--changed]` covers: the pattern's, the new and modified ones, or all.
pub fn select(ws: &Workspace, pattern: Option<&str>, changed: bool) -> Result<Vec<ComponentId>> {
    let bitmap = ws.bitmap()?;
    // (the workspace-root component isn't a package to lint, type-check or read an API of; a package root is)
    let all: Vec<ComponentId> = bitmap
        .entries
        .iter()
        .filter(|e| {
            (e.root_dir() != "." || e.is_package_root()) && e.is_available_on_current_lane()
        })
        .map(|e| e.id())
        .collect();
    if let Some(p) = pattern {
        let patterns: Vec<&str> = p
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let found: Vec<ComponentId> = all
            .into_iter()
            .filter(|id| {
                patterns.iter().any(|p| {
                    crate::models::matches_pattern(id, p) || id.to_string() == *p || id.name == *p
                })
            })
            .collect();
        if found.is_empty() {
            anyhow::bail!("no workspace component matches \"{p}\"");
        }
        return Ok(found);
    }
    if changed {
        let st = crate::status::status(ws)?;
        return Ok(st
            .components
            .iter()
            .filter(|c| c.is_new || c.is_modified())
            .map(|c| c.id.clone())
            .collect());
    }
    Ok(all)
}

/// An env's main module (its `*.bit-env.js`), from the installed package; Err: why it can't run here.
/// `@teambit/react` from Bit's runtime in ~/.bitx (installed once), for a workspace that doesn't have it
fn react_from_runtime() -> Option<std::path::PathBuf> {
    let nm = crate::ui::runtime::bit_core()
        .map_err(|e| crate::progress::log(&format!("defender: {e:#}")))
        .ok()?;
    crate::compile::find_package_version(&nm, "@teambit/react", "")
}

/// Components per env-host job (lint and format)
const BATCH: usize = 40;
/// An env host whose heap grew past this (bytes) is replaced by a fresh one before the next job
const HOST_HEAP_LIMIT: u64 = 3 << 30;

/// Core envs whose linter and formatter are ReactEnv's (react itself, and node/aspect/env merged with it)
const CORE_REACT_FAMILY: &[&str] = &[
    "teambit.react/react",
    "teambit.harmony/node",
    "teambit.harmony/aspect",
    "teambit.envs/env",
];

/// The env whose linter and formatter a component's env lints and formats with, as legacy resolves it: the env itself,
/// but for core envs: the MDX env and the readme env are merged with the React env (`envs.merge(new MdxEnv(…),
/// react.reactEnv)`, mdx.main.runtime.ts; readme merges the MDX env) and define no linter or formatter of their own,
/// so theirs are ReactEnv's; the core env ids Bit 2.2.164 lists but doesn't ship (react-native, html,
/// bit-custom-aspect) never load, and legacy's `calculateEnv` falls back to the default env, teambit.harmony/node.
/// None: the empty env, which has no linter or formatter (legacy's LinterService/FormatterService report nothing).
fn core_env_tools(env_id: &str) -> Option<&str> {
    match env_id {
        "teambit.harmony/empty-env" => None,
        "teambit.mdx/mdx" | "teambit.mdx/readme" => Some("teambit.react/react"),
        "teambit.react/react-native"
        | "teambit.html/html"
        | "teambit.harmony/bit-custom-aspect" => Some("teambit.harmony/node"),
        _ => Some(env_id),
    }
}

pub(crate) fn env_main(
    nm: &std::path::Path,
    env_id: &str,
    ver: &str,
) -> std::result::Result<std::path::PathBuf, String> {
    if crate::env_policy::is_core_env(env_id) {
        return Err("a core env (it ships inside Bit)".into());
    }
    let pkg = crate::deps::detect::component_package_name(&ComponentId::parse_scoped(env_id).0);
    // the version the components use, never another one installed: its config (prettier's printWidth, lint rules)
    // can differ, and the results would silently be another env's
    let dir = crate::compile::find_package_version(nm, &pkg, ver);
    let at = if ver.is_empty() {
        String::new()
    } else {
        format!("@{ver}")
    };
    // an env class file (`*.env.js`) next to an aspect's main runtime is an aspect-based env: the class is built by
    // the aspect's provider on a core env, it doesn't stand alone like a *.bit-env.js
    let aspect_based = dir.as_deref().is_some_and(|d| {
        std::fs::read_dir(d.join("dist"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                n.ends_with(".main.runtime.js") || n.ends_with(".extension.js")
            })
    });
    let main = dir.as_deref().and_then(crate::compile::env_main_file);
    if aspect_based
        && !main
            .as_ref()
            .is_some_and(|m| m.to_string_lossy().contains(".bit-env."))
    {
        return Err("an aspect-based env (no *.bit-env.js): it runs inside Bit".into());
    }
    main.ok_or_else(|| match &dir {
        // a package without a *.bit-env.js built: a workspace env not compiled, or an aspect-style env (it extends a
        // core env inside Bit's framework)
        Some(d) if d.join("dist").is_dir() => {
            "an aspect-based env (no *.bit-env.js): it runs inside Bit".to_string()
        }
        Some(_) => crate::cmds!("the env isn't built yet ({BIT} compile)").to_string(),
        None => format!("{env_id}{at} isn't installed ({BIT} install)"),
    })
}

pub fn run(ws: &Workspace, tool: &Tool, ids: &[ComponentId]) -> Result<DefenderReport> {
    let mut report = DefenderReport {
        selected: ids.len(),
        ..Default::default()
    };
    let bitmap = ws.bitmap()?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let nm = ws.root.join("node_modules");
    // env → [(component, dir)]
    let mut by_env: BTreeMap<(String, String), Vec<(ComponentId, String)>> = BTreeMap::new();
    for (id, dir, env) in crate::compile::component_envs(ws)? {
        if !ids.contains(&id) {
            continue;
        }
        let env = env.unwrap_or_else(|| ("teambit.harmony/node".into(), String::new()));
        by_env.entry(env).or_default().push((id, dir));
    }
    let host = EnvHost::new();
    // lint results kept per component (crate::task_cache): the env host lints the components whose inputs changed
    let mut cache = match tool {
        Tool::Lint { fix: false, .. } => crate::task_cache::LintCache::new(ws),
        _ => None,
    };
    for ((env_id, ver), comps) in by_env {
        let unsupported = |why: String, report: &mut DefenderReport| {
            for (id, _) in &comps {
                report
                    .unsupported
                    .push((id.clone(), env_id.clone(), why.clone()));
            }
        };
        let Some(tools_env) = core_env_tools(&env_id) else {
            continue;
        };
        let base = match env_job_base(ws, &nm, &bitmap, tools_env, &ver) {
            Ok(mut b) => {
                b["envId"] = json!(env_id);
                b
            }
            Err(why) => {
                unsupported(why, &mut report);
                continue;
            }
        };
        let mut keys: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let comps = match cache.as_mut() {
            Some(cache) => {
                let env_key = json!({ "env": base, "version": ver });
                let (mut hits, mut missed) = (Vec::new(), Vec::new());
                for (id, dir) in comps {
                    let key = cache.key(ws, &id.to_string(), &env_key);
                    match cache.get(&id.to_string(), &key) {
                        Some(rec) => hits.push(rec),
                        None => {
                            keys.insert(id.to_string(), key);
                            missed.push((id, dir));
                        }
                    }
                }
                if let Some(first) = hits.first() {
                    let total_keys: Vec<String> = first["keys"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect();
                    report
                        .env_totals
                        .push(Value::Object(crate::task_cache::lint_totals(
                            hits.iter().map(|h| &h["row"]["legacy"]),
                            &total_keys,
                        )));
                    for h in &hits {
                        report.results.push(component_result(
                            &h["row"],
                            &env_id,
                            &ver,
                            h["buildLints"].as_bool(),
                        ));
                    }
                    crate::progress::log(&format!(
                        "lint {env_id}: {} of {} components' results reused",
                        hits.len(),
                        hits.len() + missed.len()
                    ));
                }
                missed
            }
            None => comps,
        };
        // in batches: a type-aware linter loads a TypeScript program over every file it gets, and an env's whole set
        // of components at once can outgrow Node's heap (legacy runs out of memory on bit-cloud)
        // a batch that brings the host down (out of memory) is retried in halves, down to single components
        let mut queue: Vec<&[(ComponentId, String)]> = comps.chunks(BATCH).rev().collect();
        while let Some(batch) = queue.pop() {
            let mut components = Vec::new();
            for (id, root_dir) in batch {
                let nested: Vec<String> = root_dirs
                    .iter()
                    .filter(|d| d.starts_with(&format!("{root_dir}/")))
                    .cloned()
                    .collect();
                let files = crate::workspace::files::component_files(&ignore, root_dir, &nested)?;
                components.push(json!({
                    "id": id.to_string(),
                    "dir": root_dir,
                    "files": files.iter().map(|f| json!({ "path": f.abs, "relative": f.relative_path })).collect::<Vec<_>>(),
                }));
            }
            let mut job = base.clone();
            job["components"] = json!(components);
            match tool {
                Tool::Lint { fix, fix_types } => {
                    job["type"] = "lint".into();
                    job["fix"] = (*fix).into();
                    job["fixTypes"] = json!(fix_types);
                }
                Tool::Format { check } => {
                    job["type"] = "format".into();
                    job["check"] = (*check).into();
                }
            }
            let r = match host.call(job) {
                Ok(r) => r,
                Err(e) => {
                    let why = format!("{e:#}")
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    if why == "the env host exited" && batch.len() > 1 {
                        let (a, b) = batch.split_at(batch.len() / 2);
                        queue.push(b);
                        queue.push(a);
                        continue;
                    }
                    for (id, _) in batch {
                        report
                            .unsupported
                            .push((id.clone(), env_id.clone(), why.clone()));
                    }
                    continue;
                }
            };
            // linters keep TypeScript programs cached: a host grown past the limit is replaced before the next job
            // and so is one an env failed in: Node keeps a module that failed to load (an ES module half-linked), and
            // the next env requiring it would fail on that instead of on its own ("not yet fully loaded")
            let failed = r["errors"].as_array().is_some_and(|e| !e.is_empty());
            if failed || r["heapUsed"].as_u64().is_some_and(|h| h > HOST_HEAP_LIMIT) {
                host.restart();
            }
            for (e, m) in r["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .zip(r["messages"].as_array().into_iter().flatten())
            {
                report.errors.push(e.clone());
                report
                    .error_messages
                    .push((env_id.clone(), m.as_str().unwrap_or_default().to_string()));
            }
            if r["totals"].is_object() {
                report.env_totals.push(r["totals"].clone());
            }
            // kept for the next run - when the linter's totals are its components' sums (the cached components'
            // totals are computed from their results) and no file failed the batch
            if let (Some(cache), false) = (cache.as_ref(), failed) {
                let rows: Vec<&Value> = r["results"].as_array().into_iter().flatten().collect();
                let total_keys: Vec<String> = r["totals"]
                    .as_object()
                    .map(|o| o.keys().cloned().collect())
                    .unwrap_or_default();
                if Value::Object(crate::task_cache::lint_totals(
                    rows.iter().map(|x| &x["legacy"]),
                    &total_keys,
                )) == r["totals"]
                {
                    for x in rows {
                        if let Some(key) = x["id"].as_str().and_then(|id| keys.get(id)) {
                            cache.put(x["id"].as_str().unwrap_or_default(), key, &json!({ "row": x, "keys": total_keys, "buildLints": r["buildLints"] }));
                        }
                    }
                }
            }
            for x in r["results"].as_array().into_iter().flatten() {
                report.results.push(component_result(
                    x,
                    &env_id,
                    &ver,
                    r["buildLints"].as_bool(),
                ));
            }
        }
    }
    report.results.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(report)
}

/// A component's result as the env host reports it.
fn component_result(
    x: &Value,
    env_id: &str,
    ver: &str,
    build_lints: Option<bool>,
) -> ComponentResult {
    let n = |k: &str| x[k].as_u64().unwrap_or(0) as usize;
    ComponentResult {
        id: x["id"].as_str().unwrap_or_default().to_string(),
        env: env_id.to_string(),
        output: x["output"].as_str().unwrap_or_default().to_string(),
        errors: n("errors"),
        warnings: n("warnings"),
        fixable: n("fixable"),
        unformatted: x["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["hasIssues"] == true)
            .filter_map(|f| f["path"].as_str().map(String::from))
            .collect(),
        legacy: x["legacy"].clone(),
        env_version: ver.to_string(),
        build_lints,
    }
}

/// What the env host needs to load an env (`envId`, `envMain`, `rootDir`, and `coreReactDir`/`aspectEnvDir` for core
/// envs and aspect-based ones): the env at the version the components use, from the workspace's install. Err: why the
/// host can't load it.
pub(crate) fn env_job_base(
    ws: &Workspace,
    nm: &std::path::Path,
    bitmap: &crate::workspace::bitmap::BitMap,
    env_id: &str,
    ver: &str,
) -> std::result::Result<Value, String> {
    let env_id = env_id.to_string();
    let ver = ver.to_string();
    // the core envs whose linter and formatter are the React env's: built from Bit's runtime (@teambit/react)
    let core_react = if CORE_REACT_FAMILY.contains(&env_id.as_str()) {
        match crate::compile::find_package_version(&nm, "@teambit/react", "")
            .or_else(react_from_runtime)
        {
            Some(d) => Some(d),
            None => {
                return Err(crate::cmds!(
                    "a core env: Bit's runtime (@teambit/react) isn't installed ({BIT} install)"
                )
                .into());
            }
        }
    } else {
        None
    };
    if core_react.is_none() && crate::env_policy::is_core_env(&env_id) {
        return Err("a core env (it ships inside Bit)".into());
    }
    // an env that is a workspace component runs from its dist: compiled first when it isn't yet (legacy loads it
    // from the workspace either way)
    let in_workspace = bitmap.entries.iter().any(|e| e.id().to_string() == env_id);
    // a workspace env is the workspace's copy (linked into node_modules), whatever version the components last
    // snapped with - like legacy, which loads it from the workspace
    let ver = if in_workspace { String::new() } else { ver };
    let main = if core_react.is_some() {
        Ok(std::path::PathBuf::new())
    } else {
        env_main(&nm, &env_id, &ver)
    };
    let main = main.or_else(|why| {
        if !in_workspace {
            return Err(why);
        }
        crate::compile::compile(ws, std::slice::from_ref(&env_id), false)
            .map_err(|e| format!("compiling the env: {e:#}"))?;
        env_main(&nm, &env_id, &ver)
    });
    // an aspect-based env (no *.bit-env.js: an aspect registering an env built on a core env): its provider runs in
    // the host with the core envs standing in
    let mut aspect_env: Option<std::path::PathBuf> = None;
    let mut core_react = core_react;
    let main = match main {
        Ok(m) => m,
        Err(why) if why.starts_with("an aspect-based env") => {
            let pkg =
                crate::deps::detect::component_package_name(&ComponentId::parse_scoped(&env_id).0);
            match (
                crate::compile::find_package_version(&nm, &pkg, &ver),
                crate::compile::find_package_version(&nm, "@teambit/react", "")
                    .or_else(react_from_runtime),
            ) {
                (Some(dir), Some(react)) => {
                    aspect_env = Some(dir);
                    core_react = Some(react);
                    std::path::PathBuf::new()
                }
                (_, None) => {
                    return Err(crate::cmds!("an aspect-based env: Bit's runtime (@teambit/react) isn't installed ({BIT} install)").into());
                }
                (None, _) => {
                    return Err(why);
                }
            }
        }
        Err(why) => {
            return Err(why);
        }
    };
    let mut job = json!({ "envId": env_id, "envMain": main, "rootDir": ws.root });
    if let Some(d) = &core_react {
        job["coreReactDir"] = json!(d);
    }
    if let Some(d) = &aspect_env {
        job["aspectEnvDir"] = json!(d);
    }
    Ok(job)
}
