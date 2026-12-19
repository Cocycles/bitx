//! `bitx check-types [pattern] [--unmodified]` (legacy CheckTypesCmd): TypeScript diagnostics of components' .ts/.tsx
//! files, each file checked in the project of its nearest tsconfig.json like tsserver, with the workspace's own
//! typescript (check_types.js).

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::models::ComponentId;
use crate::platform::Canonical;
use crate::workspace::files::WorkspaceIgnore;
use crate::workspace::Workspace;

const SCRIPT: &str = include_str!("check_types.js");

pub struct Diagnostic {
    /// workspace-relative
    pub file: String,
    pub line: u64,
    pub col: u64,
    pub category: String,
    pub code: u64,
    pub text: String,
}

pub struct CheckReport {
    pub components: Vec<ComponentId>,
    pub files: usize,
    pub diagnostics: Vec<Diagnostic>,
    pub ts_version: String,
}

/// The components: the pattern's, else the new and modified ones (all with `unmodified`).
pub fn select(ws: &Workspace, pattern: Option<&str>, unmodified: bool) -> Result<Vec<ComponentId>> {
    if pattern.is_some() || unmodified {
        return crate::defender::select(ws, pattern, false);
    }
    crate::defender::select(ws, None, true)
}

pub fn check(ws: &Workspace, ids: &[ComponentId]) -> Result<CheckReport> {
    let bitmap = ws.bitmap()?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    // project per component: its own tsconfig.json (or one above it), else its env's generated one
    let mut env_projects: Option<std::collections::BTreeMap<String, std::path::PathBuf>> = None;
    // (project, Mocha's types first): components sharing a tsconfig whose envs test with Mocha get its
    // globals ahead of Jest's (Jest's `describe` leaves `this` untyped; Bit's own aspects call this.timeout())
    let mut groups: std::collections::BTreeMap<(Option<std::path::PathBuf>, bool), Vec<String>> = Default::default();
    let mut mocha_envs: std::collections::HashMap<std::path::PathBuf, bool> = Default::default();
    let mut total = 0;
    for e in bitmap.entries.iter().filter(|e| ids.contains(&e.id())) {
        let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&format!("{}/", e.root_dir()))).cloned().collect();
        let files: Vec<String> = crate::workspace::files::component_files(&ignore, e.root_dir(), &nested)?
            .into_iter()
            .filter(|f| f.relative_path.ends_with(".ts") || f.relative_path.ends_with(".tsx"))
            .map(|f| f.abs.to_string_lossy().to_string())
            .collect();
        if files.is_empty() {
            continue;
        }
        if env_projects.is_none() {
            env_projects = Some(crate::ws_config::ts_projects(ws).map(|(m, _)| m).unwrap_or_default());
        }
        let env_project = env_projects.as_ref().and_then(|m| m.get(e.root_dir()).cloned());
        // the env's tsconfig names mocha's types, not jest's
        let mocha = env_project.as_ref().is_some_and(|p| {
            *mocha_envs.entry(p.clone()).or_insert_with(|| {
                let types: Vec<String> = std::fs::read_to_string(p)
                    .ok()
                    .and_then(|s| crate::workspace::jsonc::parse(&s).ok())
                    .and_then(|v| v["compilerOptions"]["types"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect()))
                    .unwrap_or_default();
                types.iter().any(|t| t == "mocha") && !types.iter().any(|t| t == "jest")
            })
        });
        let project = tsconfig_above(&ws.root, &ws.root.join(e.root_dir())).or(env_project);
        total += files.len();
        groups.entry((project, mocha)).or_default().extend(files);
    }
    let mut report = CheckReport { components: ids.to_vec(), files: total, diagnostics: vec![], ts_version: String::new() };
    if groups.is_empty() {
        return Ok(report);
    }
    let node = crate::env_host::node_binary().ok_or_else(|| anyhow!(crate::tools::missing(crate::tools::Tool::Node, "check-types (it runs TypeScript)")))?;
    let cache = ws.root.join("node_modules").join(".cache").join("bitx-tsbuildinfo");
    std::fs::create_dir_all(&cache)?;
    let script = std::env::temp_dir().join(format!("bitx-check-types-{}.js", std::process::id()));
    std::fs::write(&script, SCRIPT)?;
    // workers: projects spread over the cores by file count (a project stays in one worker: its .tsbuildinfo)
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let mut sorted: Vec<((Option<std::path::PathBuf>, bool), Vec<String>)> = groups.into_iter().collect();
    sorted.sort_by_key(|(_, f)| std::cmp::Reverse(f.len()));
    let groups_len = sorted.len();
    // projectless files: the installed @types, as TypeScript 5 included them (6 includes none by default)
    let default_types: Vec<String> = crate::ws_config::installed_types(&ws.root.join("node_modules"));
    // ... and the global declarations (styles, assets) the envs generate
    let default_declarations: Vec<String> = std::fs::read_dir(ws.root.join("node_modules").join(".cache").join("global-types")).into_iter().flatten().flatten().map(|e| e.path().to_string_lossy().to_string()).filter(|p| p.ends_with(".d.ts")).collect();
    let harmony_paths = crate::ws_config::bit_harmony_paths(ws);
    let mut default_paths = crate::ws_config::single_copy_paths(ws);
    default_paths.extend(harmony_paths.clone());
    let default_paths = Value::Object(default_paths);
    let forced_paths = Value::Object(harmony_paths);
    // what the cache depends on besides the files: the checker and the defaults it passes
    let salt = crate::hash::sha1_hex(format!("{SCRIPT}\n{}\n{}\n{default_paths}\n{forced_paths}", default_types.join(","), default_declarations.join(",")).as_bytes());
    // a project none of whose program files changed since its last check: its diagnostics as recorded
    let mut cached: Vec<Value> = Vec::new();
    let mut cached_version = String::new();
    let group_salt = |mocha: bool| if mocha { format!("{salt}:mocha") } else { salt.clone() };
    sorted.retain(|((project, mocha), files)| {
        let m = manifest_path(&cache, project.as_deref(), files, &group_salt(*mocha));
        let hit = up_to_date(&m);
        crate::progress::log(&format!("check-types: {} files, project {:?}: {}", files.len(), project, if hit.is_some() { "cached" } else { "check" }));
        match hit {
            Some((ver, diags)) => {
                cached.extend(diags);
                cached_version = ver;
                false
            }
            None => true,
        }
    });
    // a project is a tsconfig (mostly an env's): the counter is the component files to check
    let to_check: usize = sorted.iter().map(|(_, f)| f.len()).sum();
    let unchanged = match groups_len - sorted.len() {
        0 => String::new(),
        n => format!(" ({n} of {groups_len} tsconfigs unchanged, from cache)"),
    };
    crate::progress::phase(format!("type-checking files{unchanged}"), to_check);
    let n = cores.min(sorted.len()).max(1);
    let mut batches: Vec<(usize, Vec<Value>)> = vec![(0, vec![]); n];
    for ((project, mocha), files) in sorted {
        let b = batches.iter_mut().min_by_key(|(size, _)| *size).expect("a batch");
        b.0 += files.len();
        let manifest = manifest_path(&cache, project.as_deref(), &files, &group_salt(mocha));
        b.1.push(json!({ "project": project, "files": files, "manifest": manifest, "first": if mocha { json!(["mocha"]) } else { Value::Null } }));
    }
    // the TypeScript legacy checks with: Bit's own (its tsserver, found from @teambit/ts-server in Bit's install - not
    // the workspace's), from Bit's runtime in ~/.bitx when it's there; else the workspace's. A workspace with neither
    // (no typescript, no @teambit packages installed) gets Bit's runtime installed now: legacy always has its own
    let ws_ts = ws.root.join("node_modules").join("typescript").join("package.json").is_file();
    let bit_core = crate::ui::runtime::installed_bit_core().or_else(|| if ws_ts { None } else { crate::ui::runtime::bit_core().ok() });
    let bit_ts: Option<std::path::PathBuf> = bit_core.as_deref().and_then(ts_server_dir);
    let results: Vec<Result<Value>> = if batches.iter().all(|(_, g)| g.is_empty()) { vec![] } else { std::thread::scope(|s| {
        let handles: Vec<_> = batches
            .into_iter()
            .map(|(_, groups)| {
                let (node, script, root, cache, default_types, default_declarations, default_paths, forced_paths, salt, bit_ts) = (node.clone(), script.clone(), ws.root.clone(), cache.clone(), default_types.clone(), default_declarations.clone(), default_paths.clone(), forced_paths.clone(), salt.clone(), bit_ts.clone());
                s.spawn(move || -> Result<Value> {
                    let mut cmd = crate::env_host::node_command(node);
                    cmd.arg(&script).current_dir(&root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
                    let mut child = crate::diag::proc::spawn(&mut cmd).context("starting node")?;
                    let tracked = crate::diag::proc::track(&cmd, child.id());
                    let projects: Vec<String> = groups.iter().map(|g| g["project"].as_str().map(|p| p.rsplit('/').next().unwrap_or(p).to_string()).unwrap_or_else(|| "default".into())).collect();
                    child.stdin.take().expect("stdin").write_all(json!({ "root": root, "cacheDir": cache, "groups": groups, "defaultTypes": default_types, "defaultDeclarations": default_declarations, "defaultPaths": default_paths, "forcedPaths": forced_paths, "salt": salt, "bitTsDir": bit_ts }).to_string().as_bytes())?;
                    // stdout (the result) drains on its own thread while stderr carries the worker's progress
                    let mut stdout = child.stdout.take().expect("stdout");
                    let reader = std::thread::spawn(move || {
                        let mut buf = Vec::new();
                        std::io::Read::read_to_end(&mut stdout, &mut buf).map(|_| buf)
                    });
                    let mut err = String::new();
                    let mut project = 0;
                    for line in BufReader::new(child.stderr.take().expect("stderr")).lines().map_while(Result::ok) {
                        let Some(ev) = line.strip_prefix("BITX_PROGRESS ") else {
                            err.push_str(&line);
                            err.push('\n');
                            continue;
                        };
                        let mut words = ev.split(' ');
                        let name = projects.get(project).map(String::as_str).unwrap_or("?");
                        match (words.next(), words.next(), words.next()) {
                            (Some("checked"), Some(n), _) => crate::progress::advance(n.parse().unwrap_or(0)),
                            (Some("loaded"), Some(ms), Some(files)) => crate::progress::log(&format!("check-types: {name} loaded in {ms} ms ({files} program files)")),
                            (Some("project"), Some(ms), _) => {
                                crate::progress::log(&format!("check-types: {name} checked in {ms} ms"));
                                project += 1;
                            }
                            _ => {}
                        }
                    }
                    let status = child.wait()?;
                    tracked.finish_output(&status, err.as_bytes());
                    let out = reader.join().map_err(|_| anyhow!("reading check-types output"))??;
                    if !status.success() {
                        let first = err.lines().find(|l| l.contains("Error")).unwrap_or_else(|| err.lines().next().unwrap_or("")).to_string();
                        return Err(anyhow!("type checking failed: {first}"));
                    }
                    serde_json::from_slice(&out).context("check-types output")
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(anyhow!("a check-types worker panicked")))).collect()
    }) };
    let _ = std::fs::remove_file(&script);
    // (separators normalized: TypeScript names a file C:/…, the workspace root is C:\… on Windows)
    let root = format!("{}/", ws.root.to_string_lossy().replace('\\', "/"));
    let mut results = results;
    if !cached_version.is_empty() || !cached.is_empty() {
        results.push(Ok(json!({ "diagnostics": cached, "version": cached_version })));
    }
    for v in results {
        let v = v?;
        if let Some(ver) = v["version"].as_str().filter(|x| !x.is_empty()) {
            report.ts_version = ver.to_string();
        }
        for d in v["diagnostics"].as_array().into_iter().flatten() {
            let file = d["file"].as_str().unwrap_or_default().replace('\\', "/");
            let file = file.as_str();
            report.diagnostics.push(Diagnostic {
                file: file.strip_prefix(&root).unwrap_or(file).to_string(),
                line: d["line"].as_u64().unwrap_or(0),
                col: d["col"].as_u64().unwrap_or(0),
                category: d["category"].as_str().unwrap_or("error").to_string(),
                code: d["code"].as_u64().unwrap_or(0),
                text: d["text"].as_str().unwrap_or_default().to_string(),
            });
        }
    }
    report.diagnostics.sort_by(|a, b| (a.file.as_str(), a.line, a.col).cmp(&(b.file.as_str(), b.line, b.col)));
    Ok(report)
}

/// `@teambit/ts-server` in Bit's runtime: at its root, else in its virtual store (pnpm hoists only Bit's direct
/// dependencies; the TypeScript aspect's own aren't), the newest when there are several.
fn ts_server_dir(nm: &std::path::Path) -> Option<std::path::PathBuf> {
    if let Some(d) = crate::compile::find_package_version(nm, "@teambit/ts-server", "") {
        return Some(d);
    }
    let mut found: Vec<(Vec<u64>, std::path::PathBuf)> = std::fs::read_dir(nm.join(".pnpm"))
        .ok()?
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            let ver = n.strip_prefix("@teambit+ts-server@")?.split(['_', '(']).next()?.to_string();
            let dir = e.path().join("node_modules/@teambit/ts-server");
            dir.join("package.json").is_file().then(|| (ver.split('.').map(|p| p.parse().unwrap_or(0)).collect(), dir))
        })
        .collect();
    found.sort();
    found.pop().and_then(|(_, d)| d.canonical().ok())
}

