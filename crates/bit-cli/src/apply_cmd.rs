//! `bitx apply --file <json>` (the `teambit.dot-cli/apply` aspect Bit Cloud's workspace image installs): writes
//! files and config into components from a JSON array - updating workspace components, importing the ones the
//! workspace lacks, creating new ones, forking - then installs, and optionally snaps or tags and exports. It's how
//! Bit Cloud writes an AI agent's changes into a cloud workspace (`bit apply --file <f> --json -x
//! --restart-vscode-servers`).
//!
//! `apply` is also git's: bitx runs Bit's only when the arguments are Bit's (`--file`, `--json`, `--snap`, a JSON
//! array…); `bitx git apply` is always git's.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use clap::Parser;
use serde_json::{json, Map, Value};

use bit_core::models::ComponentId;
use bit_core::workspace::Workspace;

use crate::pretty::Style;

#[derive(Parser, Debug)]
#[command(
    name = "apply",
    about = "Apply files and config to components from JSON: update, import, create or fork them, then install (and snap or tag, and export)",
    long_about = "Apply files and config to components from JSON (Bit Cloud's apply): an array of\n  { componentId, files: [{ path, content (base64), delete }], aspects, isNew, mainFile, message, version, forkFrom,\n    dependencies, newDependencies }\nWorkspace components get the files and the aspects config; components the workspace lacks are imported first; isNew\nones are created at defaultDirectory; with forkFrom (all entries), forked. Then the dependencies are installed\n(--skip-dependency-installation skips it), and with --snap or --tag the components get versions (--push exports them).",
    after_help = "`bitx git apply` runs git's apply."
)]
pub struct ApplyArgs {
    /// the JSON array (or --file)
    data: Option<String>,
    /// read the JSON from this file
    #[arg(short = 'f', long, value_name = "FILE-PATH")]
    file: Option<PathBuf>,
    /// snap the components (by default they stay as they are: new, or modified)
    #[arg(long)]
    snap: bool,
    /// tag instead of snap (the entry's `version`, else a patch)
    #[arg(long)]
    tag: bool,
    /// export the new versions to their scopes
    #[arg(long)]
    push: bool,
    /// the versions' message (else an entry's own)
    #[arg(short, long)]
    message: Option<String>,
    /// on this lane: created when the workspace is on main (and the remote doesn't have it)
    #[arg(long, value_name = "LANE-ID")]
    lane: Option<String>,
    /// run the build pipeline on the new versions
    #[arg(long)]
    build: bool,
    /// with --build: test failures don't fail it
    #[arg(long)]
    loose: bool,
    /// with --build: no tests
    #[arg(long)]
    skip_tests: bool,
    /// legacy's: accepted (bitx runs no snap pipeline without --build)
    #[arg(long)]
    disable_snap_pipeline: bool,
    /// with --build: keep the versions when it fails
    #[arg(long)]
    ignore_build_errors: bool,
    /// rebuild the components' saved dependency graphs first
    #[arg(long)]
    rebuild_deps_graph: bool,
    /// snap despite these issues (comma-separated; none given: all)
    #[arg(short = 'i', long, num_args = 0..=1, default_missing_value = "*", value_name = "ISSUES")]
    ignore_issues: Option<String>,
    /// with --json: the result on one line, with "end": true (legacy's stream)
    #[arg(long)]
    stream: bool,
    /// the result as JSON: { snappedIds, exportedIds, newIds, updatedIds } (a failure: { code: 1, error, stack })
    #[arg(short, long)]
    json: bool,
    /// legacy's notification to its bit server (IDE servers restart): bitx has no server to notify - accepted
    #[arg(long)]
    restart_vscode_servers: bool,
    /// don't install dependencies afterwards
    #[arg(short = 'x', long)]
    skip_dependency_installation: bool,
}

