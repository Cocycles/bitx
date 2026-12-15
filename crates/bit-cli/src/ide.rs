//! `bitx ide <endpoint>`: legacy's bit-server API for IDEs (scopes/harmony/api-server), one request per process
//! instead of a server. `<endpoint>` is what the server's routes take: `ide/<method>` (APIForIDE) or `cli/<command>`;
//! the request body (`{ "args": [...], "options": {...} }`) comes on stdin (or `--body`), and stdout gets the JSON
//! the server would have responded with. What the method prints along the way goes to stderr (the IDE's log).

use bit_core::program::BIT;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use serde_json::{json, Map, Value};

use bit_core::heads::LaneId;
use bit_core::models::{ext_id, ComponentId, ModelComponent, Version};
use bit_core::repo::Repository;
use bit_core::workspace::files::{component_files, WorkspaceIgnore};
use bit_core::workspace::stat_cache::StatCache;
use bit_core::workspace::{BitMap, BitMapEntry, Workspace};

pub fn run(endpoint: &str, body: Option<String>) -> Result<()> {
    let body = match body {
        Some(b) => b,
        None if std::io::stdin().is_terminal() => String::new(),
        None => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        }
    };
    let body: Value = if body.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&body).context("the request body isn't JSON")?
    };
    let args: Vec<Value> = body["args"].as_array().cloned().unwrap_or_default();
    let options = body["options"].as_object().cloned().unwrap_or_default();
    let result = {
        let _guard = StdoutToStderr::start();
        dispatch(endpoint, &args, &options)
    };
    println!("{}", serde_json::to_string(&result?)?);
    Ok(())
}

fn dispatch(endpoint: &str, args: &[Value], options: &Map<String, Value>) -> Result<Value> {
    match endpoint.split_once('/') {
        Some(("ide", method)) => ide(method, args),
        Some(("cli", cmd)) => cli(cmd, args, options),
        _ => bail!("unknown endpoint \"{endpoint}\": expected ide/<method> or cli/<command>"),
    }
}

/// While it lives, what's written to stdout goes to stderr (the method's own output, and its child processes'):
/// stdout is the response only.
pub(crate) struct StdoutToStderr {
    #[cfg(unix)]
    saved: libc::c_int,
    #[cfg(windows)]
    saved: *mut std::ffi::c_void,
}

#[cfg(windows)]
extern "system" {
    fn GetStdHandle(id: u32) -> *mut std::ffi::c_void;
    fn SetStdHandle(id: u32, handle: *mut std::ffi::c_void) -> i32;
}
#[cfg(windows)]
const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
#[cfg(windows)]
const STD_ERROR_HANDLE: u32 = -12i32 as u32;

impl StdoutToStderr {
    pub(crate) fn start() -> Self {
        let _ = std::io::stdout().flush();
        #[cfg(unix)]
        unsafe {
            let saved = libc::dup(1);
            libc::dup2(2, 1);
            StdoutToStderr { saved }
        }
        #[cfg(windows)]
        unsafe {
            let saved = GetStdHandle(STD_OUTPUT_HANDLE);
            SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE));
            StdoutToStderr { saved }
        }
    }
}

impl Drop for StdoutToStderr {
    fn drop(&mut self) {
        let _ = std::io::stdout().flush();
        #[cfg(unix)]
        unsafe {
            if self.saved >= 0 {
                libc::dup2(self.saved, 1);
                libc::close(self.saved);
            }
        }
        #[cfg(windows)]
        unsafe {
            SetStdHandle(STD_OUTPUT_HANDLE, self.saved);
        }
    }
}

// ---- helpers ----

fn arg_str(args: &[Value], i: usize) -> Option<String> {
    args.get(i).and_then(|v| v.as_str()).map(String::from)
}

fn req_str(args: &[Value], i: usize, what: &str) -> Result<String> {
    arg_str(args, i).ok_or_else(|| anyhow!("expected {what} as argument {}", i + 1))
}

fn workspace() -> Result<Workspace> {
    Workspace::find(&std::env::current_dir()?)
}

/// The components legacy's `workspace.listIds()` lists.
fn listed(bitmap: &BitMap) -> Vec<&BitMapEntry> {
    bitmap.available_on_lane().collect()
}

fn entry<'a>(ws: &Workspace, bitmap: &'a BitMap, id: &str) -> Result<&'a BitMapEntry> {
    bit_core::show::find_entry(ws, &bitmap.entries, id)
        .ok_or_else(|| anyhow!("component \"{id}\" was not found in the workspace"))
}

fn comp_dir(ws: &Workspace, e: &BitMapEntry) -> PathBuf {
    match e.root_dir() {
        "" | "." => ws.root.clone(),
        d => ws.root.join(d),
    }
}

/// An absolute path for the IDE, with the platform's separators (legacy's `path.join`): a rootDir from the
/// .bitmap is linux-style, and on Windows `root\ui/button` wouldn't prefix-match the paths VS Code
/// reports (`root\ui\button\index.ts`), so the extension wouldn't see the component's changes.
fn path_str(p: &Path) -> String {
    let s = p.to_string_lossy().to_string();
    if cfg!(windows) {
        s.replace('/', "\\")
    } else {
        s
    }
}

fn stored_version(repo: Option<&Repository>, e: &BitMapEntry) -> Option<Version> {
    let repo = repo?;
    if e.version().is_empty() {
        return None;
    }
    let model = ModelComponent::load(repo, &e.id()).ok().flatten()?;
    let hash = model.resolve(e.version())?;
    Version::load(repo, &hash).ok().flatten()
}

/// A component's Version by `id[@version]` (no version: the workspace's).
fn version_of(ws: &Workspace, repo: &Repository, id: &str) -> Result<(ComponentId, Version)> {
    let bitmap = ws.bitmap()?;
    let (parsed, version) = ComponentId::parse(id);
    let entry = bit_core::show::find_entry(ws, &bitmap.entries, id);
    let cid = entry.map(|e| e.id()).unwrap_or(parsed);
    let version = version
        .or_else(|| entry.map(|e| e.version().to_string()))
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("{cid} has no version yet (a new component)"))?;
    let hash = if bit_core::hash::is_hash(&version) && repo.has(&version) {
        version
    } else {
        let model = ModelComponent::load(repo, &cid)?.ok_or_else(|| {
            anyhow!("unable to find {cid} in the local scope, please run \"bit import\"")
        })?;
        model.resolve(&version).ok_or_else(|| {
            anyhow!(
                "unable to find the Version object of {cid}@{version}, please run \"bit import\""
            )
        })?
    };
    ensure_version(repo, &cid, &hash);
    let v = Version::load(repo, &hash)?.ok_or_else(|| {
        anyhow!("unable to find the Version object of {cid}@{hash}, please run \"bit import\"")
    })?;
    Ok((cid, v))
}

/// A version the IDE reads files of (it opens them by hash): the Version and its files, fetched when the local scope
/// lacks them (history fetched for `log` brings Versions without their files). Failing that, what's local is used.
fn ensure_version(repo: &Repository, id: &ComponentId, hash: &str) {
    if !id.scope.is_empty() {
        let _ =
            bit_core::checkout::ensure_version(repo, &bit_core::remote::Remote::new(), id, hash);
    }
}

pub(crate) fn source(repo: &Repository, hash: &str) -> String {
    repo.load(hash)
        .ok()
        .flatten()
        .map(|o| String::from_utf8_lossy(&o.body).to_string())
        .unwrap_or_default()
}