/// The nearest tsconfig.json from `dir` up to the workspace root.
fn tsconfig_above(root: &std::path::Path, dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut d = Some(dir);
    while let Some(x) = d {
        let p = x.join("tsconfig.json");
        if p.is_file() {
            return Some(p);
        }
        if x == root {
            break;
        }
        d = x.parent();
    }
    None
}

fn manifest_path(cache: &std::path::Path, project: Option<&std::path::Path>, files: &[String], salt: &str) -> std::path::PathBuf {
    let mut sorted: Vec<&String> = files.iter().collect();
    sorted.sort();
    let key = crate::hash::sha1_hex(format!("{salt}\n{}\n{}", project.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(), sorted.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")).as_bytes());
    cache.join(format!("{}.manifest.json", &key[..20]))
}

/// The recorded diagnostics, when every file the project's program read is unchanged (mtime and size).
fn up_to_date(manifest: &std::path::Path) -> Option<(String, Vec<Value>)> {
    let v: Value = serde_json::from_slice(&std::fs::read(manifest).ok()?).ok()?;
    for i in v["inputs"].as_array()? {
        let (p, mtime, size) = (i[0].as_str()?, i[1].as_u64()?, i[2].as_u64()?);
        let m = std::fs::metadata(p).ok()?;
        let ms = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
        // JS's float mtimeMs may round across a millisecond boundary
        if ms.abs_diff(mtime) > 1 || m.len() != size {
            return None;
        }
    }
    Some((v["version"].as_str().unwrap_or_default().to_string(), v["diagnostics"].as_array().cloned()?))
}
