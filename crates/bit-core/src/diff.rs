//! `bitx diff [pattern] [version] [to-version]` (legacy `bit diff`, component-compare): what changed in
//! components - files, dependencies, env, aspect configuration.
//!
//! No versions: the workspace against the version it's at (.bitmap). One version: the workspace against
//! that version. Two: those two versions. `parent`: a version (or the current one) against its parent,
//! what that version changed. Without a pattern, every changed workspace component.

use crate::program::BIT;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use crate::fs_version::WorkspaceContext;
use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::files::WorkspaceIgnore;
use crate::workspace::Workspace;

#[derive(Default)]
pub struct DiffOptions {
    pub patterns: Vec<String>,
    pub version: Option<String>,
    pub to_version: Option<String>,
    pub parent: bool,
    /// only these component-relative paths
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
}

pub struct Hunk {
    pub old_start: usize,
    pub old_len: usize,
    pub new_start: usize,
    pub new_len: usize,
    /// the enclosing function/class line, like git's @@ context
    pub context: Option<String>,
    /// (' ' | '-' | '+', line without its newline)
    pub lines: Vec<(char, String)>,
}

pub struct FileDiff {
    pub path: String,
    pub status: FileStatus,
    pub binary: bool,
    pub added: usize,
    pub removed: usize,
    pub hunks: Vec<Hunk>,
}

/// A dependency that changed: (name, before, after); None: not there.
pub type DepChange = (String, Option<String>, Option<String>);