/// Flags only Bit's apply has (git's apply has none of them).
const BIT_FLAGS: &[&str] = &[
    "-f",
    "--file",
    "-j",
    "--json",
    "-x",
    "--skip-dependency-installation",
    "--snap",
    "--tag",
    "--push",
    "-m",
    "--message",
    "--lane",
    "--build",
    "--loose",
    "--skip-tests",
    "--disable-snap-pipeline",
    "--ignore-build-errors",
    "--rebuild-deps-graph",
    "-i",
    "--ignore-issues",
    "--stream",
    "--restart-vscode-servers",
];

/// Whether `apply`'s arguments are Bit's: one of its flags (`--file=x` too), or the JSON data itself - or only
/// `--help`/`-h`, Bit's help (`bitx git apply --help` is git's).
pub fn is_bit_apply(args: &[OsString]) -> bool {
    if let [only] = args {
        if only == "--help" || only == "-h" {
            return true;
        }
    }
    args.iter().filter_map(|a| a.to_str()).any(|a| {
        let flag = a.split('=').next().unwrap_or(a);
        BIT_FLAGS.contains(&flag) || a.trim_start().starts_with('[')
    })
}

struct FileIn {
    path: String,
    content: String,
    delete: bool,
}

struct Entry {
    id: ComponentId,
    files: Option<Vec<FileIn>>,
    aspects: Option<Map<String, Value>>,
    is_new: bool,
    main_file: Option<String>,
    message: Option<String>,
    version: Option<String>,
    fork_from: Option<String>,
    /// in the workspace before the apply
    existed: bool,
}

/// `bitx apply …` (the arguments after `apply`).
pub fn run(args: Vec<OsString>) -> Result<()> {
    // (its usage line says how it runs: `bitx apply`)
    let cmd = <ApplyArgs as clap::CommandFactory>::command()
        .bin_name(format!("{} apply", bit_core::program::BIT));
    let a = cmd
        .try_get_matches_from(std::iter::once(OsString::from("apply")).chain(args))
        .and_then(|m| <ApplyArgs as clap::FromArgMatches>::from_arg_matches(&m))
        .map_err(|e| {
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                let _ = e.print();
                bit_core::diag::exit(0);
            }
            anyhow!("{}", e.to_string().trim_start_matches("error: ").trim_end())
        })?;
    if !a.json {
        let r = apply(&a)?;
        report(&r);
        return Ok(());
    }
    // --json: everything apply prints goes to stderr; stdout is the result
    let r = {
        let _quiet = crate::ide::StdoutToStderr::start();
        apply(&a)
    };
    match r {
        Ok(mut data) => {
            if a.stream {
                data["end"] = json!(true);
                println!("{}", serde_json::to_string(&data)?);
            } else {
                println!("{}", serde_json::to_string_pretty(&data)?);
            }
            Ok(())
        }
        Err(e) => {
            // legacy ApplyCmd.json's failure: { code: 1, error, stack }, exit code 1
            let out = json!({ "code": 1, "error": format!("{e:#}"), "stack": format!("{e:?}") });
            println!(
                "{}",
                if a.stream {
                    serde_json::to_string(&out)?
                } else {
                    serde_json::to_string_pretty(&out)?
                }
            );
            bit_core::diag::exit(1);
        }
    }
}

/// legacy ApplyCmd.report: the snapped, exported, new and updated components, a section each.
fn report(r: &Value) {
    let st = Style::detect();
    let mut sections = Vec::new();
    for (title, key) in [
        ("snapped components", "snappedIds"),
        ("exported components", "exportedIds"),
        ("new components", "newIds"),
        ("updated components", "updatedIds"),
    ] {
        let ids: Vec<&str> = r[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !ids.is_empty() {
            sections.push(format!("{}\n{}", st.bold(title), ids.join("\n")));
        }
    }
    if sections.is_empty() {
        println!("{}", st.dim("nothing was applied"));
    } else {
        println!("{}", sections.join("\n\n"));
    }
}

/// A component-relative path that stays inside the component.
fn safe_relative(p: &str) -> Result<String> {
    let path = Path::new(p);
    if p.is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        bail!("file path \"{p}\" must be relative to its component, inside it");
    }
    Ok(p.replace('\\', "/").trim_start_matches("./").to_string())
}

