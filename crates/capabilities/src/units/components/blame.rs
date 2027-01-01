//! A workspace file's history and blame: `units.blame`, and the file history the IDE server's `logFile` and
//! `bitx log-file` read. Reads: no write lock (like `log`, history and file objects the local scope lacks are fetched
//! into it first).

use super::{log_data, log_entries, Units};
use anyhow::Result;
use bit_core::models::Version;
use bit_core::repo::Repository;
use bit_core::workspace::{BitMap, Workspace};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BlameInput {
    /// a file of a workspace unit: absolute, or relative to the workspace's root
    pub file: String,
}

/// Each line of the file's last version, with the version that last changed it (legacy's blame, as the IDE gets it):
/// lineNumber, lineContent, username, email, date, message, hash, tag (a tagged version) and previousLineContent
/// (the line it replaced). Empty for a file no version has.
#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
pub struct Blame(#[schemars(with = "Vec<Value>")] pub Vec<Value>);

/// One version that changed a file: the file's hash in it and in its parent, and the entry legacy's file history
/// gives the IDE (hash, username, email, date, message, tag, fileHash, parentFileHash, parentHashes).
pub struct FileLog {
    pub file_hash: String,
    pub parent_file_hash: Option<String>,
    pub json: Value,
}

impl Units {
    pub fn blame(&self, input: BlameInput, _: &harmony::Progress) -> Result<Blame> {
        self.blame_at(&self.ws().root, &input.file)
    }

    /// [`Units::blame`] with a relative `file` from `base` (the CLI's and the IDE server's: their working directory).
    pub fn blame_at(&self, base: &Path, file: &str) -> Result<Blame> {
        blame(self.ws(), base, file).map(Blame)
    }
}

/// The component and the component-relative path of a workspace file (relative paths from `base`).
fn file_in_component(ws: &Workspace, bitmap: &BitMap, base: &Path, file: &str) -> Option<(String, String)> {
    let abs = if Path::new(file).is_absolute() { PathBuf::from(file) } else { base.join(file) };
    // the IDE's path may go through a symlink the workspace root doesn't (macOS's /var → /private/var); a deleted
    // file: its directory's real path
    let real = abs.canonicalize().ok().or_else(|| Some(abs.parent()?.canonicalize().ok()?.join(abs.file_name()?)));
    let rel = abs.strip_prefix(&ws.root).ok().or_else(|| real.as_deref()?.strip_prefix(&ws.root).ok())?.to_string_lossy().replace('\\', "/");
    let e = bitmap
        .entries
        .iter()
        .filter(|e| matches!(e.root_dir(), "" | ".") || rel.starts_with(&format!("{}/", e.root_dir())))
        .max_by_key(|e| if matches!(e.root_dir(), "" | ".") { 0 } else { e.root_dir().len() })?;
    let in_comp = match e.root_dir() {
        "" | "." => rel.clone(),
        d => rel[d.len() + 1..].to_string(),
    };
    Some((e.id().to_string(), in_comp))
}

/// legacy's getFileHistoryHashes: the versions that changed the file (relative paths from `base`), oldest first,
/// with the file's hash and its hash in the parent.
pub fn file_history(ws: &Workspace, base: &Path, file: &str) -> Result<Vec<FileLog>> {
    let bitmap = ws.bitmap()?;
    let Some((id, rel)) = file_in_component(ws, &bitmap, base, file) else { return Ok(vec![]) };
    let Some(d) = log_data(ws, &id)? else { return Ok(vec![]) };
    let logs = log_entries(ws, &id, &d, None);
    let by_hash: HashMap<&str, &Version> = d.versions.iter().map(|v| (v.hash.as_str(), v)).collect();
    let file_hash_in = |hash: &str| -> Option<String> {
        let files = match by_hash.get(hash) {
            Some(v) => v.files(),
            None => Version::load(&d.repo, hash).ok().flatten()?.files(),
        };
        files.into_iter().find(|f| f.relative_path == rel).map(|f| f.hash)
    };
    let mut out = Vec::new();
    for log in logs {
        let hash = log["hash"].as_str().unwrap_or_default().to_string();
        let Some(file_hash) = file_hash_in(&hash) else { continue };
        let parents: Vec<String> = log["parents"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect();
        let from_parents: Vec<Option<String>> = parents.iter().map(|p| file_hash_in(p)).collect();
        let parent_file_hash = match from_parents.len() {
            0 => None,
            1 => from_parents[0].clone(),
            // a merge snap one of whose parents has the file as it is didn't change it
            _ if from_parents.iter().any(|h| h.as_deref() == Some(file_hash.as_str())) => Some(file_hash.clone()),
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
        out.push(FileLog { file_hash, parent_file_hash, json });
    }
    // a lean import brings older versions' files later: what the history points to is fetched now, as legacy
    // imports a missing version with its files (the IDE opens these by hash with catObject; blame reads them)
    let mut missing: Vec<String> = out.iter().flat_map(|l| std::iter::once(&l.file_hash).chain(l.parent_file_hash.as_ref())).filter(|h| !d.repo.has(h)).cloned().collect();
    missing.sort();
    missing.dedup();
    if let (false, Some((scope, _))) = (missing.is_empty(), id.split_once('/')) {
        if let Err(e) = bit_core::import::fetch_objects_into(&d.repo, &bit_core::remote::Remote::new(), scope, None, &missing) {
            eprintln!("unable to fetch the file history's objects from {scope}: {e:#}");
        }
    }
    Ok(out)
}

fn source(repo: &Repository, hash: &str) -> String {
    repo.load(hash).ok().flatten().map(|o| String::from_utf8_lossy(&o.body).to_string()).unwrap_or_default()
}

/// legacy's blame: each line of the file's last version (relative paths from `base`), with the version that last
/// changed it (newest first, diffing each version against its parent; what no version changed is the oldest one's).
pub fn blame(ws: &Workspace, base: &Path, file: &str) -> Result<Vec<Value>> {
    let mut logs = file_history(ws, base, file)?;
    if logs.is_empty() {
        return Ok(Vec::new());
    }
    logs.reverse();
    let repo = Repository::open(&ws.scope_path)?;
    let lines: Vec<String> = source(&repo, &logs[0].file_hash).split('\n').map(String::from).collect();
    let mut blamed: Vec<Option<usize>> = vec![None; lines.len()];
    let mut previous: Vec<Option<String>> = vec![None; lines.len()];
    for (i, log) in logs.iter().enumerate() {
        if blamed.iter().all(Option::is_some) {
            break;
        }
        let Some(parent) = &log.parent_file_hash else { continue };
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
    Ok(lines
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
        .collect())
}