pub struct ComponentDiff {
    pub id: ComponentId,
    /// what's compared: (left, right) labels - a version, or "workspace"
    pub from: String,
    pub to: String,
    pub files: Vec<FileDiff>,
    /// field ("packages", "dev packages", "peer packages", "components", "dev components") → changes
    pub deps: Vec<(&'static str, Vec<DepChange>)>,
    pub env: Option<(Option<String>, Option<String>)>,
    pub main_file: Option<(String, String)>,
    /// each side's file paths (legacy's "Files" field lists both when files were added or removed)
    pub file_lists: (Vec<String>, Vec<String>),
    /// aspect → (config before, after); Null: not configured
    pub configs: Vec<(String, Value, Value)>,
    /// each side's configured aspects (with a non-empty config), sorted - legacy's "Extensions" field
    pub extension_lists: (Vec<String>, Vec<String>),
}

impl ComponentDiff {
    pub fn has_diff(&self) -> bool {
        !self.files.is_empty()
            || !self.deps.is_empty()
            || self.env.is_some()
            || self.main_file.is_some()
            || !self.configs.is_empty()
    }
    pub fn has_config_diff(&self) -> bool {
        !self.deps.is_empty()
            || self.env.is_some()
            || self.main_file.is_some()
            || !self.configs.is_empty()
    }
}

/// One side of a comparison: a Version's values and how to read its files.
struct Side {
    label: String,
    value: Value,
    /// relativePath → object hash (stored) or absolute path (workspace)
    files: BTreeMap<String, FileRef>,
}

enum FileRef {
    Stored(String),
    Disk(std::path::PathBuf),
}

pub fn diff(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    opts: &DiffOptions,
) -> Result<Vec<ComponentDiff>> {
    let bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    // which components: the pattern's, else every changed one
    let entries: Vec<&crate::workspace::BitMapEntry> = if opts.patterns.is_empty() {
        if opts.version.is_some() {
            bail!(
                "a version needs a component: {BIT} diff <component> {}",
                opts.version.as_deref().unwrap_or_default()
            );
        }
        let st = crate::status::status(ws)?;
        // with --parent, stored versions are compared: a deletion pending a snap is listed too (legacy's
        // listTagPendingIds)
        let changed: BTreeSet<ComponentId> = st
            .components
            .iter()
            .filter(|c| c.is_modified() || (opts.parent && c.pending_delete))
            .map(|c| c.id.clone())
            .collect();
        bitmap
            .entries
            .iter()
            .filter(|e| changed.contains(&e.id()))
            .collect()
    } else {
        let mut out: Vec<&crate::workspace::BitMapEntry> = Vec::new();
        for p in &opts.patterns {
            // legacy's pattern syntax (comma lists, `!` exclusions, state filters)
            let ids = crate::deprecation::matching(ws, &bitmap.entries, p)?;
            let found: Vec<&crate::workspace::BitMapEntry> = bitmap
                .entries
                .iter()
                .filter(|e| ids.contains(&e.id()))
                .collect();
            for e in found {
                if !out.iter().any(|o| o.id() == e.id()) {
                    out.push(e);
                }
            }
        }
        out
    };
    let mut entries = entries;
    entries.sort_by_key(|e| e.id().to_string());
    let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();

    let mut out = Vec::new();
    for entry in entries {
        let id = entry.id();
        let model = ModelComponent::load(&repo, &id)?;
        let stored_side = |version: &str| -> Result<Side> {
            let m = model.as_ref().ok_or_else(|| {
                anyhow!("{id} isn't in the local scope (new: nothing to compare with)")
            })?;
            let hash = m
                .resolve(version)
                .ok_or_else(|| anyhow!("{id} has no version {version}"))?;
            let v = load_or_fetch(&repo, remote, &id, &hash)?;
            Ok(Side {
                label: m.tag_of(&hash).unwrap_or(hash),
                files: v
                    .files()
                    .into_iter()
                    .map(|f| (f.relative_path, FileRef::Stored(f.hash)))
                    .collect(),
                value: v.value,
            })
        };
        let workspace_side = || -> Result<Side> {
            let b = crate::show::build_from_workspace(
                &ctx,
                &ignore,
                &root_dirs,
                entry,
                Some(&repo),
                model.as_ref(),
            )?;
            Ok(Side {
                label: "workspace".into(),
                files: b
                    .files
                    .iter()
                    .map(|f| (f.relative_path.clone(), FileRef::Disk(f.abs.clone())))
                    .collect(),
                value: b.value,
            })
        };
        let (left, right) = if opts.parent {
            if opts.to_version.is_some() {
                bail!("--parent compares one version with its parent: give one version, not two");
            }
            // a version (or the current one) against its parent - legacy: snaps with the same files are skipped up to
            // the first tag or the first snap that differs; none left: no parent (every file is added)
            let version = opts
                .version
                .clone()
                .unwrap_or_else(|| entry.version().to_string());
            let right = stored_side(&version)?;
            let m = model
                .as_ref()
                .ok_or_else(|| anyhow!("{id} isn't in the local scope"))?;
            let hash = m.resolve(&version).unwrap_or_default();
            let v = load_or_fetch(&repo, remote, &id, &hash)?;
            let files_of = |v: &Version| -> BTreeMap<String, String> {
                v.files()
                    .into_iter()
                    .map(|f| (f.relative_path, f.hash))
                    .collect()
            };
            let mine = files_of(&v);
            let mut cur = v;
            let mut parent: Option<String> = None;
            while let Some(p) = cur.value["parents"]
                .as_array()
                .and_then(|p| p.first())
                .and_then(|p| p.as_str())
                .map(String::from)
            {
                let pv = load_or_fetch(&repo, remote, &id, &p)?;
                if m.tag_of(&p).is_some() || files_of(&pv) != mine {
                    parent = Some(p);
                    break;
                }
                cur = pv;
            }
            let left = match parent {
                Some(p) => stored_side(&p)?,
                None => Side {
                    label: "no parent".into(),
                    value: Value::Null,
                    files: BTreeMap::new(),
                },
            };
            (left, right)
        } else {
            match (&opts.version, &opts.to_version) {
                (Some(a), Some(b)) => (stored_side(a)?, stored_side(b)?),
                (Some(a), None) => (stored_side(a)?, workspace_side()?),
                _ => {
                    if entry.is_new() || entry.version().is_empty() {
                        // never snapped: every file is new
                        let right = workspace_side()?;
                        (
                            Side {
                                label: "new".into(),
                                value: Value::Null,
                                files: BTreeMap::new(),
                            },
                            right,
                        )
                    } else {
                        (stored_side(entry.version())?, workspace_side()?)
                    }
                }
            }
        };
        out.push(compare(&repo, id, &left, &right, &opts.files)?);
    }
    Ok(out)
}

/// Two stored versions of a component (hashes), labeled (e.g. by lane): `bitx lane diff`'s per-component diff.
pub fn versions(
    repo: &Repository,
    remote: &crate::remote::Remote,
    id: &ComponentId,
    from: (&str, String),
    to: (&str, String),
) -> Result<ComponentDiff> {
    let side = |hash: &str, label: String| -> Result<Side> {
        let v = load_or_fetch(repo, remote, id, hash)?;
        Ok(Side {
            label,
            files: v
                .files()
                .into_iter()
                .map(|f| (f.relative_path, FileRef::Stored(f.hash)))
                .collect(),
            value: v.value,
        })
    };
    compare(
        repo,
        id.clone(),
        &side(from.0, from.1)?,
        &side(to.0, to.1)?,
        &[],
    )
}

/// A Version from the local scope, fetched from the component's scope (with its files) when it isn't.
fn load_or_fetch(
    repo: &Repository,
    remote: &crate::remote::Remote,
    id: &ComponentId,
    hash: &str,
) -> Result<Version> {
    crate::checkout::ensure_version(repo, remote, id, hash)
        .map_err(|e| e.context(format!("fetching {id}@{hash}")))?;
    Version::load(repo, hash)?.ok_or_else(|| anyhow!("{} didn't return {id}@{hash}", id.scope))
}

fn compare(
    repo: &Repository,
    id: ComponentId,
    left: &Side,
    right: &Side,
    only: &[String],
) -> Result<ComponentDiff> {
    let read = |r: &FileRef| -> Result<Vec<u8>> {
        Ok(match r {
            FileRef::Stored(h) => repo.load_required(h)?.body,
            FileRef::Disk(p) => crate::workspace::files::normalize_eol(std::fs::read(p)?),
        })
    };
    let wanted = |p: &str| {
        only.is_empty()
            || only.iter().any(|o| {
                o.trim_end_matches('/') == p
                    || p.starts_with(&format!("{}/", o.trim_end_matches('/')))
            })
    };
    let paths: BTreeSet<&String> = left
        .files
        .keys()
        .chain(right.files.keys())
        .filter(|p| wanted(p))
        .collect();
    let mut files = Vec::new();
    for p in paths {
        let (a, b) = (left.files.get(p), right.files.get(p));
        let (status, old, new) = match (a, b) {
            (Some(a), Some(b)) => {
                let (old, new) = (read(a)?, read(b)?);
                if old == new {
                    continue;
                }
                (FileStatus::Modified, old, new)
            }
            (None, Some(b)) => (FileStatus::Added, Vec::new(), read(b)?),
            (Some(a), None) => (FileStatus::Deleted, read(a)?, Vec::new()),
            (None, None) => continue,
        };
        files.push(file_diff(p, status, &old, &new));
    }

    // dependencies: packages by lifecycle, then components
    let mut deps = Vec::new();
    for (title, key) in [
        ("packages", "packageDependencies"),
        ("dev packages", "devPackageDependencies"),
        ("peer packages", "peerPackageDependencies"),
    ] {
        let changes = map_diff(&str_map(&left.value[key]), &str_map(&right.value[key]));
        if !changes.is_empty() {
            deps.push((title, changes));
        }
    }
    for (title, key) in [
        ("components", "dependencies"),
        ("dev components", "devDependencies"),
    ] {
        let changes = map_diff(&comp_map(&left.value[key]), &comp_map(&right.value[key]));
        if !changes.is_empty() {
            deps.push((title, changes));
        }
    }
    let env_of = |v: &Value| {
        Version {
            hash: String::new(),
            value: v.clone(),
        }
        .env()
    };
    let (le, re) = (env_of(&left.value), env_of(&right.value));
    let env = (le != re && !left.value.is_null()).then_some((le, re));
    let (lm, rm) = (
        left.value["mainFile"].as_str().unwrap_or_default(),
        right.value["mainFile"].as_str().unwrap_or_default(),
    );
    let main_file = (lm != rm && !left.value.is_null()).then(|| (lm.to_string(), rm.to_string()));

    // aspect configs (without the bookkeeping `__specific`), by legacy's stringId (a component aspect with its version)
    let configs_of = |v: &Value| -> BTreeMap<String, Value> {
        v["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let mut c = e["config"].clone();
                if let Some(o) = c.as_object_mut() {
                    o.remove("__specific");
                }
                let id = ext_id(e)?;
                let id = match e["extensionId"]["version"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                {
                    Some(ver) => format!("{id}@{ver}"),
                    None => id,
                };
                Some((id, c))
            })
            .collect()
    };
    let (lc, rc) = (configs_of(&left.value), configs_of(&right.value));
    let mut configs = Vec::new();
    if !left.value.is_null() {
        for name in lc.keys().chain(rc.keys()).collect::<BTreeSet<_>>() {
            let (a, b) = (
                lc.get(name).cloned().unwrap_or(Value::Null),
                rc.get(name).cloned().unwrap_or(Value::Null),
            );
            let empty = |v: &Value| v.is_null() || v.as_object().is_some_and(|o| o.is_empty());
            if a != b && !(empty(&a) && empty(&b)) {
                configs.push((name.clone(), a, b));
            }
        }
    }
    let file_lists = (
        left.files.keys().cloned().collect(),
        right.files.keys().cloned().collect(),
    );
    let configured = |c: &BTreeMap<String, Value>| -> Vec<String> {
        c.iter()
            .filter(|(_, v)| v.as_object().is_some_and(|o| !o.is_empty()))
            .map(|(k, _)| k.clone())
            .collect()
    };
    let extension_lists = if left.value.is_null() {
        (vec![], vec![])
    } else {
        (configured(&lc), configured(&rc))
    };
    if !only.is_empty() {
        // --file: file diffs only
        return Ok(ComponentDiff {
            id,
            from: left.label.clone(),
            to: right.label.clone(),
            files,
            deps: vec![],
            env: None,
            main_file: None,
            file_lists,
            configs: vec![],
            extension_lists: (vec![], vec![]),
        });
    }
    Ok(ComponentDiff {
        id,
        from: left.label.clone(),
        to: right.label.clone(),
        files,
        deps,
        env,
        main_file,
        file_lists,
        configs,
        extension_lists,
    })
}

pub fn file_diff(path: &str, status: FileStatus, old: &[u8], new: &[u8]) -> FileDiff {
    let binary = old.contains(&0)
        || new.contains(&0)
        || std::str::from_utf8(old).is_err()
        || std::str::from_utf8(new).is_err();
    if binary {
        return FileDiff {
            path: path.to_string(),
            status,
            binary,
            added: 0,
            removed: 0,
            hunks: vec![],
        };
    }
    let (old, new) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
    let patch = diffy::DiffOptions::new()
        .set_context_len(3)
        .create_patch(&old, &new);
    let old_lines: Vec<&str> = old.lines().collect();
    let mut hunks = Vec::new();
    let (mut added, mut removed) = (0, 0);
    for h in patch.hunks() {
        let lines: Vec<(char, String)> = h
            .lines()
            .iter()
            .map(|l| match l {
                diffy::Line::Context(s) => (' ', s.trim_end_matches('\n').to_string()),
                diffy::Line::Delete(s) => {
                    removed += 1;
                    ('-', s.trim_end_matches('\n').to_string())
                }
                diffy::Line::Insert(s) => {
                    added += 1;
                    ('+', s.trim_end_matches('\n').to_string())
                }
            })
            .collect();
        let (o, n) = (h.old_range(), h.new_range());
        hunks.push(Hunk {
            old_start: o.start(),
            old_len: o.len(),
            new_start: n.start(),
            new_len: n.len(),
            context: enclosing_line(&old_lines, o.start()),
            lines,
        });
    }
    FileDiff {
        path: path.to_string(),
        status,
        binary,
        added,
        removed,
        hunks,
    }
}

/// The nearest line above `start` (1-based) that opens a scope - git's default funcname heuristic: a line
/// starting with a letter, `_` or `$`.
fn enclosing_line(lines: &[&str], start: usize) -> Option<String> {
    lines[..start.saturating_sub(1).min(lines.len())]
        .iter()
        .rev()
        .find(|l| {
            l.chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        })
        .map(|l| l.trim_end().chars().take(80).collect())
}

fn str_map(v: &Value) -> BTreeMap<String, String> {
    v.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

/// `[{ id: { scope, name, version } }]` → scope/name → version
fn comp_map(v: &Value) -> BTreeMap<String, String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| {
            let id = &d["id"];
            let name = id["name"].as_str()?;
            let key = match id["scope"].as_str() {
                Some(s) if !s.is_empty() => format!("{s}/{name}"),
                _ => name.to_string(),
            };
            Some((key, id["version"].as_str().unwrap_or_default().to_string()))
        })
        .collect()
}