/// legacy ApplyCmd.parseData: an array, each item with a componentId, each file with a path; contents are base64.
fn parse_entries(ws: &Workspace, data: &str) -> Result<Vec<Entry>> {
    let parsed: Value = serde_json::from_str(data)
        .map_err(|e| anyhow!("failed parsing the data entered as JSON. err {e}"))?;
    let items = parsed
        .as_array()
        .ok_or_else(|| anyhow!("expect data to be an array"))?;
    let bitmap = ws.bitmap()?;
    let default_scope = ws.default_scope()?.unwrap_or_default();
    items
        .iter()
        .map(|item| {
            let raw = item["componentId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("expect data item to have \"componentId\" prop"))?;
            // legacy resolveComponentId: a workspace component by its name or id, else the id as given
            let existing = bitmap.find(raw);
            let id = match existing {
                Some(e) => e.id(),
                None => {
                    // (legacy ComponentID.fromString: the scope is what's before the first '/', dotted or not; a bare
                    // name is the default scope's)
                    let (mut id, _) = ComponentId::parse(raw);
                    if id.scope.is_empty() {
                        if raw.contains('/') {
                            id = ComponentId::parse_scoped(raw).0;
                        } else {
                            id.scope = default_scope.clone();
                        }
                    }
                    id
                }
            };
            let files = match item["files"].as_array() {
                None => None,
                Some(list) => Some(
                    list.iter()
                        .map(|f| {
                            let path = f["path"]
                                .as_str()
                                .filter(|p| !p.is_empty())
                                .ok_or_else(|| anyhow!("expect file to have \"path\" prop"))?;
                            let content = match f["content"].as_str().filter(|c| !c.is_empty()) {
                                Some(c) => {
                                    let bytes = base64::engine::general_purpose::STANDARD
                                        .decode(c.trim())
                                        .with_context(|| {
                                            format!("the content of {path} isn't base64")
                                        })?;
                                    String::from_utf8_lossy(&bytes).into_owned()
                                }
                                None => String::new(),
                            };
                            Ok(FileIn {
                                path: safe_relative(path)?,
                                content,
                                delete: f["delete"].as_bool().unwrap_or(false),
                            })
                        })
                        .collect::<Result<Vec<_>>>()?,
                ),
            };
            let s = |k: &str| item[k].as_str().filter(|v| !v.is_empty()).map(String::from);
            Ok(Entry {
                id,
                files,
                aspects: item["aspects"].as_object().cloned(),
                is_new: item["isNew"].as_bool().unwrap_or(false),
                main_file: s("mainFile"),
                message: s("message"),
                version: s("version"),
                fork_from: s("forkFrom"),
                existed: existing.is_some(),
            })
        })
        .collect()
}

