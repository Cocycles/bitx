//! `compareComponents(pairs)`: the changes view. The same version on both sides of a workspace component is
//! its local changes (the stored version against the files on disk); otherwise two versions, the checked-out
//! one read from disk. Code diffs are git-style unified diffs with ANSI colors, as Bit's are.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use super::gql::Out;
use super::model::{Comp, Snapshot};
use super::schema::JsonObj;
use super::Ui;
use crate::diff::FileStatus;
use crate::models::Version;
use crate::repo::Repository;

enum Src {
    Stored(String),
    Disk(std::path::PathBuf),
}

struct Side {
    label: String,
    files: BTreeMap<String, Src>,
}

pub fn compare(
    ui: &Arc<Ui>,
    snap: &Snapshot,
    pairs: &[Value],
    offset: usize,
    limit: Option<usize>,
) -> Out {
    let repo = Repository::open(&ui.model.ws.scope_path).ok();
    let items = pairs
        .iter()
        .skip(offset)
        .take(limit.unwrap_or(usize::MAX))
        .map(|p| {
            let (base, cmp) = (
                p["baseId"].as_str().unwrap_or_default(),
                p["compareId"].as_str().unwrap_or_default(),
            );
            match (repo.as_ref(), pair(ui, snap, base, cmp, repo.as_ref())) {
                (Some(_), Ok(v)) => Out::obj(JsonObj {
                    ty: "ComponentCompareResult",
                    v,
                    nested: &[
                        ("code", "FileCompareResult"),
                        ("aspects", "FieldCompareResult"),
                        ("tests", "FileCompareResult"),
                    ],
                }),
                _ => Out::null(),
            }
        });
    Out::List(items.collect())
}

fn split(id: &str) -> (&str, &str) {
    id.rsplit_once('@')
        .filter(|(b, _)| !b.is_empty())
        .unwrap_or((id, ""))
}

