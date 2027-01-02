//! A child's state: its state dir in the parent's shared scope (`<shared>/worktrees/<name>/`), what it was made from
//! (the base snapshot, `base.json`) and what was applied since.
//!
//! The base records every tracked file of the parent's working state by hash; the contents are `Source` objects in
//! the shared store (written if missing: only the parent's unsnapped edits are new), so `diff` can show them and the
//! structured merges have their base text.

use crate::files::Files;
use anyhow::{bail, Context, Result};
use bit_core::repo::Repository;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const BASE_FILE: &str = "base.json";
pub const WORKTREE_FILE: &str = "worktree.json";
pub const STAT_CACHE: &str = "stat-cache.json";
/// The child's tracked files as they were at the last apply, as a base (the next apply's).
pub const APPLIED_FILE: &str = "applied-base.json";

/// What a child's state dir says about it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    pub name: String,
    pub path: PathBuf,
    pub parent: PathBuf,
    pub created_at: String,
    pub mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LaneRef {
    pub scope: String,
    pub name: String,
}

impl LaneRef {
    pub fn of(bitmap: &Value) -> Option<LaneRef> {
        let id = &bitmap["_bit_lane"]["id"];
        Some(LaneRef { scope: id["scope"].as_str()?.to_string(), name: id["name"].as_str()?.to_string() })
    }
    pub fn display(l: &Option<LaneRef>) -> Option<String> {
        l.as_ref().map(|l| format!("{}/{}", l.scope, l.name))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParentRef {
    pub root: PathBuf,
    pub state_dir: PathBuf,
}

/// One apply, as the base records it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub at: String,
    /// the hash of the child's tracked files as applied ([`crate::files::files_hash`])
    pub child_state: String,
    /// the hash of the parent's tracked files right after
    pub parent_after: String,
    pub changes: usize,
}

/// The base snapshot (`base.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Base {
    pub schema: u32,
    /// sha1 of this document without `id` (and without `applied`): the base's identity
    #[serde(default)]
    pub id: String,
    pub created_at: String,
    pub parent: ParentRef,
    /// null: main
    pub lane: Option<LaneRef>,
    /// the parent's view when the child was made, per component: for information and checks, never written back
    pub heads: serde_json::Map<String, Value>,
    /// the parent's `.bitmap`, parsed
    pub bitmap: Value,
    /// `workspace.jsonc`, parsed (the text is in `files`)
    pub workspace_config: Value,
    pub files: Files,
    pub excluded: Vec<String>,
    #[serde(default)]
    pub applied: Vec<Applied>,
}

impl Base {
    pub fn with_id(mut self) -> Result<Self> {
        let mut v = serde_json::to_value(&self)?;
        let o = v.as_object_mut().unwrap();
        o.remove("id");
        o.remove("applied");
        self.id = bit_core::hash::sha1_hex(serde_json::to_string(&v)?.as_bytes());
        Ok(self)
    }

    pub fn load(path: &Path) -> Result<Base> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// The parent's `.bitmap` and `workspace.jsonc`, parsed (Null when missing).
pub fn parsed_config(root: &Path) -> (Value, Value) {
    let read = |name: &str| std::fs::read_to_string(root.join(name)).ok().and_then(|s| bit_core::workspace::jsonc::parse(&s).ok()).unwrap_or(Value::Null);
    (read(bit_core::workspace::BITMAP), read(bit_core::workspace::WORKSPACE_JSONC))
}

/// Write each file's content as a `Source` object in the shared store, unless it's there already (snapped, or an
/// earlier base's). Returns how many were new.
pub fn store_contents(repo: &Repository, root: &Path, files: &Files) -> Result<usize> {
    use rayon::prelude::*;
    let new = std::sync::atomic::AtomicUsize::new(0);
    files.par_iter().try_for_each(|(rel, e)| -> Result<()> {
        let Some(h) = &e.hash else { return Ok(()) };
        if repo.has(h) {
            return Ok(());
        }
        let bytes = std::fs::read(root.join(rel)).with_context(|| format!("reading {rel}"))?;
        let o = bit_core::object::RawObject::source(bytes);
        // (changed since it was hashed: stored as it is now - the caller re-reads before it writes anything)
        repo.write(&o)?;
        if o.hash == *h {
            new.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    })?;
    Ok(new.into_inner())
}

/// A stored file's bytes (a `Source` object).
pub fn stored_bytes(repo: &Repository, hash: &str) -> Result<Vec<u8>> {
    let Some(o) = repo.load(hash)? else { bail!("the content {hash} isn't in the store (its base snapshot is incomplete)") };
    if o.kind != bit_core::object::ObjectType::Source {
        bail!("{hash} isn't file content");
    }
    Ok(o.body)
}

/// The per-component heads a base records: the `.bitmap` version of each entry.
pub fn heads_of(bitmap: &Value) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    for (k, e) in bitmap.as_object().into_iter().flatten() {
        if k.starts_with('$') || k.starts_with('_') {
            continue;
        }
        let scope = e["scope"].as_str().filter(|s| !s.is_empty()).or(e["defaultScope"].as_str()).unwrap_or_default();
        let name = e["name"].as_str().unwrap_or(k);
        out.insert(format!("{scope}/{name}"), serde_json::json!({ "bitmapVersion": e["version"].as_str().unwrap_or_default() }));
    }
    out
}

/// Now, as an RFC 3339 UTC timestamp.
pub fn now() -> String {
    bitx_time_now()
}

fn bitx_time_now() -> String {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil from days (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    #[test]
    fn now_is_rfc3339_utc() {
        let n = super::now();
        assert_eq!(n.len(), 20, "{n}");
        assert!(n.ends_with('Z') && n.as_bytes()[10] == b'T', "{n}");
        assert!(n.starts_with("20"), "{n}");
    }
}