fn apply(a: &ApplyArgs) -> Result<Value> {
    if a.disable_snap_pipeline && a.ignore_build_errors {
        bail!("you can use either ignore-build-errors or disable-snap-pipeline, but not both");
    }
    let data = match (&a.data, &a.file) {
        (Some(d), _) => d.clone(),
        (None, Some(f)) => {
            std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?
        }
        (None, None) => bail!("expect the arg data or a file flag with the path to a file"),
    };
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let entries = parse_entries(&ws, &data)?;
    if let Some(lane) = &a.lane {
        create_lane_if_needed(&ws, lane)?;
    }
    let mut new_ids: Vec<String> = Vec::new();
    let mut updated_ids: Vec<String> = Vec::new();

    if entries.iter().any(|e| e.fork_from.is_some()) {
        if !entries.iter().all(|e| e.fork_from.is_some()) {
            bail!("when forkedFrom prop is used, all components must have the forkedFrom prop");
        }
        fork_all(&ws, &entries)?;
        new_ids.extend(entries.iter().map(|e| e.id.to_string()));
    } else {
        // the components the workspace lacks (not new ones): imported first, without installing
        let to_import: Vec<String> = entries
            .iter()
            .filter(|e| !e.is_new && !e.existed)
            .map(|e| e.id.to_string())
            .collect();
        if !to_import.is_empty() {
            let mut args: Vec<&str> = vec!["import"];
            args.extend(to_import.iter().map(String::as_str));
            args.push("--skip-dependency-installation");
            crate::ide::run_cli(&args)?;
        }
        let mut bitmap = ws.bitmap()?;
        let mut to_create: Vec<&Entry> = Vec::new();
        for e in &entries {
            let Some(idx) = bitmap.entries.iter().position(|b| b.id() == e.id) else {
                to_create.push(e);
                continue;
            };
            if e.is_new {
                bail!("component \"{}\" already exists in the workspace. please remove the \"isNew\" prop", e.id);
            }
            let root = ws.root.join(bitmap.entries[idx].root_dir());
            if let Some(files) = e.files.as_ref().filter(|f| !f.is_empty()) {
                update_files(&root, files, &e.id)?;
            }
            update_config(&mut bitmap.entries[idx], e.aspects.as_ref());
            updated_ids.push(bitmap.entries[idx].id_with_version());
        }
        ws.write_bitmap(&bitmap)?;
        create_components(&ws, &to_create)?;
        new_ids.extend(to_create.iter().map(|e| e.id.to_string()));
    }

    if !a.skip_dependency_installation {
        // (legacy: the new imports added to the policy, then installed)
        crate::ide::run_cli(&["install", "--add-missing-deps"])?;
    }
    // --restart-vscode-servers: legacy notifies its running bit server; bitx's IDE integration has no server (each
    // request reads the workspace afresh), so there's nothing to restart

    if !a.snap && !a.tag {
        return Ok(json!({ "snappedIds": [], "newIds": new_ids, "updatedIds": updated_ids }));
    }
    let ids: Vec<String> = entries.iter().map(|e| e.id.to_string()).collect();
    if a.rebuild_deps_graph {
        crate::remote_cmds::rebuild_deps(&ids)?;
    }
    let message = a
        .message
        .clone()
        .or_else(|| entries.iter().find_map(|e| e.message.clone()))
        .unwrap_or_default();
    let ignore = a.ignore_issues.as_deref();
    let report = if a.tag {
        let versioned: Vec<String> = entries
            .iter()
            .map(|e| match &e.version {
                Some(v) if !matches!(v.as_str(), "patch" | "minor" | "major") => {
                    format!("{}@{v}", e.id)
                }
                _ => e.id.to_string(),
            })
            .collect();
        // (an entry's release type, when it gives one instead of a version)
        let releases: std::collections::HashMap<String, String> = entries
            .iter()
            .filter_map(|e| {
                e.version
                    .as_ref()
                    .filter(|v| matches!(v.as_str(), "patch" | "minor" | "major"))
                    .map(|v| (e.id.to_string(), v.clone()))
            })
            .collect();
        let opts = bit_core::snap::TagOpts {
            unmodified: true,
            skip_auto_tag: true,
            ignore_issues: ignore.map(String::from),
            releases: (!releases.is_empty()).then_some(releases),
            ..Default::default()
        };
        bit_core::snap::tag(&ws, &message, &versioned, &opts)?
    } else {
        bit_core::snap::snap_skipping_auto(&ws, &message, &ids, ignore, true)?
    };
    let local_build = crate::remote_cmds::LocalBuild {
        build: a.build,
        skip_tests: a.skip_tests,
        loose: a.loose,
        ignore_build_errors: a.ignore_build_errors,
        ..Default::default()
    };
    if a.build {
        let deploy = if a.tag {
            bit_core::build_pipeline::Deploy::Tag
        } else {
            bit_core::build_pipeline::Deploy::Snap
        };
        crate::remote_cmds::build_new_versions(
            &ws,
            &Style::detect(),
            &report.snapped,
            &local_build,
            deploy,
        )?;
    }
    let snapped: Vec<String> = report
        .snapped
        .iter()
        .map(|s| {
            format!(
                "{}@{}",
                s.id,
                s.tag.clone().unwrap_or_else(|| s.hash.clone())
            )
        })
        .collect();
    let mut out = json!({ "snappedIds": snapped, "newIds": new_ids, "updatedIds": updated_ids });
    if a.push {
        // a lane goes as a whole; on main, these components' new versions
        if ws.bitmap()?.lane_id().is_some() {
            crate::ide::run_cli(&["export"])?;
        } else {
            let mut args: Vec<&str> = vec!["export"];
            args.extend(ids.iter().map(String::as_str));
            crate::ide::run_cli(&args)?;
        }
        out["exportedIds"] = json!(snapped);
    }
    Ok(out)
}