fn pair(
    ui: &Arc<Ui>,
    snap: &Snapshot,
    base_id: &str,
    compare_id: &str,
    repo: Option<&Repository>,
) -> Result<Value> {
    let repo = repo.ok_or_else(|| anyhow!("no local scope"))?;
    let (key, bv) = split(base_id);
    let (_, cv) = split(compare_id);
    let c = snap
        .find(key)
        .ok_or_else(|| anyhow!("{key} isn't in the workspace"))?;
    let m = c
        .model
        .as_ref()
        .ok_or_else(|| anyhow!("{key} doesn't have any version yet"))?;
    let at_ws = |v: &str| v.is_empty() || v == c.version;
    let stored = |v: &str, label: String| -> Result<Side> {
        let hash = m
            .resolve(v)
            .ok_or_else(|| anyhow!("{key} has no version {v}"))?;
        // (a missing file would compare as emptied)
        if !c.id.scope.is_empty() {
            if let Err(e) =
                crate::checkout::ensure_version(repo, &crate::remote::Remote::new(), &c.id, &hash)
            {
                eprintln!("unable to fetch {key}@{v}: {e:#}");
            }
        }
        let ver = Version::load(repo, &hash)?
            .ok_or_else(|| anyhow!("{key}@{v} isn't in the local scope"))?;
        Ok(Side {
            label,
            files: ver
                .files()
                .into_iter()
                .map(|f| (f.relative_path, Src::Stored(f.hash)))
                .collect(),
        })
    };
    let dir = ui
        .model
        .ws
        .root
        .join(c.root_dir.as_deref().unwrap_or_default());
    let disk = |label: String| Side {
        label,
        files: c
            .hashes
            .keys()
            .map(|p| (p.clone(), Src::Disk(dir.join(p))))
            .collect(),
    };
    let shown = |v: &str| {
        if v.is_empty() {
            c.version.clone()
        } else {
            v.to_string()
        }
    };
    let (left, right) = if bv == cv && at_ws(cv) {
        (
            stored(&c.version, format!("{} original", c.version))?,
            disk(format!("{} modified", c.version)),
        )
    } else {
        let right = if at_ws(cv) {
            disk(shown(cv))
        } else {
            stored(cv, shown(cv))?
        };
        (stored(bv, shown(bv))?, right)
    };
    let read = |s: &Src| -> String {
        let bytes = match s {
            Src::Stored(h) => repo
                .load(h)
                .ok()
                .flatten()
                .map(|o| o.body)
                .unwrap_or_default(),
            Src::Disk(p) => std::fs::read(p)
                .map(crate::workspace::files::normalize_eol)
                .unwrap_or_default(),
        };
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let paths: BTreeSet<&String> = left.files.keys().chain(right.files.keys()).collect();
    let mut code = Vec::new();
    for p in paths {
        let a = left.files.get(p).map(&read).unwrap_or_default();
        let b = right.files.get(p).map(&read).unwrap_or_default();
        let (status, out) = if a == b {
            ("UNCHANGED", String::new())
        } else {
            let st = if a.is_empty() {
                FileStatus::Added
            } else if b.is_empty() {
                FileStatus::Deleted
            } else {
                FileStatus::Modified
            };
            let fd = crate::diff::file_diff(p, st, a.as_bytes(), b.as_bytes());
            let status = match st {
                FileStatus::Added => "NEW",
                FileStatus::Deleted => "DELETED",
                FileStatus::Modified => "MODIFIED",
            };
            (status, colored(p, &left.label, &right.label, &fd))
        };
        code.push(json!({ "fileName": p, "baseContent": a, "compareContent": b, "diffOutput": out, "status": status }));
    }
    let tester: BTreeSet<&String> = c
        .report
        .dev_files
        .iter()
        .filter(|(a, _)| a == "teambit.defender/tester")
        .flat_map(|(_, f)| f.iter())
        .collect();
    let tests: Vec<Value> = code
        .iter()
        .filter(|f| {
            f["status"] != "UNCHANGED"
                && f["fileName"]
                    .as_str()
                    .is_some_and(|p| tester.contains(&p.to_string()))
        })
        .cloned()
        .collect();
    let aspects = fields(ui, c, bv, cv).unwrap_or_default();
    Ok(json!({
        "id": format!("{base_id}-{compare_id}"),
        "baseId": base_id,
        "compareId": compare_id,
        "code": code,
        "aspects": aspects,
        "tests": tests,
    }))
}

/// git's colored unified diff of one file: `--- <path> (<a>)` / `+++ <path> (<b>)`, then the hunks
fn colored(path: &str, a: &str, b: &str, fd: &crate::diff::FileDiff) -> String {
    const BOLD: &str = "\u{1b}[1m";
    const CYAN: &str = "\u{1b}[36m";
    const RED: &str = "\u{1b}[31m";
    const GREEN: &str = "\u{1b}[32m";
    const RESET: &str = "\u{1b}[m";
    let mut s = format!("{BOLD}--- {path} ({a}){RESET}\n{BOLD}+++ {path} ({b}){RESET}\n");
    for h in &fd.hunks {
        let ctx = h
            .context
            .as_deref()
            .map(|c| format!(" {c}"))
            .unwrap_or_default();
        s.push_str(&format!(
            "{CYAN}@@ -{},{} +{},{} @@{RESET}{ctx}\n",
            h.old_start, h.old_len, h.new_start, h.new_len
        ));
        for (k, line) in &h.lines {
            match k {
                '-' => s.push_str(&format!("{RED}-{line}{RESET}\n")),
                '+' => s.push_str(&format!("{GREEN}+{line}{RESET}\n")),
                _ => s.push_str(&format!(" {line}\n")),
            }
        }
    }
    s
}

/// the non-file differences (dependencies, env, main file, aspect config) as Bit's fields diff
fn fields(ui: &Arc<Ui>, c: &Comp, bv: &str, cv: &str) -> Result<Vec<Value>> {
    let at_ws = |v: &str| v.is_empty() || v == c.version;
    let opts = crate::diff::DiffOptions {
        patterns: vec![c.key()],
        version: if bv == cv && at_ws(cv) {
            None
        } else {
            Some(bv.to_string())
        },
        to_version: if at_ws(cv) {
            None
        } else {
            Some(cv.to_string())
        },
        ..Default::default()
    };
    let diffs = crate::diff::diff(&ui.model.ws, &crate::remote::Remote::new(), &opts)?;
    let Some(d) = diffs.into_iter().next() else {
        return Ok(vec![]);
    };
    let (red, green, reset) = ("\u{1b}[31m", "\u{1b}[32m", "\u{1b}[m");
    let mut out = Vec::new();
    for (title, changes) in &d.deps {
        let mut s = String::new();
        for (name, before, after) in changes {
            if let Some(b) = before {
                s.push_str(&format!("{red}- {name}@{b}{reset}\n"));
            }
            if let Some(a) = after {
                s.push_str(&format!("{green}+ {name}@{a}{reset}\n"));
            }
        }
        out.push(json!({ "fieldName": title, "diffOutput": s }));
    }
    if let Some((before, after)) = &d.env {
        out.push(json!({ "fieldName": "env", "diffOutput": format!("{red}- {}{reset}\n{green}+ {}{reset}\n", before.as_deref().unwrap_or(""), after.as_deref().unwrap_or("")) }));
    }
    if let Some((before, after)) = &d.main_file {
        out.push(json!({ "fieldName": "main file", "diffOutput": format!("{red}- {before}{reset}\n{green}+ {after}{reset}\n") }));
    }
    for (aspect, before, after) in &d.configs {
        let mut s = String::new();
        for (k, line) in crate::diff::line_diff(
            &crate::diff::pretty_config(before),
            &crate::diff::pretty_config(after),
        ) {
            match k {
                '-' => s.push_str(&format!("{red}- {line}{reset}\n")),
                '+' => s.push_str(&format!("{green}+ {line}{reset}\n")),
                _ => s.push_str(&format!("  {line}\n")),
            }
        }
        out.push(json!({ "fieldName": aspect, "diffOutput": s }));
    }
    Ok(out)
}
