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
    // project per file: the component's own tsconfig.json (or one above it) when it takes the file in, else its env's
    // generated one
    let mut env_projects: Option<std::collections::BTreeMap<String, std::path::PathBuf>> = None;
    // (project, Mocha's types first): components sharing a tsconfig whose envs test with Mocha get its
    // globals ahead of Jest's (Jest's `describe` leaves `this` untyped; Bit's own aspects call this.timeout())
    let mut groups: std::collections::BTreeMap<GroupKey, Vec<String>> = Default::default();
    // the files outside the tsconfig.json above them, by that tsconfig: tsserver checks such a file with it all the same
    // when the config's program reaches the file (an included file imports it)
    let mut candidates: std::collections::BTreeMap<std::path::PathBuf, Vec<String>> = Default::default();
    let mut mocha_envs: std::collections::HashMap<std::path::PathBuf, bool> = Default::default();
    // each tsconfig.json on disk: the files it takes in (read once)
    let mut covers: std::collections::HashMap<std::path::PathBuf, Option<TsconfigFiles>> = Default::default();
    let mut aliases: std::collections::HashMap<std::path::PathBuf, std::path::PathBuf> = Default::default();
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
        // a tsconfig.json on disk checks the files it takes in (its include/files, minus exclude); the rest are checked
        // as if it weren't there - tsserver puts a file its nearest tsconfig.json doesn't include in an inferred project
        // (a config that only extends another - Bit's directory tsconfigs extending their env's - is that one: the
        // directories sharing it share one program, as their tsserver projects hold the same files with the same options)
        let on_disk = tsconfig_above(&ws.root, &ws.root.join(e.root_dir())).map(|p| aliases.entry(p.clone()).or_insert_with(|| pure_extends(&p).unwrap_or(p)).clone());
        let covering = on_disk.as_ref().and_then(|p| covers.entry(p.clone()).or_insert_with(|| TsconfigFiles::read(p)).as_ref());
        total += files.len();
        for f in files {
            let path = std::path::Path::new(&f);
            let covered = match (&on_disk, covering) {
                (Some(_), Some(c)) => c.covers(path),
                (Some(_), None) => true,
                (None, _) => false,
            };
            let key = if covered {
                GroupKey { project: on_disk.clone(), mocha, ..Default::default() }
            } else {
                if let Some(p) = &on_disk {
                    candidates.entry(p.clone()).or_default().push(f.clone());
                }
                // tsserver's inferred project is the file's own, rooted at its directory: its automatic types and
                // React's come from the nearest node_modules, and another loose file's global declarations aren't in it
                let inferred = env_project.is_none();
                GroupKey {
                    project: env_project.clone(),
                    mocha,
                    unless: on_disk.clone(),
                    types_from: if inferred { types_owner(&ws.root, path) } else { None },
                    alone: (inferred && global_declarations(path)).then(|| f.clone()),
                }
            };
            groups.entry(key).or_default().push(f);
        }
    }
    // each such tsconfig's group (one with no files of its own when the check covers none of its files) is what reaches
    // them; what the loose files' own groups (`unless`, run alongside) report for a file it reached is dropped
    let mut root_of: std::collections::BTreeMap<std::path::PathBuf, GroupKey> = Default::default();
    for p in candidates.keys() {
        let key = groups.keys().find(|k| k.project.as_ref() == Some(p) && k.unless.is_none()).cloned().unwrap_or_else(|| GroupKey { project: Some(p.clone()), ..Default::default() });
        groups.entry(key.clone()).or_default();
        root_of.insert(p.clone(), key);
    }
    let candidates_of = |k: &GroupKey| -> Vec<String> { root_of.iter().find(|(_, r)| *r == k).map(|(p, _)| candidates[p].clone()).unwrap_or_default() };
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
    let mut sorted: Vec<(GroupKey, Vec<String>)> = groups.into_iter().collect();
    sorted.sort_by_key(|(_, f)| std::cmp::Reverse(f.len()));
    let groups_len = sorted.len();
    // projectless files: the installed @types, as TypeScript 5 included them (6 includes none by default) - those of
    // the workspace root, or of each node_modules from the file's own (see `types_owner`)
    let default_types: Vec<String> = crate::ws_config::installed_types(&ws.root.join("node_modules"));
    let harmony_paths = crate::ws_config::bit_harmony_paths(ws);
    let mut default_paths = crate::ws_config::single_copy_paths(ws);
    default_paths.extend(harmony_paths.clone());
    let default_paths = Value::Object(default_paths);
    let forced_paths = Value::Object(harmony_paths.clone());
    // what the cache depends on besides the files: the checker and the defaults it passes
    let salt = crate::hash::sha1_hex(format!("{SCRIPT}\n{}\n{default_paths}\n{forced_paths}", default_types.join(",")).as_bytes());
    // a projectless group under a node_modules of its own: its types and type roots, nearest first. React isn't pinned
    // to one copy: as in tsserver's inferred project (no `paths`), each import resolves from where it is - the file's
    // `react` from its own node_modules, a package's from its own (whose global JSX a React 19 file may rely on)
    let own_defaults = |owner: &std::path::Path| -> Value {
        let roots: Vec<std::path::PathBuf> = owner.ancestors().take_while(|d| d.starts_with(&ws.root)).map(|d| d.join("node_modules").join("@types")).filter(|d| d.is_dir()).collect();
        let mut types: Vec<String> = roots.iter().flat_map(|r| crate::ws_config::installed_types(r.parent().unwrap_or(r))).collect();
        if types.iter().any(|t| t == "jest") {
            types.retain(|t| t != "jasmine");
        }
        json!({ "types": crate::ws_config::order_types(types), "typeRoots": roots, "paths": harmony_paths })
    };
    let group_salt = |k: &GroupKey| {
        let mut s = salt.clone();
        if k.mocha {
            s.push_str(":mocha");
        }
        // (a group's own defaults: its types, type roots and paths, which its program files don't show)
        for (tag, v) in [("unless", k.unless.as_ref().map(|p| p.to_string_lossy().to_string())), ("types", k.types_from.as_deref().map(|p| own_defaults(p).to_string())), ("alone", k.alone.clone())] {
            if let Some(v) = v {
                s.push_str(&format!(":{tag}={v}"));
            }
        }
        s
    };
    let manifest_of = |k: &GroupKey, files: &[String]| {
        let mut all = files.to_vec();
        let reach = candidates_of(k);
        if !reach.is_empty() {
            all.push("--reaching--".into());
            all.extend(reach);
        }
        manifest_path(&cache, k.project.as_deref(), &all, &group_salt(k))
    };
    // a project none of whose program files changed since its last check: its diagnostics as recorded
    let mut cached: Vec<Value> = Vec::new();
    let mut cached_version = String::new();
    // the loose files a tsconfig's program reached (a cached one's as recorded): theirs, not their own groups'
    let mut reached: std::collections::HashSet<String> = Default::default();
    sorted.retain(|(k, files)| {
        let hit = up_to_date(&manifest_of(k, files));
        crate::progress::log(&format!("check-types: {} files, project {:?}{}: {}", files.len(), k.project, k.alone.as_ref().map(|_| " (alone)").unwrap_or(""), if hit.is_some() { "cached" } else { "check" }));
        match hit {
            Some((ver, diags, r)) => {
                cached.extend(diags);
                cached_version = ver;
                reached.extend(r);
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
    // (a tsconfig reaching loose files weighs as much as its project: it loads all of it)
    let weight = |k: &GroupKey, files: &[String]| files.len() + candidates_of(k).len();
    sorted.sort_by_key(|(k, f)| std::cmp::Reverse(weight(k, f)));
    let n = cores.min(sorted.len()).max(1);
    let mut batches: Vec<(usize, Vec<Value>)> = vec![(0, vec![]); n];
    for (k, files) in sorted {
        let b = batches.iter_mut().min_by_key(|(size, _)| *size).expect("a batch");
        b.0 += weight(&k, &files);
        let manifest = manifest_of(&k, &files);
        let mut g = json!({ "project": k.project, "files": files, "manifest": manifest, "first": if k.mocha { json!(["mocha"]) } else { Value::Null }, "salt": group_salt(&k) });
        let reach = candidates_of(&k);
        if !reach.is_empty() {
            g["candidates"] = json!(reach);
        }
        if let Some(p) = &k.unless {
            g["unless"] = json!(p);
        }
        if let Some(owner) = &k.types_from {
            g["defaults"] = own_defaults(owner);
        }
        b.1.push(g);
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
                let (node, script, root, cache, default_types, default_paths, forced_paths, salt, bit_ts) = (node.clone(), script.clone(), ws.root.clone(), cache.clone(), default_types.clone(), default_paths.clone(), forced_paths.clone(), salt.clone(), bit_ts.clone());
                s.spawn(move || -> Result<Value> {
                    let mut cmd = crate::env_host::node_command(node);
                    cmd.arg(&script).current_dir(&root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
                    let mut child = crate::diag::proc::spawn(&mut cmd).context("starting node")?;
                    let tracked = crate::diag::proc::track(&cmd, child.id());
                    let projects: Vec<String> = groups.iter().map(|g| g["project"].as_str().map(|p| p.rsplit('/').next().unwrap_or(p).to_string()).unwrap_or_else(|| "default".into())).collect();
                    child.stdin.take().expect("stdin").write_all(json!({ "root": root, "cacheDir": cache, "groups": groups, "defaultTypes": default_types, "defaultPaths": default_paths, "forcedPaths": forced_paths, "salt": salt, "bitTsDir": bit_ts }).to_string().as_bytes())?;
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
    let results: Vec<Value> = results.into_iter().collect::<Result<_>>()?;
    for v in &results {
        reached.extend(v["reached"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)));
    }
    for v in results {
        if let Some(ver) = v["version"].as_str().filter(|x| !x.is_empty()) {
            report.ts_version = ver.to_string();
        }
        for d in v["diagnostics"].as_array().into_iter().flatten() {
            // a loose file its tsconfig's program reached is that project's: its own group's diagnostics are dropped
            if d["unless"].is_string() && d["file"].as_str().is_some_and(|f| reached.contains(f)) {
                continue;
            }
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
    if let Some(d) = crate::node_resolve::find_package_version(nm, "@teambit/ts-server", "") {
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

/// The files a tsconfig.json takes in, as TypeScript reads its `files`, `include` and `exclude` (each from the nearest
/// config of its `extends` chain that sets it, relative to that config): a file in `files`, or one `include` matches
/// and `exclude` doesn't. Neither `files` nor `include`: everything under the config's directory.
struct TsconfigFiles {
    files: std::collections::HashSet<std::path::PathBuf>,
    include: globset::GlobSet,
    exclude: globset::GlobSet,
}

impl TsconfigFiles {
    /// None when the config can't be read: it's taken to cover every file below it, as before.
    fn read(config: &std::path::Path) -> Option<Self> {
        type Patterns = Option<(std::path::PathBuf, Vec<String>)>;
        let (mut files, mut include, mut exclude): (Patterns, Patterns, Patterns) = (None, None, None);
        let mut at = config.to_path_buf();
        // (bounded: a config that extends itself)
        for _ in 0..16 {
            let v = crate::workspace::jsonc::parse(&std::fs::read_to_string(&at).ok()?).ok()?;
            // (normalized: an `extends` of `./../../x` leaves `..` segments a pattern's own `..` can't pop)
            let dir = normalize(at.parent()?);
            let list = |k: &str| v[k].as_array().map(|a| (dir.clone(), a.iter().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<_>>()));
            files = files.or_else(|| list("files"));
            include = include.or_else(|| list("include"));
            exclude = exclude.or_else(|| list("exclude"));
            // `extends`: a path (a package's config isn't followed); an array's last config is the nearest base
            let base = match &v["extends"] {
                Value::String(s) => Some(s.clone()),
                Value::Array(a) => a.iter().rev().find_map(|x| x.as_str().map(String::from)),
                _ => None,
            };
            match base.filter(|b| b.starts_with('.') || std::path::Path::new(b).is_absolute()) {
                Some(b) => {
                    // (`./base` names `./base.json` when there's no such file; `tsconfig.base` keeps its own dot)
                    let p = dir.join(&b);
                    at = if p.is_file() {
                        p
                    } else {
                        let mut with_json = p.into_os_string();
                        with_json.push(".json");
                        with_json.into()
                    };
                }
                None => break,
            }
        }
        let own_dir = normalize(config.parent()?);
        // no `files` and no `include`: everything; `files` alone: those files only
        let include = match (&files, include) {
            (_, Some(i)) => i,
            (None, None) => (own_dir.clone(), vec!["**/*".to_string()]),
            (Some(_), None) => (own_dir.clone(), vec![]),
        };
        let exclude = exclude.unwrap_or_else(|| (own_dir.clone(), ["node_modules", "bower_components", "jspm_packages"].map(String::from).to_vec()));
        Some(TsconfigFiles {
            files: files.map(|(dir, l)| l.iter().map(|f| normalize(&dir.join(f))).collect()).unwrap_or_default(),
            include: glob_set(include, false)?,
            exclude: glob_set(exclude, true)?,
        })
    }

    fn covers(&self, file: &std::path::Path) -> bool {
        let file = normalize(file);
        let s = file.to_string_lossy().replace('\\', "/");
        self.files.contains(&file) || (self.include.is_match(&s) && !self.exclude.is_match(&s))
    }
}

/// A tsconfig's `include` or `exclude` patterns (relative to `dir`) as one set: a last segment without a wildcard or an
/// extension is a directory (the files under it), and an exclude (`under`) matches what's under it too.
fn glob_set((dir, patterns): (std::path::PathBuf, Vec<String>), under: bool) -> Option<globset::GlobSet> {
    let mut b = globset::GlobSetBuilder::new();
    for p in &patterns {
        let p = p.trim_start_matches("./").trim_end_matches('/');
        // (the directory itself literal: a `[` in a path isn't a pattern)
        let (base, rest) = split_literal(&dir, p);
        let base = globset::escape(base.to_string_lossy().replace('\\', "/").trim_end_matches('/'));
        let abs = if rest.is_empty() { base } else { format!("{base}/{rest}") };
        let last = p.rsplit('/').next().unwrap_or(p);
        let is_dir = !last.contains(['*', '?']) && !last.contains('.');
        for g in std::iter::once(abs.clone()).chain((is_dir || under).then(|| format!("{abs}/**"))) {
            b.add(globset::GlobBuilder::new(&g).literal_separator(true).build().ok()?);
        }
    }
    b.build().ok()
}

/// A pattern's leading segments without a wildcard applied to `dir` (`..` included), and the rest of the pattern.
fn split_literal(dir: &std::path::Path, pattern: &str) -> (std::path::PathBuf, String) {
    let mut base = dir.to_path_buf();
    let mut segments = pattern.split('/').peekable();
    while let Some(s) = segments.peek() {
        if s.contains(['*', '?', '[', '{']) {
            break;
        }
        match *s {
            "" | "." => {}
            ".." => {
                base.pop();
            }
            s => base.push(s),
        }
        segments.next();
    }
    (base, segments.collect::<Vec<_>>().join("/"))
}

/// `a/./b/../c` as `a/c` (TypeScript compares the paths a config names this way).
fn normalize(p: &std::path::Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// The config `config` extends when that's all it does (`extends` a relative path, at most an empty
/// `compilerOptions`): its program is the base's - the base's options, and its `include` relative to the base.
fn pure_extends(config: &std::path::Path) -> Option<std::path::PathBuf> {
    let v = crate::workspace::jsonc::parse(&std::fs::read_to_string(config).ok()?).ok()?;
    let o = v.as_object()?;
    let only_extends = o.iter().all(|(k, x)| k == "extends" || (k == "compilerOptions" && x.as_object().is_some_and(|m| m.is_empty())));
    let base = o.get("extends")?.as_str().filter(|b| b.starts_with('.') && only_extends)?;
    let p = config.parent()?.join(base);
    let p = if p.is_file() {
        p
    } else {
        let mut with_json = p.into_os_string();
        with_json.push(".json");
        std::path::PathBuf::from(with_json)
    };
    p.is_file().then(|| normalize(&p))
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

/// The files checked in one TypeScript program.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct GroupKey {
    /// its tsconfig (none: tsserver's inferred project's defaults)
    project: Option<std::path::PathBuf>,
    /// Mocha's globals ahead of Jest's
    mocha: bool,
    /// files outside this tsconfig.json above them: the ones its program reaches are checked with it instead
    unless: Option<std::path::PathBuf>,
    /// inferred: the directory whose node_modules is the nearest with @types (none: the workspace root's)
    types_from: Option<std::path::PathBuf>,
    /// inferred: a global declarations file, checked on its own (it isn't in another loose file's inferred project)
    alone: Option<String>,
}

/// The nearest directory from `file` up to (not including) the workspace root with a `node_modules/@types`: an
/// inferred project's automatic types and its `react` resolve from there first, as tsserver's do from the file's
/// directory.
fn types_owner(root: &std::path::Path, file: &std::path::Path) -> Option<std::path::PathBuf> {
    file.ancestors().skip(1).take_while(|d| *d != root && d.starts_with(root)).find(|d| d.join("node_modules").join("@types").is_dir()).map(|d| d.to_path_buf())
}

/// A `.d.ts` that is a script, not a module (no top-level import or export): its declarations (`declare module
/// '*.scss'`, globals) are global.
fn global_declarations(file: &std::path::Path) -> bool {
    file.to_string_lossy().ends_with(".d.ts") && std::fs::read_to_string(file).is_ok_and(|s| !s.lines().any(|l| l.starts_with("import") || l.starts_with("export")))
}

fn manifest_path(cache: &std::path::Path, project: Option<&std::path::Path>, files: &[String], salt: &str) -> std::path::PathBuf {
    let mut sorted: Vec<&String> = files.iter().collect();
    sorted.sort();
    let key = crate::hash::sha1_hex(format!("{salt}\n{}\n{}", project.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(), sorted.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")).as_bytes());
    cache.join(format!("{}.manifest.json", &key[..20]))
}

/// The recorded diagnostics (and the loose files the program reached), when every file the project's program read is
/// unchanged (mtime and size).
fn up_to_date(manifest: &std::path::Path) -> Option<(String, Vec<Value>, Vec<String>)> {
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
    let reached = v["reached"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect();
    Some((v["version"].as_str().unwrap_or_default().to_string(), v["diagnostics"].as_array().cloned()?, reached))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn scratch(files: &[(&str, &str)]) -> Scratch {
        let d = std::env::temp_dir().join(format!("bitx-tsconfig-{}", uuid::Uuid::new_v4().simple()));
        for (rel, text) in files {
            let p = d.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        Scratch(d)
    }

    fn covered(d: &std::path::Path, config: &str, files: &[&str]) -> Vec<bool> {
        let c = TsconfigFiles::read(&d.join(config)).expect("readable");
        files.iter().map(|f| c.covers(&d.join(f))).collect()
    }

    #[test]
    fn include_and_exclude_pick_the_files() {
        let s = scratch(&[("tsconfig.json", r#"{ "compilerOptions": { "strict": true }, "include": ["a/**/*", "b"], "exclude": ["a/skip"] }"#)]);
        assert_eq!(covered(&s.0, "tsconfig.json", &["a/x.ts", "a/deep/y.tsx", "b/z.ts", "a/skip/w.ts", "c/v.ts", "x.ts"]), [true, true, true, false, false, false]);
    }

    #[test]
    fn no_include_takes_everything_but_node_modules_and_files_alone_only_those() {
        let s = scratch(&[("tsconfig.json", "{ // a comment\n \"compilerOptions\": {} }"), ("f/tsconfig.json", r#"{ "files": ["./one.ts", "../two.ts"] }"#)]);
        assert_eq!(covered(&s.0, "tsconfig.json", &["x.ts", "a/b/c.ts", "node_modules/p/index.ts"]), [true, true, false]);
        assert_eq!(covered(&s.0, "f/tsconfig.json", &["f/one.ts", "two.ts", "f/other.ts"]), [true, true, false]);
    }

    #[test]
    fn include_comes_from_the_extended_config_relative_to_it() {
        let s = scratch(&[("base/tsconfig.base.json", r#"{ "include": ["../src"] }"#), ("tsconfig.json", r#"{ "extends": "./base/tsconfig.base" }"#), ("own/tsconfig.json", r#"{ "extends": "../base/tsconfig.base.json", "include": ["here"] }"#)]);
        assert_eq!(covered(&s.0, "tsconfig.json", &["src/a.ts", "other/b.ts"]), [true, false]);
        assert_eq!(covered(&s.0, "own/tsconfig.json", &["own/here/a.ts", "src/a.ts"]), [true, false]);
    }

    /// Bit's directory tsconfigs: `"extends": "./../../node_modules/.cache/<env's>.json"`, whose include names the
    /// components relative to node_modules/.cache (`../../dir/comp/**/*`).
    #[test]
    fn an_extends_through_dot_dot_segments_resolves_the_include_from_the_base() {
        let s = scratch(&[
            ("node_modules/.cache/tsconfig.bit.env.json", r#"{ "include": ["../../dir/comp/**/*"], "exclude": ["../../dir/comp/dist", "../../dir/comp/**/*.cjs"] }"#),
            ("dir/comp/tsconfig.json", r#"{ "extends": "./../../node_modules/.cache/tsconfig.bit.env.json" }"#),
        ]);
        assert_eq!(covered(&s.0, "dir/comp/tsconfig.json", &["dir/comp/index.ts", "dir/comp/dist/index.d.ts", "dir/comp/x.cjs", "dir/other/a.ts"]), [true, false, false, false]);
    }

    #[test]
    fn an_unreadable_config_is_none() {
        let s = scratch(&[("tsconfig.json", "{ not json")]);
        assert!(TsconfigFiles::read(&s.0.join("tsconfig.json")).is_none());
    }
}