/// legacy createLaneIfNeeded: the current lane when it's this one; on main, a new lane - unless the remote has it.
fn create_lane_if_needed(ws: &Workspace, lane: &str) -> Result<()> {
    let id = bit_core::heads::LaneId::parse(lane)
        .ok_or_else(|| anyhow!("\"{lane}\" isn't a lane id (scope/name)"))?;
    if let Some(current) = ws.bitmap()?.lane_id() {
        if current == id.to_string() {
            return Ok(());
        }
        bail!("unable to apply to a different lane \"{lane}\" while the current lane is \"{current}\"");
    }
    let remote = bit_core::remote::Remote::new();
    if remote
        .list_lanes(&id.scope, &[id.to_string()])
        .is_ok_and(|l| l.iter().any(|(l, _)| l.name == id.name))
    {
        bail!("unable to apply to a lane \"{lane}\" that exists on the remote. please create a new lane");
    }
    crate::remote_cmds::lane_create(&id.name, Some(&id.scope), None)
}

/// legacy snapping.updateSourceFiles + workspace.write: each file written over (or added), or deleted; a component
/// left without files is refused.
fn update_files(root: &Path, files: &[FileIn], id: &ComponentId) -> Result<()> {
    for f in files {
        let p = root.join(&f.path);
        if f.delete {
            if p.is_file() {
                std::fs::remove_file(&p).with_context(|| format!("deleting {}", p.display()))?;
            }
            continue;
        }
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&p, &f.content).with_context(|| format!("writing {}", p.display()))?;
    }
    let has_files = walk_has_file(root);
    if !has_files {
        bail!("unable to update component {id}, all files were deleted");
    }
    Ok(())
}

fn walk_has_file(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let p = e.path();
            if p.is_dir() {
                e.file_name() != "node_modules" && walk_has_file(&p)
            } else {
                true
            }
        })
}

/// legacy updateConfigInBitmap: the entry's aspects into its .bitmap config - a new env replaces the current one
/// (its config and `teambit.envs/envs`), the rest merged over what's there.
fn update_config(
    entry: &mut bit_core::workspace::BitMapEntry,
    aspects: Option<&Map<String, Value>>,
) {
    let Some(aspects) = aspects else { return };
    let Some(obj) = entry.value.as_object_mut() else {
        return;
    };
    let mut config = match obj.get("config").and_then(Value::as_object) {
        None => {
            obj.insert("config".into(), Value::Object(aspects.clone()));
            return;
        }
        Some(c) => c.clone(),
    };
    let current_env = config
        .get("teambit.envs/envs")
        .filter(|v| *v != "-")
        .and_then(|v| v["env"].as_str())
        .map(String::from);
    let new_env = aspects
        .get("teambit.envs/envs")
        .and_then(|v| v["env"].as_str());
    if let (Some(cur), Some(_)) = (current_env, new_env) {
        if let Some(k) = config
            .keys()
            .find(|k| **k == cur || k.starts_with(&format!("{cur}@")))
            .cloned()
        {
            config.remove(&k);
        }
        config.remove("teambit.envs/envs");
    }
    for (k, v) in aspects {
        config.insert(k.clone(), v.clone());
    }
    obj.insert("config".into(), Value::Object(config));
}

