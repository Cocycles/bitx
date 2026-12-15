//! `bit doctor` (legacy scopes/harmony/doctor): diagnoses of the workspace and its scope, each an `ExamineResult`
//! (`{ diagnosisMetaData, bareResult: { valid, data }, formattedSymptoms, formattedManualTreat }`), optionally saved
//! with the environment's metadata into a tar file, or into an archive of the whole workspace.
//!
//! The diagnoses that apply to bitx, with legacy's names and messages: the workspace config's syntax, the git
//! executable, orphan symlink objects, broken environment symlinks and missing head objects. Legacy's npm/yarn
//! executable checks are left out (bitx installs without them; their versions are still reported in the metadata),
//! and so is "validate bit version" (it asks bvm's remote list, over the network).

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::models::{ComponentId, ModelComponent};
use crate::repo::Repository;
use crate::workspace::Workspace;

/// A diagnosis' identity (legacy `Diagnosis.getMeta()`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Diagnosis {
    pub name: &'static str,
    pub description: &'static str,
    pub category: &'static str,
}

pub const WORKSPACE_CONFIG: Diagnosis = Diagnosis {
    name: "validate workspace's bit config",
    description: "validate workspace configuration object",
    category: "configuration",
};
pub const GIT_EXEC: Diagnosis = Diagnosis {
    name: "validate git exec",
    description: "validate that git executable found",
    category: "vendors",
};
pub const ORPHAN_REFS: Diagnosis = Diagnosis {
    name: "check orphan refs",
    description: "checks for empty internal refs in local workspace",
    category: "internal store",
};
pub const ENV_SYMLINKS: Diagnosis = Diagnosis {
    name: "check environment symlinks",
    description: "validate generated symlinks for workspace environments",
    category: "local environments",
};
pub const SCOPE_OBJECTS: Diagnosis = Diagnosis {
    name: "validate scope objects",
    description: "check if all components have their head version objects",
    category: "scope integrity",
};
/// bitx's own: the npm registry, credentials and network settings installs use, and where each came from
pub const NPM_REGISTRY: Diagnosis = Diagnosis {
    name: "check npm registry config",
    description: "show the npm registry and network settings installs use, and where each is set",
    category: "network",
};

/// Every diagnosis, in legacy's registration order.
pub const DIAGNOSES: &[Diagnosis] = &[
    WORKSPACE_CONFIG,
    GIT_EXEC,
    ORPHAN_REFS,
    ENV_SYMLINKS,
    SCOPE_OBJECTS,
    NPM_REGISTRY,
];

pub struct ExamineResult {
    pub diagnosis: Diagnosis,
    pub valid: bool,
    pub data: Option<Value>,
    pub symptoms: String,
    pub treat: String,
}

impl ExamineResult {
    fn passed(diagnosis: Diagnosis, data: Option<Value>) -> Self {
        ExamineResult {
            diagnosis,
            valid: true,
            data,
            symptoms: String::new(),
            treat: String::new(),
        }
    }

    fn failed(diagnosis: Diagnosis, data: Value, symptoms: String, treat: String) -> Self {
        ExamineResult {
            diagnosis,
            valid: false,
            data: Some(data),
            symptoms,
            treat,
        }
    }

    pub fn to_json(&self) -> Value {
        let mut bare = json!({ "valid": self.valid });
        if let Some(d) = &self.data {
            bare["data"] = d.clone();
        }
        json!({
            "diagnosisMetaData": { "name": self.diagnosis.name, "description": self.diagnosis.description, "category": self.diagnosis.category },
            "bareResult": bare,
            "formattedSymptoms": self.symptoms,
            "formattedManualTreat": self.treat,
        })
    }
}

/// What the diagnoses look at: the workspace (when there is one) and the scope (the workspace's, a bare scope in the
/// current directory, or a file:// remote's directory).
pub struct Target {
    pub workspace: Option<Workspace>,
    pub scope: Option<PathBuf>,
}

impl Target {
    /// The workspace around `cwd`, else a bare scope at `cwd`.
    pub fn local(cwd: &Path) -> Self {
        match Workspace::find(cwd) {
            Ok(ws) => {
                let scope = Some(ws.scope_path.clone());
                Target {
                    workspace: Some(ws),
                    scope,
                }
            }
            Err(_) => Target {
                workspace: None,
                scope: (cwd.join("scope.json").is_file() && cwd.join("objects").is_dir())
                    .then(|| cwd.to_path_buf()),
            },
        }
    }