fn map_diff(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> Vec<DepChange> {
    a.keys()
        .chain(b.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|k| {
            let (x, y) = (a.get(k), b.get(k));
            (x != y).then(|| (k.clone(), x.cloned(), y.cloned()))
        })
        .collect()
}

impl FileDiff {
    /// The file's unified diff, git-style (legacy's `diffOutput`).
    pub fn unified(&self, from: &str, to: &str) -> String {
        let mut out = format!("--- {} ({from})\n+++ {} ({to})\n", self.path, self.path);
        if self.binary {
            out.push_str("Binary files differ\n");
            return out;
        }
        for h in &self.hunks {
            out.push_str(&format!(
                "@@ -{},{} +{},{} @@{}\n",
                h.old_start,
                h.old_len,
                h.new_start,
                h.new_len,
                h.context
                    .as_deref()
                    .map(|c| format!(" {c}"))
                    .unwrap_or_default()
            ));
            for (k, l) in &h.lines {
                out.push_str(&format!("{k}{l}\n"));
            }
        }
        out
    }
}

/// Two texts' changed lines with their context: (' ' | '-' | '+', line).
pub fn line_diff(a: &str, b: &str) -> Vec<(char, String)> {
    diffy::create_patch(a, b)
        .hunks()
        .iter()
        .flat_map(|h| h.lines().iter())
        .map(|l| match l {
            diffy::Line::Context(s) => (' ', s.trim_end().to_string()),
            diffy::Line::Delete(s) => ('-', s.trim_end().to_string()),
            diffy::Line::Insert(s) => ('+', s.trim_end().to_string()),
        })
        .collect()
}

/// A config as pretty JSON lines (Null: nothing).
pub fn pretty_config(v: &Value) -> String {
    if v.is_null() {
        return String::new();
    }
    format!("{}\n", serde_json::to_string_pretty(v).unwrap_or_default())
}