/// legacy writeAndAddManyNewCompsFromFiles: each new component's files written at its defaultDirectory path (made
/// unique: equal ones prefixed with the owner or numbered, a taken directory numbered), then tracked with its main
/// file and config. A failure removes what was written.
fn create_components(ws: &Workspace, entries: &[&Entry]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let template = ws
        .config()?
        .and_then(|c| {
            c["teambit.workspace/workspace"]["defaultDirectory"]
                .as_str()
                .map(String::from)
        })
        .unwrap_or_else(|| "{scope}/{name}".into());
    let bitmap = ws.bitmap()?;
    let existing: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let mut planned: Vec<(ComponentId, String)> = entries
        .iter()
        .map(|e| {
            (
                e.id.clone(),
                bit_core::import::component_dir(&template, &e.id),
            )
        })
        .collect();
    bit_core::import::resolve_dirs(&mut planned, &existing);
    // (incrementPathIfConflicted: a directory that exists already gets the next free `<dir>_N`)
    let mut taken: Vec<String> = existing.clone();
    for (_, dir) in planned.iter_mut() {
        let busy =
            |d: &str, taken: &[String]| taken.iter().any(|t| t == d) || ws.root.join(d).exists();
        if busy(dir, &taken) {
            let mut n = 1;
            while busy(&format!("{dir}_{n}"), &taken) {
                n += 1;
            }
            *dir = format!("{dir}_{n}");
        }
        taken.push(dir.clone());
    }
    let mut mains = Vec::new();
    for e in entries {
        let files = e.files.as_ref().ok_or_else(|| anyhow!("snapData for {} is missing the \"files\" prop. this prop is required when creating a new component", e.id))?;
        let main = match &e.main_file {
            Some(m) => m.clone(),
            None => files
                .iter()
                .find(|f| f.path == "index.ts" || f.path == "index.js")
                .map(|f| f.path.clone())
                .ok_or_else(|| anyhow!("snapData for {} is missing the \"mainFile\" prop. this prop is required when creating a new component", e.id))?,
        };
        mains.push(main);
    }
    let written: Vec<PathBuf> = planned.iter().map(|(_, d)| ws.root.join(d)).collect();
    let result = (|| -> Result<()> {
        for (e, (_, dir)) in entries.iter().zip(&planned) {
            for f in e.files.iter().flatten().filter(|f| !f.delete) {
                let p = ws.root.join(dir).join(&f.path);
                std::fs::create_dir_all(p.parent().unwrap_or(&ws.root))?;
                std::fs::write(&p, &f.content)
                    .with_context(|| format!("writing {}", p.display()))?;
            }
        }
        for ((e, (_, dir)), main) in entries.iter().zip(&planned).zip(&mains) {
            let opts = bit_core::add::AddOptions {
                paths: vec![dir.clone()],
                cwd: ws.root.clone(),
                id: Some(e.id.name.clone()),
                main: Some(main.clone()),
                scope: Some(e.id.scope.clone()),
                ..Default::default()
            };
            bit_core::add::add(ws, &opts).with_context(|| format!("tracking {}", e.id))?;
        }
        // the entries' config, as legacy's trackMany sets it
        let mut bitmap = ws.bitmap()?;
        for e in entries {
            if let Some(b) = bitmap.entries.iter_mut().find(|b| b.id() == e.id) {
                update_config(b, e.aspects.as_ref());
            }
        }
        ws.write_bitmap(&bitmap)
    })();
    if let Err(err) = result {
        for dir in &written {
            let _ = std::fs::remove_dir_all(dir);
        }
        return Err(err);
    }
    Ok(())
}