    /// A scope directory alone (a file:// remote).
    pub fn scope_dir(dir: PathBuf) -> Self {
        Target {
            workspace: None,
            scope: Some(dir),
        }
    }
}

pub fn find(name: &str) -> Result<Diagnosis> {
    DIAGNOSES
        .iter()
        .copied()
        .find(|d| d.name == name)
        .ok_or_else(|| anyhow!("diagnosis {name} not found"))
}

fn workspace<'a>(t: &'a Target) -> Result<&'a Workspace> {
    t.workspace.as_ref().ok_or_else(|| {
        anyhow!("workspace not found. to initiate a new workspace, please use `bit init`")
    })
}

/// Run one diagnosis.
pub fn examine(d: Diagnosis, t: &Target) -> Result<ExamineResult> {
    match d.name {
        n if n == WORKSPACE_CONFIG.name => workspace_config(t),
        n if n == GIT_EXEC.name => Ok(git_exec()),
        n if n == ORPHAN_REFS.name => orphan_refs(t),
        n if n == ENV_SYMLINKS.name => env_symlinks(t),
        n if n == NPM_REGISTRY.name => Ok(npm_registry(t)),
        _ => scope_objects(t),
    }
}

/// The registry and network settings an install in the workspace (else the current directory) uses, each with its
/// source; fails when a registry or credential setting names a `${VAR}` that isn't set, or a CA file can't be read.
/// Credentials are never shown, only where they're set.
fn npm_registry(t: &Target) -> ExamineResult {
    let root = t
        .workspace
        .as_ref()
        .map(|w| w.root.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    // (with the bit.cloud token an install sends: Bit's default registry gets it)
    let regs = crate::install::registry::Registries::load(
        &root,
        crate::remote::GlobalConfig::load().token(),
    );
    let (default, source) = regs.default_registry();
    let redact = crate::install::npm_config::redact;
    let mut lines = vec![format!("registry {}/ (from {source})", redact(default))];
    let auth_line = |url: &str, reg: &str| match regs
        .auth_header(&format!("{}/", url.trim_end_matches('/')), reg)
    {
        Some(h) => format!("  sends {} credentials", h.split(' ').next().unwrap_or("")),
        None => "  sends no credentials".to_string(),
    };
    lines.push(auth_line(default, default));
    for scope in regs.scopes() {
        if let Some((r, s)) = regs.scoped_registry(&scope) {
            lines.push(format!("{scope}:registry {}/ (from {s})", redact(r)));
            lines.push(auth_line(r, r));
        }
    }
    lines.extend(regs.network().describe());
    let scope_net = crate::net::current();
    lines.extend(scope_net.settings.describe());
    let read: Vec<String> = regs
        .npm_config()
        .files
        .iter()
        .filter(|(_, exists)| *exists)
        .map(|(f, _)| f.clone())
        .collect();
    let mut problems: Vec<String> = regs
        .npm_config()
        .unresolved_auth()
        .into_iter()
        .map(|(src, key, vars)| {
            format!(
                "{key} in {src} uses {}, which isn't set",
                vars.iter()
                    .map(|v| format!("${{{v}}}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect();
    problems.extend(regs.network().warnings.iter().cloned());
    problems.extend(
        scope_net
            .settings
            .warnings
            .iter()
            .map(|w| format!("scope requests: {w}")),
    );
    let data = json!({ "registry": format!("{}/", redact(default)), "source": source, "bitDefault": regs.bit_is_default(), "settings": lines, "configFiles": read });
    if problems.is_empty() {
        return ExamineResult::passed(NPM_REGISTRY, Some(data));
    }
    ExamineResult::failed(NPM_REGISTRY, data, problems.join("\n"), "set the environment variables the npm config names (or fix the paths), as npm needs them too".into())
}

/// workspace.jsonc must parse.
fn workspace_config(t: &Target) -> Result<ExamineResult> {
    let ws = workspace(t)?;
    let path = ws.root.join("workspace.jsonc");
    let ok = match std::fs::read_to_string(&path) {
        Ok(src) => crate::workspace::jsonc::parse(&src).is_ok(),
        Err(_) => true,
    };
    if ok {
        return Ok(ExamineResult::passed(WORKSPACE_CONFIG, None));
    }
    let p = path.display().to_string();
    Ok(ExamineResult::failed(
        WORKSPACE_CONFIG,
        json!({ "bitJsonPath": p }),
        format!("invalid workspace.jsonc: {p} is not a valid JSON file."),
        "manually fix the workspace.jsonc or consider running bit init --reset to recreate the file".into(),
    ))
}

/// The git executable (`git_path` config, else `git`) must run.
fn git_exec() -> ExamineResult {
    let path = crate::remote::GlobalConfig::load()
        .get("git_path")
        .unwrap_or_else(|| "git".into());
    let runs = std::process::Command::new(&path)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if runs {
        return ExamineResult::passed(GIT_EXEC, None);
    }
    ExamineResult::failed(
        GIT_EXEC,
        json!({ "gitExecutablePath": path }),
        format!("git executable not found (path '{path}')"),
        "please ensure that git is installed and/or git_path is configured correctly - 'bit config set git_path <GIT_PATH>'".into(),
    )
}

/// Symlink objects (a component's id under another scope) must point at a component the scope has.
fn orphan_refs(t: &Target) -> Result<ExamineResult> {
    let ws = workspace(t)?;
    let repo = Repository::open(&ws.scope_path)?;
    let (mut orphans, mut to_delete): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    for item in repo
        .read_index()?
        .components
        .iter()
        .filter(|c| c.is_symlink)
    {
        let Some((_, v)) = repo.load_json(&item.hash)? else {
            continue;
        };
        let real = ComponentId::new(
            v["realScope"].as_str().unwrap_or_default(),
            v["name"].as_str().unwrap_or(&item.name),
        );
        if ModelComponent::load(&repo, &real)?.is_none() {
            orphans.push(real.to_string());
            to_delete.push(repo.object_path(&item.hash).display().to_string());
        }
    }
    if orphans.is_empty() {
        return Ok(ExamineResult::passed(
            ORPHAN_REFS,
            Some(json!({ "orphanSymlinks": [], "objectsToDelete": [] })),
        ));
    }
    Ok(ExamineResult::failed(
        ORPHAN_REFS,
        json!({ "orphanSymlinks": orphans, "objectsToDelete": to_delete }),
        format!(
            "the following refs points to non-existing components \"{}\"",
            orphans.join(",")
        ),
        format!(
            "please delete the following paths:\n{}",
            to_delete.join("\n")
        ),
    ))
}

/// Symlinks under the scope's environments directory (`<scope>/components/**/node_modules/@bit/**`) must resolve.
fn env_symlinks(t: &Target) -> Result<ExamineResult> {
    let ws = workspace(t)?;
    let root = ws.scope_path.join("components");
    let mut broken: Vec<Value> = Vec::new();
    let mut to_delete: Vec<String> = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                let under_bit = p
                    .strip_prefix(&root)
                    .ok()
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .is_some_and(|r| r.contains("node_modules/@bit/"));
                if under_bit && !p.exists() {
                    let link = std::fs::read_link(&p)
                        .map(|l| l.display().to_string())
                        .unwrap_or_default();
                    let s = p.display().to_string();
                    let env_dir = s
                        .split(&format!(
                            "{}node_modules{}@bit",
                            std::path::MAIN_SEPARATOR,
                            std::path::MAIN_SEPARATOR
                        ))
                        .next()
                        .unwrap_or(&s)
                        .to_string();
                    if !to_delete.contains(&env_dir) {
                        to_delete.push(env_dir.clone());
                    }
                    broken.push(
                        json!({ "symlinkPath": s, "brokenPath": link, "pathToDelete": env_dir }),
                    );
                }
            } else if meta.is_dir() {
                stack.push(p);
            }
        }
    }
    if broken.is_empty() {
        return Ok(ExamineResult::passed(
            ENV_SYMLINKS,
            Some(json!({ "brokenSymlinks": [] })),
        ));
    }
    let lines: Vec<String> = broken
        .iter()
        .map(|b| {
            format!(
                "symlink path: \"{}\", broken link: \"{}\"",
                b["symlinkPath"].as_str().unwrap_or_default(),
                b["brokenPath"].as_str().unwrap_or_default()
            )
        })
        .collect();
    Ok(ExamineResult::failed(
        ENV_SYMLINKS,
        json!({ "brokenSymlinks": broken }),
        format!(
            "the following symlinks points to non-existing paths\n{}",
            lines.join("\n")
        ),
        format!(
            "please delete the following paths:\n{}",
            to_delete.join("\n")
        ),
    ))
}

/// The Version objects the scope must have (legacy `ValidateScopeObjects`): the head of every component the scope
/// owns (`scope.list(true)`: its id's scope is the scope's own name). In a workspace that name is the local scope's
/// (`<workspace>-local-<hash>`), which no exported component carries, so these are added: every version made here and
/// not exported yet (`state.versions[v].local` - nowhere else to fetch it from), and each workspace component's
/// .bitmap version. A dependency's Component object without its Version objects is normal: the local scope keeps an
/// external component's object to know its head, and fetches Versions only when it needs them. No scope: nothing to
/// check.
fn scope_objects(t: &Target) -> Result<ExamineResult> {
    let Some(scope) = &t.scope else {
        return Ok(ExamineResult::passed(SCOPE_OBJECTS, None));
    };
    let repo = Repository::open(scope)?;
    let scope_name = crate::repo::read_json_opt(&scope.join("scope.json"))?
        .and_then(|v| v["name"].as_str().map(String::from))
        .unwrap_or_default();
    let mut missing: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut flag = |id: &ComponentId, version: &str, missing: &mut Vec<Value>| {
        if seen.insert((id.to_string(), version.to_string())) {
            missing.push(json!({ "id": id.to_string(), "head": version }));
        }
    };
    let items = repo.read_index()?.components;
    let mut checked = std::collections::HashSet::new();
    for item in items.iter().filter(|c| !c.is_symlink) {
        let id = ComponentId::new(item.scope.clone().unwrap_or_default(), item.name.clone());
        let Some(m) = ModelComponent::load(&repo, &id).ok().flatten() else {
            continue;
        };
        let id = m.id();
        let owned = id.scope == scope_name;
        let local_versions: Vec<String> = m.value["state"]["versions"]
            .as_object()
            .map(|vs| {
                vs.iter()
                    .filter(|(_, s)| s["local"] == true)
                    .map(|(v, _)| v.clone())
                    .collect()
            })
            .unwrap_or_default();
        if !owned && local_versions.is_empty() {
            continue;
        }
        checked.insert(id.to_string());
        if owned {
            if let Some(head) = m.head().filter(|h| !repo.has(h)) {
                flag(&id, &head, &mut missing);
            }
        }
        for v in &local_versions {
            match m.resolve(v) {
                Some(hash) if repo.has(&hash) => {}
                Some(hash) => flag(&id, &hash, &mut missing),
                None => flag(&id, v, &mut missing),
            }
        }
    }
    if let Some(ws) = &t.workspace {
        let bitmap = ws.bitmap()?;
        for e in bitmap
            .available_on_lane()
            .filter(|e| !e.is_new() && !e.is_soft_removed())
        {
            let id = e.id();
            let version = e.version();
            checked.insert(id.to_string());
            let hash = ModelComponent::load(&repo, &id)
                .ok()
                .flatten()
                .and_then(|m| m.resolve(version));
            match hash {
                Some(h) if repo.has(&h) => {}
                Some(h) => flag(&id, &h, &mut missing),
                None => flag(&id, version, &mut missing),
            }
        }
    }
    let data = json!({ "componentsWithMissingHeads": missing, "totalComponents": checked.len() });
    if missing.is_empty() {
        return Ok(ExamineResult::passed(SCOPE_OBJECTS, Some(data)));
    }
    let lines: Vec<String> = missing
        .iter()
        .map(|c| {
            format!(
                "  {} (head: {})",
                c["id"].as_str().unwrap_or_default(),
                c["head"].as_str().unwrap_or_default()
            )
        })
        .collect();
    Ok(ExamineResult::failed(
        SCOPE_OBJECTS,
        data,
        format!("the following components have missing head version objects:\n{}", lines.join("\n")),
        "The missing objects need to be restored from backups or re-exported from workspaces that have these components.".into(),
    ))
}

/// The environment the diagnoses ran in (legacy `DoctorMetaData`).
pub fn meta_data(timestamp: u128) -> Value {
    let node = crate::env_host::node_binary()
        .and_then(|n| std::process::Command::new(n).arg("--version").output().ok())
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let cfg = crate::remote::GlobalConfig::load();
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    };
    json!({
        "nodeVersion": node,
        "runningTimestamp": timestamp,
        "platform": platform,
        "bitVersion": crate::remote::CLIENT_VERSION,
        "npmVersion": tool_version("npm", "--version"),
        "yarnVersion": tool_version("yarn", "-v"),
        "userDetails": format!("{}<{}>", cfg.get("user.name").unwrap_or_default(), cfg.get("user.email").unwrap_or_default()),
    })
}

/// `<tool> <flag>`'s output (legacy `getNpmVersion`/`getYarnVersion`), `None` when it isn't on PATH or fails.
fn tool_version(tool: &str, flag: &str) -> Option<String> {
    let bin = crate::platform::which(tool)?;
    let out = std::process::Command::new(bin)
        .arg(flag)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|v| !v.is_empty())
}

/// Where `--save`/`--archive` writes (legacy `_calculateFinalFileName`): `.` is `doctor-results-<timestamp>.tar`,
/// a `.tar`/`.tar.gz` path as is, else the last segment's extension replaced by `.tar`.
pub fn final_file_name(file: &str, timestamp: u128) -> String {
    if file == "." {
        return format!("doctor-results-{timestamp}.tar");
    }
    if file.ends_with(".tar") || file.ends_with(".tar.gz") {
        return file.to_string();
    }
    let p = Path::new(file);
    let base = p
        .file_name()
        .map(|b| b.to_string_lossy().into_owned())
        .unwrap_or_default();
    // the directory as the user wrote it, its separators kept (`a/b/x` → `a/b/x.tar` on Windows too)
    let dir_as_given = file.strip_suffix(base.as_str()).map(str::to_string);
    let stem = match base.rfind('.') {
        Some(i) if i > 0 => base[..i].to_string(),
        _ => base,
    };
    match p
        .parent()
        .filter(|d| !d.as_os_str().is_empty() && *d != Path::new("."))
    {
        Some(_) if dir_as_given.is_some() => {
            format!("{}{stem}.tar", dir_as_given.unwrap_or_default())
        }
        Some(dir) => dir.join(format!("{stem}.tar")).display().to_string(),
        None => format!("{stem}.tar"),
    }
}

pub struct ArchiveOptions {
    pub workspace: bool,
    pub include_node_modules: bool,
    pub include_public: bool,
    pub exclude_local_scope: bool,
}

/// legacy's archive filter, on a path relative to the workspace root ('/'-separated).
fn archive_ignores(rel: &str, o: &ArchiveOptions) -> bool {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    if base == ".DS_Store" || is_doctor_results(base) {
        return true;
    }
    if !o.include_node_modules
        && (rel.starts_with("node_modules/") || rel.contains("/node_modules/"))
    {
        return true;
    }
    if !o.include_public && (rel.starts_with("public/") || rel.contains("/public/")) {
        return true;
    }
    let is_git = rel.starts_with(".git/");
    let is_local_scope = rel.starts_with(".bit/") || rel.starts_with(".git/bit/");
    if o.exclude_local_scope
        && is_local_scope
        && ["objects", "cache", "tmp"]
            .iter()
            .any(|d| rel.contains(&format!("/{d}/")))
    {
        return true;
    }
    is_git && !is_local_scope
}

/// `doctor-results-<digits>.tar[.gz]`
fn is_doctor_results(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("doctor-results-") else {
        return false;
    };
    let digits = rest
        .strip_suffix(".tar.gz")
        .or_else(|| rest.strip_suffix(".tar"))
        .unwrap_or("");
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Write the results tar (legacy `_generateExamineResultsTarFile`): with `workspace`, the workspace's files first
/// (filtered), then `env-meta.json`, `doc-results.json`, the debug log, `.bitmap` (when not archiving the workspace)
/// and the workspace config.
pub fn save(
    file: &str,
    results: &[ExamineResult],
    meta: &Value,
    ws: Option<&Workspace>,
    o: &ArchiveOptions,
) -> Result<()> {
    let out = std::fs::File::create(file).map_err(|e| anyhow!("writing {file}: {e}"))?;
    let mut tar = tar::Builder::new(out);
    tar.follow_symlinks(false);
    let add = |tar: &mut tar::Builder<std::fs::File>, name: &str, data: &[u8]| -> Result<()> {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_mtime(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        );
        h.set_cksum();
        tar.append_data(&mut h, name, data)?;
        Ok(())
    };
    if o.workspace {
        let root = ws
            .map(|w| w.root.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let target = crate::platform::canonicalize(file).ok();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for p in entries {
                let Ok(rel) = p.strip_prefix(&root) else {
                    continue;
                };
                let rel = rel.to_string_lossy().replace('\\', "/");
                if archive_ignores(&rel, o)
                    || (target.is_some() && crate::platform::canonicalize(&p).ok() == target)
                {
                    continue;
                }
                let Ok(meta) = std::fs::symlink_metadata(&p) else {
                    continue;
                };
                if meta.is_dir() {
                    // a directory is filtered by its contents' paths: "node_modules/" etc. need the trailing slash
                    if !archive_ignores(&format!("{rel}/"), o) {
                        stack.push(p);
                    }
                } else {
                    tar.append_path_with_name(&p, &rel)?;
                }
            }
        }
    }
    add(
        &mut tar,
        "env-meta.json",
        serde_json::to_string_pretty(meta)?.as_bytes(),
    )?;
    let docs: Vec<Value> = results.iter().map(ExamineResult::to_json).collect();
    add(
        &mut tar,
        "doc-results.json",
        serde_json::to_string_pretty(&docs)?.as_bytes(),
    )?;
    // bitx's own log (what each command did, its errors and panics), and the legacy CLI's when there is one
    let logs = [
        (
            "bitx.log",
            crate::platform::bitx_dir().join("logs").join("bitx.log"),
        ),
        (
            "debug.log",
            crate::remote::GlobalConfig::legacy_dir()
                .join("logs")
                .join("debug.log"),
        ),
    ];
    for (name, path) in logs {
        // (a regular file only: reading a FIFO there would hang)
        if let Some(log) = path.is_file().then(|| std::fs::read(&path).ok()).flatten() {
            add(
                &mut tar,
                name,
                crate::ripple::strip_ansi(&String::from_utf8_lossy(&log)).as_bytes(),
            )?;
        }
    }
    if let Some(ws) = ws {
        if !o.workspace {
            if let Ok(b) = std::fs::read(ws.root.join(".bitmap")) {
                add(&mut tar, ".bitmap", &b)?;
            }
        }
        if let Ok(Some(config)) = ws.config() {
            add(
                &mut tar,
                "config.json",
                serde_json::to_string_pretty(&config)?.as_bytes(),
            )?;
        }
    }
    tar.finish()?;
    Ok(())
}

/// The options that only apply to `--archive`.
pub fn validate_options(
    archive: bool,
    include_node_modules: bool,
    exclude_local_scope: bool,
    remote: bool,
    include_public: bool,
) -> Result<()> {
    if remote {
        let flags: Vec<&str> = [
            (archive, "--archive"),
            (include_node_modules, "--include-node-modules"),
            (include_public, "--include-public"),
            (exclude_local_scope, "--exclude-local-scope"),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, f)| *f)
        .collect();
        if !flags.is_empty() {
            bail!("The following flags cannot be used with --remote: {}. Archive-related options are only applicable when running doctor locally.", flags.join(", "));
        }
    }
    if (include_node_modules || exclude_local_scope) && !archive {
        bail!("to use --include-node-modules or --exclude-local-scope please specify --archive");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_file_names_follow_legacy() {
        assert_eq!(final_file_name(".", 5), "doctor-results-5.tar");
        assert_eq!(final_file_name("doc-file", 5), "doc-file.tar");
        assert_eq!(final_file_name("doc.txt", 5), "doc.tar");
        assert_eq!(final_file_name("a.tar.gz", 5), "a.tar.gz");
        assert_eq!(
            final_file_name("/tmp/my.dir/report", 5),
            "/tmp/my.dir/report.tar"
        );
    }

    #[test]
    fn the_archive_filter_follows_legacy() {
        let o = ArchiveOptions {
            workspace: true,
            include_node_modules: false,
            include_public: false,
            exclude_local_scope: true,
        };
        assert!(archive_ignores(".bit/objects/ab/cd", &o));
        assert!(archive_ignores(".bit/cache/x", &o));
        assert!(!archive_ignores(".bit/scope.json", &o));
        assert!(archive_ignores("node_modules/x/index.js", &o));
        assert!(archive_ignores("a/node_modules/x", &o));
        assert!(archive_ignores(".git/HEAD", &o));
        assert!(!archive_ignores(".git/bit/scope.json", &o));
        assert!(archive_ignores("doctor-results-1000.tar", &o));
        assert!(!archive_ignores("doctor-results-x.tar", &o));
        assert!(!archive_ignores("comp1/index.js", &o));
    }
}