/// The .bitmap's components and their versions (to tell what a command changed).
fn versions(ws: &Workspace) -> BTreeMap<String, String> {
    ws.bitmap()
        .map(|b| {
            b.entries
                .iter()
                .map(|e| (e.id().to_string(), e.version().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Runs a bitx command in this process, as the CLI would (its output goes to stderr).
pub(crate) fn run_cli(args: &[&str]) -> Result<()> {
    let cli =
        crate::commands::Cli::try_parse_from(std::iter::once("bitx").chain(args.iter().copied()))
            .map_err(|e| anyhow!("{e}"))?;
    cli.run()
}

/// Runs a bitx command with `--json` in a child process: its stdout parsed (its stderr goes through).
pub(crate) fn run_json(args: &[&str]) -> Result<Value> {
    let exe = std::env::current_exe()?;
    let out = std::process::Command::new(exe)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output()?;
    if !out.status.success() {
        bail!("{BIT} {} failed", args.join(" "));
    }
    serde_json::from_slice(&out.stdout)
        .with_context(|| format!("{BIT} {} didn't print JSON", args.join(" ")))
}

/// [`run_json`] in read-only mode (`BITX_READ_ONLY=1`, crate::read_only): the command writes nothing in the workspace
/// or its scope.
fn run_json_read_only(args: &[&str]) -> Result<Value> {
    let exe = std::env::current_exe()?;
    let out = std::process::Command::new(exe)
        .args(args)
        .env("BITX_READ_ONLY", "1")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output()?;
    if !out.status.success() {
        bail!("{BIT} {} failed", args.join(" "));
    }
    serde_json::from_slice(&out.stdout)
        .with_context(|| format!("{BIT} {} didn't print JSON", args.join(" ")))
}

/// legacy's adjustCheckoutResultsToIde, from the .bitmap before and after: the components whose version changed
/// succeeded, the others were skipped.
fn checkout_results(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Value {
    let mut succeed = Vec::new();
    let mut skipped = Vec::new();
    for (id, v) in after {
        let with_version = if v.is_empty() {
            id.clone()
        } else {
            format!("{id}@{v}")
        };
        if before.get(id) != Some(v) {
            succeed.push(with_version);
        } else {
            skipped.push(with_version);
        }
    }
    json!({ "succeed": succeed, "skipped": skipped, "failed": [] })
}

fn changed_ids(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<String> {
    after
        .iter()
        .filter(|(id, v)| before.get(*id) != Some(*v) && !v.is_empty())
        .map(|(id, v)| format!("{id}@{v}"))
        .collect()
}

// ---- cli/<command> ----

fn cli(cmd: &str, args: &[Value], options: &Map<String, Value>) -> Result<Value> {
    match cmd {
        "version" => Ok(
            json!({ "bit": bit_core::install::bit_runtime_version(), "bitx": env!("CARGO_PKG_VERSION") }),
        ),
        // (read-only: the IDE's status writes nothing - no bit.lock settle, no .bitmap sync)
        "status" => run_json_read_only(&["status", "--json"]),
        "mini-status" => mini_status(arg_str(args, 0).as_deref()),
        "show" => run_json(&["show", &req_str(args, 0, "a component id")?, "--json"]),
        "log" => {
            let id = req_str(args, 0, "a component id")?;
            let ws = workspace()?;
            Ok(match crate::workspace_cmds::log_data(&ws, &id)? {
                Some(d) => Value::Array(crate::workspace_cmds::log_entries(&ws, &id, &d, None)),
                None => json!([]),
            })
        }
        "import" => import(args, options),
        "add" => {
            let dirs = string_list(args.first());
            let mut a: Vec<&str> = vec!["add"];
            a.extend(dirs.iter().map(String::as_str));
            a.push("--json");
            let added = run_json(&a)?;
            let added: Vec<Value> = added
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| json!({ "id": c["id"], "files": c["files"] }))
                .collect();
            Ok(json!({ "addedComponents": added, "warnings": {} }))
        }
        other => {
            // any other command with a --json output: its JSON
            let mut a: Vec<String> = vec![other.to_string()];
            for v in args {
                match v {
                    Value::Array(items) => {
                        a.extend(items.iter().filter_map(|x| x.as_str().map(String::from)))
                    }
                    Value::String(s) => a.push(s.clone()),
                    _ => {}
                }
            }
            for (k, v) in options {
                match v {
                    Value::Bool(true) => a.push(format!("--{}", kebab(k))),
                    Value::String(s) => {
                        a.push(format!("--{}", kebab(k)));
                        a.push(s.clone());
                    }
                    _ => {}
                }
            }
            a.push("--json".into());
            run_json(&a.iter().map(String::as_str).collect::<Vec<_>>())
        }
    }
}

fn kebab(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn string_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => vec![],
    }
}

/// legacy's `mini-status [pattern]`: new and modified components and their issues (`bitx mini-status --json`).
fn mini_status(pattern: Option<&str>) -> Result<Value> {
    crate::cloud_cmds::mini_status_json(&workspace()?, pattern, true)
}

/// `import` (legacy ImportCmd.json): the components asked for (none: the .bitmap's) imported; which came, which
/// the remote lacks.
fn import(args: &[Value], options: &Map<String, Value>) -> Result<Value> {
    let ids = string_list(args.first());
    let mut a: Vec<&str> = vec!["import"];
    a.extend(ids.iter().map(String::as_str));
    if options
        .get("skipDependencyInstallation")
        .and_then(Value::as_bool)
        == Some(true)
    {
        a.push("--skip-dependency-installation");
    }
    if options.get("writeToEmptyDir").and_then(Value::as_bool) == Some(true) && !ids.is_empty() {
        a.push("--write-to-empty-dir");
    }
    run_cli(&a)?;
    let ws = workspace()?;
    let bitmap = ws.bitmap()?;
    let wanted: Vec<String> = if ids.is_empty() {
        bitmap
            .entries
            .iter()
            .filter(|e| !e.version().is_empty())
            .map(|e| e.id().to_string())
            .collect()
    } else {
        ids
    };
    let mut details = Vec::new();
    let mut missing = Vec::new();
    for id in wanted {
        match bit_core::show::find_entry(&ws, &bitmap.entries, id.split('@').next().unwrap_or(&id)) {
            Some(e) => details.push(json!({ "id": e.id().to_string(), "versions": [], "latestVersion": null, "status": "up to date", "deprecated": false, "removed": false })),
            None => missing.push(id),
        }
    }
    Ok(json!({ "importDetails": details, "missingIds": missing }))
}

// ---- ide/<method> ----

fn ide(method: &str, args: &[Value]) -> Result<Value> {
    match method {
        "getProcessPid" => Ok(json!(std::process::id())),
        "listIdsWithPaths" => {
            let ws = workspace()?;
            let bitmap = ws.bitmap()?;
            Ok(Value::Object(
                listed(&bitmap)
                    .into_iter()
                    .map(|e| (e.id().to_string(), json!(path_str(&comp_dir(&ws, e)))))
                    .collect(),
            ))
        }
        "getMainFilePath" => {
            let ws = workspace()?;
            let bitmap = ws.bitmap()?;
            let e = entry(&ws, &bitmap, &req_str(args, 0, "a component id")?)?;
            Ok(json!(path_str(&comp_dir(&ws, e).join(e.main_file()))))
        }
        "getCompFiles" => {
            let ws = workspace()?;
            let bitmap = ws.bitmap()?;
            let e = entry(&ws, &bitmap, &req_str(args, 0, "a component id")?)?;
            let files = FilesReader::new(&ws, &bitmap)?.on_disk(e)?;
            Ok(
                json!({ "dirAbs": path_str(&comp_dir(&ws, e)), "filesRelative": files.iter().map(|f| f.relative_path.clone()).collect::<Vec<_>>() }),
            )
        }
        "getFilesStatus" => {
            let ws = workspace()?;
            let bitmap = ws.bitmap()?;
            let e = entry(&ws, &bitmap, &req_str(args, 0, "a component id")?)?;
            let reader = FilesReader::new(&ws, &bitmap)?;
            Ok(json!(reader.status(e)?.0))
        }
        "getDataToInitSCM" => data_to_init_scm(),
        "getApiImpact" => api_impact(args.first().unwrap_or(&Value::Null)),
        "getModifiedByConfig" => modified_by_config(),
        "getConfigForDiff" => {
            let ws = workspace()?;
            let repo = Repository::open(&ws.scope_path)?;
            let (cid, v) = version_of(&ws, &repo, &req_str(args, 0, "a component id")?)?;
            let model = ModelComponent::load(&repo, &cid)?;
            let version = model
                .as_ref()
                .and_then(|m| m.tag_of(&v.hash))
                .unwrap_or_else(|| v.hash.clone());
            let mut c = config_for_diff(&v.value, &[]);
            c["version"] = json!(version);
            Ok(c)
        }
        "getCompsMetadata" => comps_metadata(),
        "getCurrentLaneName" => {
            let include_scope = args.first().and_then(Value::as_bool).unwrap_or(false);
            let ws = workspace()?;
            Ok(json!(
                match ws.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l)) {
                    None => bit_core::heads::DEFAULT_LANE.to_string(),
                    Some(l) if include_scope => l.to_string(),
                    Some(l) => l.name,
                }
            ))
        }
        "getDefaultScope" => Ok(json!(workspace()?.default_scope()?)),
        "setDefaultScope" => {
            let scope = req_str(args, 0, "a scope name")?;
            bit_core::scope_set::set_default_scope(&workspace()?, &scope)?;
            Ok(json!(scope))
        }
        "getCurrentLaneObject" => {
            let ws = workspace()?;
            if ws.bitmap()?.lane_id().is_none() {
                return Ok(Value::Null);
            }
            let l = bit_core::lanes::get(&ws, None)?;
            let id =
                l.id.as_ref()
                    .ok_or_else(|| anyhow!("the current lane has no id"))?;
            let mut lane = json!({
                "name": id.name,
                "scope": id.scope,
                "id": id.to_string(),
                "log": l.log,
                "components": l.components.iter().map(|(c, h)| json!({ "id": c.to_string(), "head": h })).collect::<Vec<_>>(),
                "isNew": !l.exported,
            });
            if let Some(f) = &l.forked_from {
                lane["forkedFrom"] = json!(f.to_string());
            }
            Ok(lane)
        }
        "listLanes" => Ok(Value::Array(
            bit_core::lanes::list(&workspace()?, false)?
                .0
                .iter()
                .map(|l| l.to_json())
                .collect(),
        )),
        "createLane" => {
            let name = req_str(args, 0, "a lane name")?;
            match name.split_once('/') {
                Some((scope, lane)) => run_cli(&["lane", "create", lane, "--scope", scope])?,
                None => run_cli(&["lane", "create", &name])?,
            }
            let l = bit_core::lanes::get(&workspace()?, None)?;
            let id =
                l.id.as_ref()
                    .ok_or_else(|| anyhow!("the lane wasn't created"))?;
            Ok(
                json!({ "laneId": { "name": id.name, "scope": id.scope }, "hash": l.hash, "alias": l.alias }),
            )
        }
        "switchLane" => {
            let name = req_str(args, 0, "a lane name")?;
            let before = versions(&workspace()?);
            run_cli(&["switch", &name, "--skip-dependency-installation"])?;
            Ok(checkout_results(&before, &versions(&workspace()?)))
        }
        "importLane" => {
            let name = req_str(args, 0, "a lane name")?;
            let skip = args
                .get(1)
                .and_then(|o| o["skipDependencyInstallation"].as_bool())
                .unwrap_or(false);
            let mut a = vec!["lane", "import", name.as_str()];
            if skip {
                a.push("--skip-dependency-installation");
            }
            run_cli(&a)?;
            Ok(json!(versions(&workspace()?)
                .iter()
                .map(|(id, v)| if v.is_empty() {
                    id.clone()
                } else {
                    format!("{id}@{v}")
                })
                .collect::<Vec<_>>()))
        }
        "checkoutHead" => {
            let before = versions(&workspace()?);
            run_cli(&[
                "checkout",
                "head",
                "--all",
                "--skip-dependency-installation",
            ])?;
            Ok(checkout_results(&before, &versions(&workspace()?)))
        }
        "getLaneHistoryForIDE" => lane_history(arg_str(args, 0).as_deref()),
        "getLaneHistoryDiffForIDE" => {
            let from = req_str(args, 0, "the history id to diff from")?;
            let to = req_str(args, 1, "the history id to diff to")?;
            let lane = arg_str(args, 2);
            let ws = workspace()?;
            if lane.is_none() && ws.bitmap()?.lane_id().is_none() {
                bail!("lane history diff is not available on main");
            }
            let r = bit_core::lane_diff::history_diff(
                &ws,
                &bit_core::remote::Remote::new(),
                lane.as_deref(),
                &[from, to],
                None,
            )?;
            lane_diff_for_ide(&ws, &r)
        }
        "getLaneDiffForIDE" => {
            let ws = workspace()?;
            if ws.bitmap()?.lane_id().is_none() {
                bail!("lane diff is not available on main");
            }
            let r =
                bit_core::lane_diff::lane_diff(&ws, &bit_core::remote::Remote::new(), &[], None)?;
            lane_diff_for_ide(&ws, &r)
        }
        "getWorkspaceHistory" => {
            let ws = workspace()?;
            let dir = ws.scope_path.join("bitmap-history");
            let meta = history_metadata(&ws.scope_path.join("bitmap-history-metadata.txt"));
            Ok(
                json!({ "current": path_str(&ws.root.join(".bitmap")), "history": history(&dir, |f| f.strip_prefix(".bitmap-").map(String::from), &meta) }),
            )
        }
        "getConfigHistory" => {
            let ws = workspace()?;
            let base = ws.scope_path.join("workspace-config-history");
            let meta = history_metadata(&base.join("metadata.txt"));
            Ok(
                json!({ "current": path_str(&ws.root.join("workspace.jsonc")), "history": history(&base.join("files"), |f| Some(f.to_string()), &meta) }),
            )
        }
        "catObject" => {
            let hash = req_str(args, 0, "an object hash")?;
            let ws = workspace()?;
            let repo = Repository::open(&ws.scope_path)?;
            let o = repo
                .load(&hash)?
                .ok_or_else(|| anyhow!("object {hash} was not found in the local scope"))?;
            // legacy's JSON.stringify(object.content.toString()), sent as JSON
            Ok(json!(serde_json::to_string(&String::from_utf8_lossy(
                &o.body
            ))?))
        }
        "logFile" => Ok(Value::Array(
            file_history(&req_str(args, 0, "a file path")?)?
                .into_iter()
                .map(|f| f.json)
                .collect(),
        )),
        "blame" => blame(&req_str(args, 0, "a file path")?),
        "changedFilesFromParent" => changed_files_from_parent(&req_str(args, 0, "a component id")?),
        "getGraphIdsAsSVG" => {
            let id = arg_str(args, 0);
            let local_only = args
                .get(1)
                .and_then(|o| o["includeLocalOnly"].as_bool())
                .unwrap_or(false);
            let ws = workspace()?;
            Ok(json!(crate::graph_view::svg(
                &ws,
                id.as_deref(),
                !local_only,
                false
            )?))
        }
        "getTemplates" => {
            let ws = workspace()?;
            let t = bit_core::generator::templates(Some(&ws), None)?;
            Ok(Value::Array(t.iter().map(|t| json!({ "aspectId": t.aspect_id, "name": t.name, "description": t.description, "hidden": t.hidden })).collect()))
        }
        // bitx's templates take no prompts
        "getPromptOptionsForTemplate" => Ok(Value::Null),
        "createComponent" => {
            let template = req_str(args, 0, "a template name")?;
            let id = req_str(args, 1, "the component id (with its scope)")?;
            let (scope, name) = id
                .split_once('/')
                .ok_or_else(|| anyhow!("id should include the scope name"))?;
            let before = versions(&workspace()?);
            run_cli(&["create", &template, name, "--scope", scope])?;
            let ws = workspace()?;
            let bitmap = ws.bitmap()?;
            Ok(Value::Array(
                bitmap.entries.iter().filter(|e| !before.contains_key(&e.id().to_string())).map(|e| json!({ "id": e.id().to_string(), "dir": e.root_dir(), "files": [], "envId": null })).collect(),
            ))
        }
        "removeComponent" => {
            let pattern = req_str(args, 0, "a component pattern")?;
            let before = versions(&workspace()?);
            run_cli(&["remove", &pattern, "--force", "--silent"])?;
            let after = versions(&workspace()?);
            let removed: Vec<String> = before
                .keys()
                .filter(|id| !after.contains_key(*id))
                .cloned()
                .collect();
            Ok(
                json!({ "removedComponentIds": removed, "missingComponents": [], "dependentBits": {}, "removedFromLane": [], "removedLanes": [] }),
            )
        }
        "deleteComponents" => {
            let pattern = req_str(args, 0, "a component pattern")?;
            let ws = workspace()?;
            let ids = bit_core::deprecation::pattern_ids(&ws, &pattern)?;
            let before = versions(&ws);
            // legacy's API calls deleteComps directly, without the CLI's "on a lane, pass --lane or --update-main":
            // on a lane it deletes from the lane unless the IDE asks for updateMain
            let opts = args.get(1).cloned().unwrap_or(Value::Null);
            let mut a = vec![
                "delete".to_string(),
                pattern.clone(),
                "--silent".to_string(),
            ];
            if opts["updateMain"].as_bool() == Some(true) {
                a.push("--update-main".into());
            } else if ws.bitmap()?.lane_id().is_some() {
                a.push("--lane".into());
            }
            if let Some(r) = opts["range"].as_str() {
                a.extend(["--range".to_string(), r.to_string()]);
            }
            run_cli(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
            Ok(json!(ids
                .iter()
                .map(|id| match before.get(id).filter(|v| !v.is_empty()) {
                    Some(v) => format!("{id}@{v}"),
                    None => id.clone(),
                })
                .collect::<Vec<_>>()))
        }
        "deprecateComponent" => {
            let id = req_str(args, 0, "a component id")?;
            let mut a = vec!["deprecate".to_string(), id];
            if let Some(n) = arg_str(args, 1) {
                a.extend(["--new-id".to_string(), n]);
            }
            if let Some(r) = arg_str(args, 2) {
                a.extend(["--range".to_string(), r]);
            }
            run_cli(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
            Ok(json!(true))
        }
        "undeprecateComponent" => {
            run_cli(&["undeprecate", &req_str(args, 0, "a component id")?])?;
            Ok(json!(true))
        }
        "tag" | "snap" => {
            let message = arg_str(args, 0).unwrap_or_default();
            let before = versions(&workspace()?);
            run_cli(&[method, "--message", &message])?;
            Ok(json!(changed_ids(&before, &versions(&workspace()?))))
        }
        "tagOrSnap" => {
            let on_main = workspace()?.bitmap()?.lane_id().is_none();
            ide(if on_main { "tag" } else { "snap" }, args)
        }
        "export" => {
            let r = run_json(&["export", "--json"])?;
            Ok(
                json!({ "componentsIds": r["componentsIds"], "removedIds": [], "exportedLanes": r["exportedLanes"], "rippleJobs": r["rippleJobUrls"], "rippleJobUrls": r["rippleJobUrls"] }),
            )
        }
        "install" => {
            let opts = args.first().cloned().unwrap_or(Value::Null);
            let packages = string_list(args.get(1));
            let mut a: Vec<&str> = vec!["install"];
            a.extend(packages.iter().map(String::as_str));
            if opts["addMissingDeps"].as_bool() == Some(true) {
                a.push("--add-missing-deps");
            }
            run_cli(&a)?;
            Ok(json!({}))
        }
        "clearCache" => {
            run_cli(&["clear-cache"])?;
            Ok(Value::Null)
        }
        "warmWorkspaceCache" => Ok(Value::Null),
        "importObjectsIfOutdatedAgainstBitmap" => {
            let ws = workspace()?;
            if bit_core::status::status(&ws)?
                .components
                .iter()
                .any(|c| c.import_pending)
            {
                run_cli(&["import"])?;
            }
            Ok(Value::Null)
        }
        _ => bail!("API \"{method}\" was not found"),
    }
}

// ---- files ----

/// The workspace's component files and their statuses against the .bitmap version (legacy CompFiles).
struct FilesReader {
    ignore: WorkspaceIgnore,
    cache: StatCache,
    root_dirs: Vec<String>,
    repo: Option<Repository>,
}

impl FilesReader {
    fn new(ws: &Workspace, bitmap: &BitMap) -> Result<Self> {
        let cache = if ws.scope_path.is_dir() {
            StatCache::load(ws.scope_path.join("cache").join("nbit").join("stat-cache"))
        } else {
            StatCache::disabled()
        };
        Ok(FilesReader {
            ignore: WorkspaceIgnore::new(&ws.root, false)?,
            cache,
            root_dirs: bitmap
                .entries
                .iter()
                .map(|e| e.root_dir().to_string())
                .collect(),
            repo: Repository::open(&ws.scope_path).ok(),
        })
    }

    fn on_disk(&self, e: &BitMapEntry) -> Result<Vec<bit_core::workspace::files::ComponentFile>> {
        let prefix = format!("{}/", e.root_dir());
        let nested: Vec<String> = self
            .root_dirs
            .iter()
            .filter(|d| d.starts_with(&prefix) && d.len() > prefix.len())
            .cloned()
            .collect();
        component_files(&self.ignore, e.root_dir(), &nested)
    }

    /// relative path → new | modified | deleted | unchanged, and the files of the .bitmap version (path, hash)
    fn status(
        &self,
        e: &BitMapEntry,
    ) -> Result<(BTreeMap<String, &'static str>, Vec<(String, String)>)> {
        let stored: Vec<(String, String)> = stored_version(self.repo.as_ref(), e)
            .map(|v| {
                v.files()
                    .into_iter()
                    .map(|f| (f.relative_path, f.hash))
                    .collect()
            })
            .unwrap_or_default();
        let by_path: HashMap<&str, &str> = stored
            .iter()
            .map(|(p, h)| (p.as_str(), h.as_str()))
            .collect();
        let prefix = format!("{}/", e.root_dir());
        let mut out = BTreeMap::new();
        let mut seen = HashSet::new();
        for f in self.on_disk(e)? {
            let status = match by_path.get(f.relative_path.as_str()) {
                None => "new",
                Some(h)
                    if *h
                        != self
                            .cache
                            .hash(&format!("{prefix}{}", f.relative_path), &f.abs)? =>
                {
                    "modified"
                }
                Some(_) => "unchanged",
            };
            seen.insert(f.relative_path.clone());
            out.insert(f.relative_path, status);
        }
        for (p, _) in &stored {
            if !seen.contains(p) {
                out.insert(p.clone(), "deleted");
            }
        }
        Ok((out, stored))
    }
}

fn data_to_init_scm() -> Result<Value> {
    let ws = workspace()?;
    let bitmap = ws.bitmap()?;
    let reader = FilesReader::new(&ws, &bitmap)?;
    let mut out = Map::new();
    for e in listed(&bitmap) {
        let (status, stored) = reader.status(e)?;
        let comp_dir = e.root_dir().to_string();
        let object_paths: Map<String, Value> = match &reader.repo {
            Some(repo) => stored
                .iter()
                .map(|(p, h)| {
                    (
                        join_linux(&comp_dir, p),
                        json!(path_str(&repo.object_path(h))),
                    )
                })
                .collect(),
            None => Map::new(),
        };
        out.insert(e.id().to_string(), json!({ "filesStatus": status, "pathsFromLastSnap": {}, "objectPathsFromLastSnap": object_paths, "compDir": comp_dir }));
    }
    Ok(Value::Object(out))
}

/// What the modified components' public API changes do, for the IDE to mark in the code: each change where it's
/// declared now, the workspace components that use the component (transitively), and each place a direct dependent
/// uses what changed in a way that breaks it or needs a look. `remote`: also bit.cloud's dependents (a network call).
/// Paths are absolute, lines and columns 1-based.
///
/// What the changes are measured from, as `bitx impact`: `base` (a git revision) when given; else, in a workspace whose
/// packages were never versioned, where the branch left the default branch; else each component's last version. A
/// repository that isn't a Bit workspace but has packages is read as `bitx init` would see it, with nothing written to
/// it.
fn api_impact(options: &Value) -> Result<Value> {
    let remote = options["remote"].as_bool().unwrap_or(false);
    let (ws, _unmanaged) = match workspace() {
        Ok(ws) => (ws, None),
        Err(e) => {
            let cwd = std::env::current_dir()?;
            let scope = crate::component_cmds::TempDir(
                std::env::temp_dir().join(format!("bitx-ide-impact-{}", std::process::id())),
            );
            match Workspace::unmanaged(&cwd, &scope.0)? {
                Some(ws) => (ws, Some(scope)),
                None => return Err(e),
            }
        }
    };
    let bitmap = ws.bitmap()?;
    let by_id: HashMap<ComponentId, &BitMapEntry> =
        bitmap.entries.iter().map(|e| (e.id(), e)).collect();
    // (commit, label): the git revision the changes are measured from
    let base: Option<(String, String)> =
        match options["base"].as_str().filter(|b| !b.trim().is_empty()) {
            Some(b) => Some((b.trim().to_string(), b.trim().to_string())),
            None => crate::component_cmds::default_base(&ws),
        };
    // the changes, and the exports TypeScript couldn't compare (types left to inference: a change behind them can't be seen)
    let (st, mut api, not_compared): (
        bit_core::status::StatusReport,
        BTreeMap<ComponentId, Vec<bit_core::api::ApiChange>>,
        BTreeMap<String, Vec<String>>,
    ) = match &base {
        Some((commit, _)) => {
            // the comparison with the revision and the status don't need each other: side by side
            let (since, st) = std::thread::scope(|s| {
                let status = s.spawn(|| bit_core::status::status(&ws));
                let since = bit_core::impact::api_changes_since(&ws, commit, None, true);
                (since, status.join().map_err(|_| anyhow!("status panicked")))
            });
            let since = since?;
            let ids: HashMap<String, &ComponentId> =
                by_id.keys().map(|id| (id.to_string(), id)).collect();
            let api = since
                .api_changes
                .into_iter()
                .filter_map(|(id, c)| ids.get(&id).map(|i| ((*i).clone(), c)))
                .collect();
            (st??, api, since.types.uncompared)
        }
        None => {
            let st = bit_core::status::status(&ws)?.with_judged_api(&ws);
            let api = st.api.clone().unwrap_or_default();
            (st, api, BTreeMap::new())
        }
    };
    api.retain(|_, c| !c.is_empty());
    let base_label = base.as_ref().map(|(_, label)| label.clone());
    if api.is_empty() {
        return Ok(json!({ "components": [], "base": base_label }));
    }
    let seeds: Vec<ComponentId> = api.keys().cloned().collect();
    // dependent → the changed components it reaches (components pending import included: an impact view, as
    // `impact` counts them); and each changed component's direct users (they import it:
    // the ones whose code can use what changed)
    let dependents = bit_core::impact::workspace_dependents(&st, &seeds);
    let mut direct: BTreeMap<ComponentId, Vec<ComponentId>> = BTreeMap::new();
    for c in &st.components {
        for d in c.fs_component_deps.iter().filter(|d| api.contains_key(*d)) {
            direct.entry(d.clone()).or_default().push(c.id.clone());
        }
    }
    // the uses of what changed, each direct dependent scanned once for all the changes (TypeScript given the changed
    // components' old sources, as `bitx impact`); a use's specifier (`lib`, `lib/sub`) names the component it's of:
    // its package name, as `consumers` names it (package.json's `name`, else Bit's package name)
    let all_changes: BTreeMap<String, Vec<bit_core::api::ApiChange>> = api
        .iter()
        .map(|(id, c)| (id.to_string(), c.clone()))
        .collect();
    let seed_strs: Vec<String> = all_changes.keys().cloned().collect();
    let targets = bit_core::consumers::targets_for(
        &ws,
        &all_changes,
        &seed_strs,
        base.as_ref().map(|(commit, _)| commit.as_str()),
    );
    let mut owners: Vec<(String, &ComponentId)> = api
        .keys()
        .filter_map(|id| {
            let e = by_id.get(id)?;
            let name = bit_core::impact::read_package_json(&comp_dir(&ws, e))["name"]
                .as_str()
                .map(String::from);
            Some((
                name.unwrap_or_else(|| bit_core::deps::detect::component_package_name(id)),
                id,
            ))
        })
        .collect();
    // the longest name first: `@acme/ui` doesn't take `@acme/ui-kit`'s uses, nor `@acme/ui/sub`'s owner a shorter one
    owners.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    let owner_of = |spec: &str| {
        owners
            .iter()
            .find(|(name, _)| {
                spec == name
                    || spec
                        .strip_prefix(name.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
            .map(|(_, id)| (*id).clone())
    };
    let mut uses: BTreeMap<ComponentId, Vec<Value>> = BTreeMap::new();
    let scanned: BTreeSet<&ComponentId> = direct.values().flatten().collect();
    for dependent in scanned {
        let Some(de) = by_id.get(dependent) else {
            continue;
        };
        let ddir = comp_dir(&ws, de);
        for u in bit_core::consumers::check_dir(&ddir, &dependent.to_string(), &targets).uses {
            let Some(id) = owner_of(&u.package) else {
                continue;
            };
            uses.entry(id).or_default().push(json!({ "dependent": dependent.to_string(), "file": path_str(&ddir.join(&u.file)), "line": u.line, "export": u.export, "verdict": u.verdict, "note": u.note }));
        }
    }
    // bit.cloud's dependents of the changed components, broken down as `bitx impact` does
    let remote_impact: Option<Result<bit_core::impact::Impact>> =
        remote.then(|| bit_core::impact::impact_for(&ws, &st, &seeds, st.lane.as_ref(), false));
    // the package names of the changed components and their dependents: how a repository without Bit names them
    let mut packages = Map::new();
    let mut components = Vec::new();
    for (id, changes) in &api {
        let Some(e) = by_id.get(id) else { continue };
        let dir = comp_dir(&ws, e);
        let package_json = bit_core::impact::read_package_json(&dir);
        if let Some(name) = bit_core::impact::package_name_in(&dir, &package_json) {
            packages.insert(id.to_string(), json!(name));
        }
        // the entry as the comparison read it (a manifest's `types`/`exports` entry when measured from a revision)
        let main_file = if base.is_some() {
            bit_core::api::entry_file_at(&dir, e.main_file(), &package_json)
        } else {
            e.main_file().to_string()
        };
        let now = bit_core::api::package_api(&id.to_string(), &dir, &main_file);
        let located = bit_core::api_locate::locate(&dir, &now, changes);
        let changes_json: Vec<Value> = changes
            .iter()
            .zip(located)
            .map(|(c, at)| {
                let mut v = json!(c);
                if let Some(at) = at {
                    v["file"] = json!(path_str(&dir.join(&at.file)));
                    v["line"] = json!(at.line);
                    v["column"] = json!(at.column);
                }
                v
            })
            .collect();
        let users: BTreeSet<String> = dependents
            .iter()
            .filter(|(_, reached)| reached.contains(&id.to_string()))
            .map(|(d, _)| d.to_string())
            .collect();
        let mut comp = json!({
            "id": id.to_string(),
            "bump": bit_core::api::bump(changes),
            "changes": changes_json,
            "dependents": users,
            "uses": uses.remove(id).unwrap_or_default(),
        });
        if let Some(names) = not_compared.get(&id.to_string()) {
            comp["notCompared"] = json!(names);
        }
        // the dependents only bit.cloud knows: its count includes the workspace's own
        if let Some(Ok(r)) = &remote_impact {
            let on_cloud = r
                .changes
                .iter()
                .find(|c| c.component_id.split('@').next() == Some(id.to_string().as_str()))
                .map(|c| {
                    c.component_ids
                        .iter()
                        .filter(|d| !users.contains(d.split('@').next().unwrap_or(d)))
                        .count()
                })
                .unwrap_or(0);
            comp["remoteDependents"] = json!(on_cloud);
        }
        components.push(comp);
    }
    for id in dependents.keys().filter(|id| !api.contains_key(*id)) {
        if let Some(name) = by_id
            .get(id)
            .and_then(|e| bit_core::impact::package_name(&comp_dir(&ws, e)))
        {
            packages.insert(id.to_string(), json!(name));
        }
    }
    let mut out = json!({ "components": components, "base": base_label, "packages": packages });
    match remote_impact {
        // the breakdown: your scope, the rest of your organization (by scope), other organizations
        Some(Ok(r)) => {
            let entities = |list: &[bit_core::impact::ImpactEntity]| {
                list.iter()
                    .map(|x| json!({ "id": x.id, "count": x.count }))
                    .collect::<Vec<_>>()
            };
            out["remote"] = json!({
                "total": r.total,
                "laneScope": r.lane_scope,
                "inScope": r.components.len(),
                "scopes": entities(&r.scopes),
                "accounts": entities(&r.accounts),
                "publicOnly": r.public_only,
                "error": r.remote_error,
            });
        }
        Some(Err(e)) => out["remote"] = json!({ "error": e.to_string() }),
        None => {}
    }
    Ok(out)
}

fn join_linux(dir: &str, rel: &str) -> String {
    match dir {
        "" | "." => rel.to_string(),
        d => format!("{d}/{rel}"),
    }
}

// ---- config ----

/// legacy's getConfigForDiffByCompObject: the dependencies as `id@version (lifecycle) (source)` sorted (a dependency
/// on one of `modified`: `@<modified>`), and the aspects' configs (not the builder's or the dependency-resolver's).
fn config_for_diff(version: &Value, modified: &[String]) -> Value {
    let exts = version["extensions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let dr = exts
        .iter()
        .find(|e| ext_id(e).as_deref() == Some("teambit.dependencies/dependency-resolver"));
    let mut deps: Vec<String> = dr
        .and_then(|e| e["data"]["dependencies"].as_array())
        .into_iter()
        .flatten()
        .map(|d| {
            let id = d["id"].as_str().unwrap_or_default();
            let id = if d["__type"] == "package" {
                id.to_string()
            } else {
                id.split('@').next().unwrap_or(id).to_string()
            };
            let version = if modified.contains(&id) {
                "<modified>".to_string()
            } else {
                d["version"].as_str().unwrap_or_default().to_string()
            };
            let source = d["source"]
                .as_str()
                .map(|s| format!("({s})"))
                .unwrap_or_default();
            format!(
                "{id}@{version} ({}) {source}",
                d["lifecycle"].as_str().unwrap_or_default()
            )
        })
        .collect();
    deps.sort();
    let mut aspects: Vec<(String, Value)> = exts
        .iter()
        .filter_map(|e| {
            let id = ext_id(e)?;
            if id == "teambit.pipelines/builder" || id == "teambit.dependencies/dependency-resolver"
            {
                return None;
            }
            let id = match e["extensionId"]["version"].as_str() {
                Some(v) if !v.is_empty() => format!("{id}@{v}"),
                _ => id,
            };
            let cfg: Map<String, Value> = e["config"]
                .as_object()?
                .iter()
                .filter(|(k, _)| !k.starts_with("__"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (!cfg.is_empty()).then(|| (id, Value::Object(cfg)))
        })
        .collect();
    aspects.sort_by(|a, b| a.0.cmp(&b.0));
    json!({ "dependencies": deps, "aspects": aspects.into_iter().collect::<Map<String, Value>>() })
}

/// The workspace's Version of each entry (as snap would build it), with the model it came from.
pub(crate) fn built(
    ws: &Workspace,
    bitmap: &BitMap,
    entries: &[&BitMapEntry],
) -> Result<Vec<(ComponentId, bit_core::show::Built)>> {
    let ctx = bit_core::fs_version::WorkspaceContext::new(
        &ws.root,
        &bitmap.entries,
        ws.config()?.as_ref(),
    );
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let repo = Repository::open(&ws.scope_path).ok();
    entries
        .iter()
        .map(|e| {
            let model = repo
                .as_ref()
                .and_then(|r| ModelComponent::load(r, &e.id()).ok().flatten());
            Ok((
                e.id(),
                bit_core::show::build_from_workspace(
                    &ctx,
                    &ignore,
                    &root_dirs,
                    e,
                    repo.as_ref(),
                    model.as_ref(),
                )?,
            ))
        })
        .collect()
}

fn modified_by_config() -> Result<Value> {
    let ws = workspace()?;
    let report = bit_core::status::status(&ws)?;
    let ids: Vec<ComponentId> = report
        .components
        .iter()
        .filter(|c| !c.is_new && (c.is_modified() || c.auto_tag_pending || c.pending_delete))
        .map(|c| c.id.clone())
        .collect();
    let id_strs: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    let bitmap = ws.bitmap()?;
    let entries: Vec<&BitMapEntry> = bitmap
        .entries
        .iter()
        .filter(|e| ids.contains(&e.id()))
        .collect();
    let mut out = Vec::new();
    for (id, b) in built(&ws, &bitmap, &entries)? {
        let Some(stored) = &b.stored else { continue };
        let wsc = config_for_diff(&b.value, &id_strs);
        let scope = config_for_diff(&stored.value, &[]);
        let same_deps = wsc["dependencies"] == scope["dependencies"];
        let same_aspects = wsc["aspects"] == scope["aspects"];
        if same_deps && same_aspects {
            continue;
        }
        let version = bitmap
            .entries
            .iter()
            .find(|e| e.id() == id)
            .map(|e| e.version().to_string())
            .unwrap_or_default();
        let mut r = json!({ "id": id.to_string(), "version": version });
        if !same_deps {
            r["dependencies"] =
                json!({ "workspace": wsc["dependencies"], "scope": scope["dependencies"] });
        }
        if !same_aspects {
            r["aspects"] = json!({ "workspace": wsc["aspects"], "scope": scope["aspects"] });
        }
        out.push(r);
    }
    Ok(Value::Array(out))
}

// ---- metadata ----

fn comps_metadata() -> Result<Value> {
    let ws = workspace()?;
    let bitmap = ws.bitmap()?;
    let entries = listed(&bitmap);
    let apps = bit_core::apps::list(&ws)
        .map(|a| a.apps)
        .unwrap_or_default();
    let icons_dir = ws.scope_path.join("env-icons");
    let mut out = Vec::new();
    for (id, b) in built(&ws, &bitmap, &entries)? {
        let ext = |name: &str| {
            b.value["extensions"]
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .find(|e| ext_id(e).as_deref() == Some(name))
                        .cloned()
                })
                .unwrap_or(Value::Null)
        };
        let envs = ext("teambit.envs/envs");
        let deprecated = ext("teambit.component/deprecation")["config"]["deprecate"] == true;
        let icon = envs["data"]["icon"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let mut env = json!({ "id": envs["data"]["id"], "icon": icon });
        if let Some(name) = envs["data"]["name"].as_str() {
            env["name"] = json!(name);
        }
        if !icon.is_empty() {
            if let Some(p) = env_icon(&icons_dir, &icon) {
                env["localIconPath"] = json!(path_str(&p));
            }
        }
        let mut m = json!({ "id": id.to_string(), "isDeprecated": deprecated, "env": env });
        if let Some(app) = apps.iter().find(|a| a.id == id) {
            m["appName"] = json!(app.name);
        }
        out.push(m);
    }
    Ok(Value::Array(out))
}

/// The env's icon saved in the scope (fetched the first time): legacy's `env-icons/<filenamify(url)>`.
fn env_icon(dir: &Path, url: &str) -> Option<PathBuf> {
    let path = dir.join(filenamify(url));
    if path.is_file() {
        return Some(path);
    }
    // (bounded: a stalled download leaves the icon out rather than holding the IDE's component list)
    let agent: bit_core::platform::HttpAgent = bit_core::platform::http_agent("ide", |c| {
        c.timeout_global(Some(std::time::Duration::from_secs(10)))
    });
    let svg = agent
        .get(url)
        .call()
        .ok()?
        .into_body()
        .read_to_string()
        .ok()?;
    std::fs::create_dir_all(dir).ok()?;
    std::fs::write(&path, svg).ok()?;
    Some(path)
}

/// filenamify(s, { replacement: '-' }): each run of reserved characters becomes one `-`.
fn filenamify(s: &str) -> String {
    let reserved = |c: char| {
        matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 0x20
    };
    let mut out = String::new();
    let mut in_run = false;
    for c in s.chars() {
        if reserved(c) {
            if !in_run {
                out.push('-');
            }
            in_run = true;
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out
}

// ---- history ----

fn history_metadata(path: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut parts = l.splitn(2, ' ');
            let id = parts.next().filter(|s| !s.is_empty())?;
            Some((id.to_string(), parts.next().unwrap_or("").to_string()))
        })
        .collect()
}

/// A backup directory's files, newest first: { path, fileId, reason }.
fn history(
    dir: &Path,
    file_id: impl Fn(&str) -> Option<String>,
    meta: &HashMap<String, String>,
) -> Vec<Value> {
    let mut items: Vec<(Vec<i64>, Value)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|d| {
            let name = d.file_name().to_string_lossy().to_string();
            let id = file_id(&name)?;
            let stamp: Vec<i64> = id.split('-').map(|p| p.parse().unwrap_or(0)).collect();
            let mut v = json!({ "path": path_str(&d.path()), "fileId": id });
            if let Some(r) = meta.get(&id) {
                v["reason"] = json!(r);
            }
            Some((stamp, v))
        })
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0));
    items.into_iter().map(|(_, v)| v).collect()
}

// ---- lanes ----

fn lane_history(lane: Option<&str>) -> Result<Value> {
    let ws = workspace()?;
    let on_main = match lane {
        Some(l) => l == bit_core::heads::DEFAULT_LANE,
        None => ws.bitmap()?.lane_id().is_none(),
    };
    if on_main {
        return Ok(json!({ "entries": [], "isMain": true }));
    }
    let (_, items) = bit_core::lane::history(&ws, &bit_core::remote::Remote::new(), lane)?;
    let entries: Vec<Value> = items.iter().map(|h| json!({ "id": h.id, "date": h.date, "username": h.username, "message": h.message, "components": h.components })).collect();
    Ok(json!({ "entries": entries, "isMain": false }))
}

/// legacy's toLaneDiffForIDEResult: each changed file with both sides' contents, the fields that changed.
fn lane_diff_for_ide(ws: &Workspace, r: &bit_core::lane_diff::LaneDiffReport) -> Result<Value> {
    let repo = Repository::open(&ws.scope_path)?;
    let flags = crate::diff_view::Flags {
        name_only: false,
        stat: false,
        files_only: false,
        configs_only: false,
        json: true,
        no_pager: true,
    };
    let files_at = |id: &ComponentId, label: &str| -> HashMap<String, String> {
        let hash = if bit_core::hash::is_hash(label) && repo.has(label) {
            Some(label.to_string())
        } else {
            ModelComponent::load(&repo, id)
                .ok()
                .flatten()
                .and_then(|m| m.resolve(label))
        };
        hash.and_then(|h| Version::load(&repo, &h).ok().flatten())
            .map(|v| {
                v.files()
                    .into_iter()
                    .map(|f| (f.relative_path, f.hash))
                    .collect()
            })
            .unwrap_or_default()
    };
    let comps: Vec<Value> = r
        .diffs
        .iter()
        .map(|d| {
            // the two versions' hashes (the labels are a lane's or entry's name and a short hash)
            let (from_hash, to_hash) = r.heads.iter().find(|(id, _, _)| *id == d.id).map(|(_, f, t)| (f.as_str(), t.as_str())).unwrap_or((d.from.as_str(), d.to.as_str()));
            let (from, to) = (files_at(&d.id, from_hash), files_at(&d.id, to_hash));
            let files: Vec<Value> = d
                .files
                .iter()
                .map(|f| {
                    let status = match f.status {
                        bit_core::diff::FileStatus::Added => "NEW",
                        bit_core::diff::FileStatus::Modified => "MODIFIED",
                        bit_core::diff::FileStatus::Deleted => "DELETED",
                    };
                    let content = |m: &HashMap<String, String>| m.get(&f.path).map(|h| source(&repo, h)).unwrap_or_default();
                    json!({ "filePath": f.path, "status": status, "fromContent": content(&from), "toContent": content(&to) })
                })
                .collect();
            let mut v = json!({ "id": d.id.to_string(), "hasDiff": d.has_diff(), "filesDiff": files });
            if let Some(fields) = crate::diff_view::to_json(d, &flags, None).get("fieldsDiff") {
                v["fieldsDiff"] = fields.clone();
            }
            v
        })
        .collect();
    let ids = |v: &[ComponentId]| v.iter().map(|i| i.to_string()).collect::<Vec<_>>();
    Ok(json!({
        "newCompsFrom": ids(&r.new_in_from),
        "newCompsTo": ids(&r.new_in_to),
        "compsWithDiff": comps,
        "compsWithNoChanges": ids(&r.unchanged),
        "toLaneName": r.to,
        "fromLaneName": r.from,
        "failures": r.failures.iter().map(|(id, msg)| json!({ "id": id.to_string(), "msg": msg })).collect::<Vec<_>>(),
    }))
}

// ---- file history ----

pub(crate) struct FileLog {
    pub(crate) file_hash: String,
    pub(crate) parent_file_hash: Option<String>,
    pub(crate) json: Value,
}

/// The component and the component-relative path of a workspace file.
fn file_in_component(ws: &Workspace, bitmap: &BitMap, file: &str) -> Option<(String, String)> {
    let abs = if Path::new(file).is_absolute() {
        PathBuf::from(file)
    } else {
        std::env::current_dir().ok()?.join(file)
    };
    // the IDE's path may go through a symlink the workspace root doesn't (macOS's /var → /private/var); a deleted
    // file: its directory's real path
    let real = abs
        .canonicalize()
        .ok()
        .or_else(|| Some(abs.parent()?.canonicalize().ok()?.join(abs.file_name()?)));
    let rel = abs
        .strip_prefix(&ws.root)
        .ok()
        .or_else(|| real.as_deref()?.strip_prefix(&ws.root).ok())?
        .to_string_lossy()
        .replace('\\', "/");
    let e = bitmap
        .entries
        .iter()
        .filter(|e| {
            matches!(e.root_dir(), "" | ".") || rel.starts_with(&format!("{}/", e.root_dir()))
        })
        .max_by_key(|e| {
            if matches!(e.root_dir(), "" | ".") {
                0
            } else {
                e.root_dir().len()
            }
        })?;
    let in_comp = match e.root_dir() {
        "" | "." => rel.clone(),
        d => rel[d.len() + 1..].to_string(),
    };
    Some((e.id().to_string(), in_comp))
}

/// legacy's getFileHistoryHashes: the versions that changed the file, oldest first, with the file's hash and its
/// hash in the parent.
pub(crate) fn file_history(file: &str) -> Result<Vec<FileLog>> {
    let ws = workspace()?;
    let bitmap = ws.bitmap()?;
    let Some((id, rel)) = file_in_component(&ws, &bitmap, file) else {
        return Ok(vec![]);
    };
    let Some(d) = crate::workspace_cmds::log_data(&ws, &id)? else {
        return Ok(vec![]);
    };
    let logs = crate::workspace_cmds::log_entries(&ws, &id, &d, None);
    let by_hash: HashMap<&str, &Version> =
        d.versions.iter().map(|v| (v.hash.as_str(), v)).collect();
    let file_hash_in = |hash: &str| -> Option<String> {
        let files = match by_hash.get(hash) {
            Some(v) => v.files(),
            None => Version::load(&d.repo, hash).ok().flatten()?.files(),
        };
        files
            .into_iter()
            .find(|f| f.relative_path == rel)
            .map(|f| f.hash)
    };
    let mut out = Vec::new();
    for log in logs {
        let hash = log["hash"].as_str().unwrap_or_default().to_string();
        let Some(file_hash) = file_hash_in(&hash) else {
            continue;
        };
        let parents: Vec<String> = log["parents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str().map(String::from))
            .collect();
        let from_parents: Vec<Option<String>> = parents.iter().map(|p| file_hash_in(p)).collect();
        let parent_file_hash = match from_parents.len() {
            0 => None,
            1 => from_parents[0].clone(),
            // a merge snap one of whose parents has the file as it is didn't change it
            _ if from_parents
                .iter()
                .any(|h| h.as_deref() == Some(file_hash.as_str())) =>
            {
                Some(file_hash.clone())
            }
            _ => from_parents[0].clone(),
        };
        if parent_file_hash.as_deref() == Some(file_hash.as_str()) {
            continue;
        }
        let mut json = json!({ "hash": hash, "username": log["username"], "email": log["email"], "date": log["date"].as_str().unwrap_or("<N/A>"), "message": log["message"] });
        if let Some(t) = log.get("tag") {
            json["tag"] = t.clone();
        }
        json["fileHash"] = json!(file_hash);
        if let Some(p) = &parent_file_hash {
            json["parentFileHash"] = json!(p);
        }
        json["parentHashes"] = json!(parents);
        out.push(FileLog {
            file_hash,
            parent_file_hash,
            json,
        });
    }
    // a lean import brings older versions' files later: what the history points to is fetched now, as legacy
    // imports a missing version with its files (the IDE opens these by hash with catObject; blame reads them)
    let mut missing: Vec<String> = out
        .iter()
        .flat_map(|l| std::iter::once(&l.file_hash).chain(l.parent_file_hash.as_ref()))
        .filter(|h| !d.repo.has(h))
        .cloned()
        .collect();
    missing.sort();
    missing.dedup();
    if let (false, Some((scope, _))) = (missing.is_empty(), id.split_once('/')) {
        if let Err(e) = bit_core::import::fetch_objects_into(
            &d.repo,
            &bit_core::remote::Remote::new(),
            scope,
            None,
            &missing,
        ) {
            eprintln!("unable to fetch the file history's objects from {scope}: {e:#}");
        }
    }
    Ok(out)
}

/// `bitx blame <file>` (legacy BlameCmd): [`blame`] as legacy's table - short hash, tag, author, date, the message's
/// first line (`--include-message`), the line number and the line.
pub(crate) fn blame_cmd(file: &str, include_message: bool) -> Result<()> {
    let lines = blame(file)?;
    let rows: Vec<Vec<String>> = lines
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            let text = |k: &str| l[k].as_str().unwrap_or_default().to_string();
            let message = if include_message {
                text("message")
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string()
            } else {
                String::new()
            };
            vec![
                text("hash").chars().take(9).collect(),
                text("tag"),
                text("username"),
                text("date"),
                message,
                format!("{})", l["lineNumber"]),
                text("lineContent"),
            ]
        })
        .collect();
    if rows.is_empty() {
        println!(
            "{}",
            crate::pretty::Style::detect().yellow("no results found")
        );
        return Ok(());
    }
    print!("{}", blame_table(&rows));
    Ok(())
}

/// Rows as legacy's getEmptyTableWithoutStyle prints them: each column padded to its widest cell, one space apart.
fn blame_table(rows: &[Vec<String>]) -> String {
    let widths: Vec<usize> = (0..rows[0].len())
        .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for r in rows {
        let cells: Vec<String> = r
            .iter()
            .zip(&widths)
            .map(|(cell, w)| format!("{cell:<w$}"))
            .collect();
        out.push_str(cells.join(" ").trim_end());
        out.push('\n');
    }
    out
}

/// legacy's blame: each line of the file's last version, with the version that last changed it (newest first,
/// diffing each version against its parent; what no version changed is the oldest one's).
fn blame(file: &str) -> Result<Value> {
    let mut logs = file_history(file)?;
    if logs.is_empty() {
        return Ok(json!([]));
    }
    logs.reverse();
    let ws = workspace()?;
    let repo = Repository::open(&ws.scope_path)?;
    let lines: Vec<String> = source(&repo, &logs[0].file_hash)
        .split('\n')
        .map(String::from)
        .collect();
    let mut blamed: Vec<Option<usize>> = vec![None; lines.len()];
    let mut previous: Vec<Option<String>> = vec![None; lines.len()];
    for (i, log) in logs.iter().enumerate() {
        if blamed.iter().all(Option::is_some) {
            break;
        }
        let Some(parent) = &log.parent_file_hash else {
            continue;
        };
        let (current, parent) = (source(&repo, &log.file_hash), source(&repo, parent));
        let mut line = 0usize;
        let mut removed: HashMap<usize, String> = HashMap::new();
        let mut added: Vec<usize> = Vec::new();
        let mut removed_run = 0usize;
        for (kind, text) in bit_core::diff::line_diff(&parent, &current) {
            match kind {
                '+' => {
                    removed_run = 0;
                    if line < blamed.len() && blamed[line].is_none() {
                        blamed[line] = Some(i);
                        added.push(line);
                    }
                    line += 1;
                }
                '-' => {
                    removed.insert(line + removed_run, text);
                    removed_run += 1;
                }
                _ => {
                    removed_run = 0;
                    line += 1;
                }
            }
        }
        for (n, text) in removed {
            if added.contains(&n) {
                previous[n] = Some(text);
            }
        }
    }
    let oldest = logs.len() - 1;
    Ok(Value::Array(
        lines
            .iter()
            .enumerate()
            .map(|(n, content)| {
                let log = &logs[blamed[n].unwrap_or(oldest)].json;
                let mut v = json!({ "lineNumber": n + 1, "lineContent": content, "username": log["username"], "email": log["email"], "date": log["date"], "message": log["message"], "hash": log["hash"] });
                if let Some(t) = log.get("tag") {
                    v["tag"] = t.clone();
                }
                if let Some(p) = &previous[n] {
                    v["previousLineContent"] = json!(p);
                }
                v
            })
            .collect(),
    ))
}

/// legacy's getChangedFilesFromParent: the files the version changed from its first parent (absolute paths), and
/// the ones only the parent has (component-relative, like legacy's).
fn changed_files_from_parent(id: &str) -> Result<Value> {
    let ws = workspace()?;
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let (cid, v) = version_of(&ws, &repo, id)?;
    let parent = v.parents().first().and_then(|p| {
        ensure_version(&repo, &cid, p);
        Version::load(&repo, p).ok().flatten()
    });
    let parent_files: HashMap<String, String> = parent
        .map(|p| {
            p.files()
                .into_iter()
                .map(|f| (f.relative_path, f.hash))
                .collect()
        })
        .unwrap_or_default();
    let dir = bitmap
        .entries
        .iter()
        .find(|e| e.id() == cid)
        .map(|e| comp_dir(&ws, e))
        .unwrap_or_else(|| ws.root.clone());
    let files = v.files();
    let mut out: Vec<Value> = files
        .iter()
        .filter(|f| parent_files.get(&f.relative_path) != Some(&f.hash))
        .map(|f| {
            let mut x =
                json!({ "filePath": path_str(&dir.join(&f.relative_path)), "hash": f.hash });
            if let Some(p) = parent_files.get(&f.relative_path) {
                x["parentHash"] = json!(p);
            }
            x
        })
        .collect();
    let names: HashSet<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();
    let mut parent_only: Vec<(&String, &String)> = parent_files
        .iter()
        .filter(|(p, _)| !names.contains(p.as_str()))
        .collect();
    parent_only.sort();
    out.extend(
        parent_only
            .into_iter()
            .map(|(p, h)| json!({ "filePath": p, "parentHash": h })),
    );
    Ok(Value::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_str_uses_the_platform_separators_for_a_linux_style_root_dir() {
        let p = std::env::temp_dir()
            .join("ws")
            .join("ui/button")
            .join("index.ts");
        let s = path_str(&p);
        if cfg!(windows) {
            assert!(!s.contains('/'), "{s}");
            assert!(s.ends_with(r"ws\ui\button\index.ts"), "{s}");
        } else {
            assert!(s.ends_with("ws/ui/button/index.ts"), "{s}");
        }
    }
}