/// legacy handleFork: each entry forked from its `forkFrom` to its id (imports updated to the new names); a fork
/// whose env is forked too uses the new env; then each gets its files and config.
fn fork_all(ws: &Workspace, entries: &[Entry]) -> Result<()> {
    for e in entries {
        let from = e.fork_from.as_deref().unwrap_or_default();
        crate::ide::run_cli(&[
            "fork",
            from,
            &e.id.name,
            "--scope",
            &e.id.scope,
            "--refactor",
            "--skip-dependency-installation",
        ])?;
    }
    let remote = bit_core::remote::Remote::new();
    let bitmap = ws.bitmap()?;
    let bare = |s: &str| s.split('@').next().unwrap_or(s).to_string();
    for e in entries {
        let Some(b) = bitmap.entries.iter().find(|b| b.id() == e.id) else {
            continue;
        };
        let env = b
            .config()
            .and_then(|c| c.get("teambit.envs/envs"))
            .and_then(|v| v["env"].as_str())
            .map(bare);
        let Some(env) = env else { continue };
        if let Some(target) = entries
            .iter()
            .find(|o| o.fork_from.as_deref().map(bare).as_deref() == Some(env.as_str()))
        {
            bit_core::env_cmd::set(ws, &remote, &e.id.to_string(), &target.id.to_string())?;
        }
    }
    let mut bitmap = ws.bitmap()?;
    for e in entries {
        let Some(idx) = bitmap.entries.iter().position(|b| b.id() == e.id) else {
            bail!("unable to find {} in the bitmap", e.id)
        };
        if let Some(files) = e.files.as_ref().filter(|f| !f.is_empty()) {
            update_files(&ws.root.join(bitmap.entries[idx].root_dir()), files, &e.id)?;
        }
        update_config(&mut bitmap.entries[idx], e.aspects.as_ref());
    }
    ws.write_bitmap(&bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn bits_arguments_are_told_from_gits() {
        assert!(is_bit_apply(&args(&[
            "--file",
            "/tmp/.x",
            "--json",
            "-x",
            "--restart-vscode-servers"
        ])));
        assert!(is_bit_apply(&args(&["--file=/tmp/x"])));
        assert!(is_bit_apply(&args(&["[{\"componentId\":\"a/b\"}]"])));
        assert!(is_bit_apply(&args(&["-f", "data.json", "--snap"])));
        // its help alone: Bit's
        assert!(is_bit_apply(&args(&["--help"])));
        assert!(is_bit_apply(&args(&["-h"])));
        // git's
        assert!(!is_bit_apply(&args(&["fix.patch"])));
        assert!(!is_bit_apply(&args(&[
            "--check",
            "--index",
            "-p1",
            "fix.patch"
        ])));
        assert!(!is_bit_apply(&args(&["-3", "--reject", "a.diff"])));
        assert!(!is_bit_apply(&args(&[])));
        assert!(!is_bit_apply(&args(&["--help", "fix.patch"])));
    }

    #[test]
    fn file_paths_stay_inside_the_component() {
        assert_eq!(safe_relative("src/index.ts").unwrap(), "src/index.ts");
        assert_eq!(safe_relative("./index.ts").unwrap(), "index.ts");
        assert!(safe_relative("../other/index.ts").is_err());
        assert!(safe_relative("/etc/passwd").is_err());
        assert!(safe_relative("a/../../b").is_err());
    }

    #[test]
    fn a_new_env_replaces_the_current_one_in_the_config() {
        let mut e = bit_core::workspace::BitMapEntry {
            key: "ui/button".into(),
            value: json!({ "config": { "teambit.envs/envs": { "env": "acme.envs/old" }, "acme.envs/old@1.0.0": {}, "acme.x/keep": { "a": 1 } } }),
        };
        let aspects: Map<String, Value> = serde_json::from_value(
            json!({ "teambit.envs/envs": { "env": "acme.envs/new" }, "acme.envs/new": {} }),
        )
        .unwrap();
        update_config(&mut e, Some(&aspects));
        assert_eq!(
            e.value["config"],
            json!({ "teambit.envs/envs": { "env": "acme.envs/new" }, "acme.envs/new": {}, "acme.x/keep": { "a": 1 } })
        );
        // no config yet: the aspects are it
        let mut fresh = bit_core::workspace::BitMapEntry {
            key: "a".into(),
            value: json!({}),
        };
        update_config(&mut fresh, Some(&aspects));
        assert_eq!(fresh.value["config"], Value::Object(aspects));
    }
}
