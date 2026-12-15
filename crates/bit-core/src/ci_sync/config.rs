//! `"teambit.git/ci": { "sync": { ... } }` in workspace.jsonc (legacy sync-config): which lanes are mirrored onto
//! which git branches, and how the main scope is proposed.

use anyhow::{bail, Result};
use serde_json::Value;

/// Why `name` isn't a valid git branch name (git check-ref-format rules), or None.
pub fn validate_branch_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("it is empty");
    }
    if name.starts_with('-') {
        return Some("it starts with \"-\", which git would read as a command-line option");
    }
    if name.chars().any(char::is_whitespace) {
        return Some("it contains whitespace");
    }
    if name.chars().any(|c| c.is_control()) {
        return Some("it contains a control character");
    }
    if name.contains(['~', '^', ':', '?', '*', '[', '\\']) {
        return Some("it contains one of the characters git forbids in a ref: ~ ^ : ? * [ \\");
    }
    if name.contains("..") {
        return Some("it contains \"..\"");
    }
    if name.contains("@{") {
        return Some("it contains \"@{\"");
    }
    if name == "@" {
        return Some("it is \"@\", which git reserves");
    }
    if name.starts_with("refs/") {
        return Some("it starts with \"refs/\" — configure the bare branch name (\"main\", not \"refs/heads/main\")");
    }
    if name.starts_with('/') || name.ends_with('/') {
        return Some("it starts or ends with \"/\"");
    }
    if name.contains("//") {
        return Some("it contains an empty path component (\"//\")");
    }
    if name.ends_with('.') {
        return Some("it ends with \".\"");
    }
    if name.ends_with(".lock") {
        return Some("it ends with \".lock\"");
    }
    if name.split('/').any(|c| c.starts_with('.')) {
        return Some("a path component starts with \".\"");
    }
    if name.split('/').any(|c| c.ends_with(".lock")) {
        return Some("a path component ends with \".lock\"");
    }
    None
}

fn assert_valid_branch(name: &str, key: &str) -> Result<()> {
    if let Some(problem) = validate_branch_name(name) {
        bail!("bit ci sync: {key} is \"{name}\", which is not a valid git branch name — {problem}. Fix it in the \"teambit.git/ci\" sync config in workspace.jsonc.");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainSync {
    Pr,
    DirectPush,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnConflict {
    Halt,
    GitWins,
    LaneWins,
}

#[derive(Debug, Clone)]
pub struct SyncConfig {
    pub branch_prefix: String,
    /// lane name → branch overrides
    pub branches: Vec<(String, String)>,
    /// lane name globs to mirror (`*` by default)
    pub lanes: Vec<String>,
    pub main_sync_branch: String,
    pub main_sync: MainSync,
    pub on_conflict: OnConflict,
    pub auto_merge_main_sync_pr: bool,
}

impl SyncConfig {
    /// The resolved config (legacy resolveSyncConfig): defaults filled in, values validated.
    pub fn resolve(raw: &Value) -> Result<Self> {
        let s = |k: &str| raw[k].as_str().map(String::from);
        let main_sync = match s("mainSync").as_deref() {
            None | Some("pr") => MainSync::Pr,
            Some("direct-push") => MainSync::DirectPush,
            Some(other) => bail!("sync.mainSync: \"{other}\" is not a valid value. Use \"pr\" (propose the main-scope drift as a pull request from sync.mainSyncBranch) or \"direct-push\" (push the drift straight onto the default branch)"),
        };
        let on_conflict = match s("onConflict").as_deref() {
            None | Some("halt") => OnConflict::Halt,
            Some("git-wins") => OnConflict::GitWins,
            Some("lane-wins") => OnConflict::LaneWins,
            Some(other) => bail!("sync.onConflict: \"{other}\" is not a valid value. Use \"halt\" (stop the conflicted lane, label the PR and let a human resolve — the default), \"git-wins\" (conflicting hunks keep the branch's version) or \"lane-wins\" (conflicting hunks take the lane's version)"),
        };
        let cfg = SyncConfig {
            branch_prefix: s("branchPrefix").unwrap_or_default(),
            branches: raw["branches"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect(),
            lanes: raw["lanes"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_else(|| vec!["*".into()]),
            main_sync_branch: s("mainSyncBranch").unwrap_or_else(|| "bit-sync/main".into()),
            main_sync,
            on_conflict,
            auto_merge_main_sync_pr: raw["autoMergeMainSyncPr"].as_bool().unwrap_or(false),
        };
        if !cfg.branch_prefix.is_empty() {
            if let Some(problem) = validate_branch_name(&format!("{}x", cfg.branch_prefix)) {
                bail!("bit ci sync: sync.branchPrefix is \"{}\", which cannot start a valid git branch name — {problem}. Fix it in the \"teambit.git/ci\" sync config in workspace.jsonc.", cfg.branch_prefix);
            }
        }
        assert_valid_branch(&cfg.main_sync_branch, "sync.mainSyncBranch")?;
        for (lane, branch) in &cfg.branches {
            assert_valid_branch(branch, &format!("sync.branches[\"{lane}\"]"))?;
        }
        Ok(cfg)
    }

    pub fn lane_to_branch(&self, lane: &str) -> Result<String> {
        if let Some((_, b)) = self.branches.iter().find(|(l, _)| l == lane) {
            return Ok(b.clone());
        }
        let derived = format!("{}{lane}", self.branch_prefix);
        assert_valid_branch(
            &derived,
            &format!("the branch for lane \"{lane}\" (sync.branchPrefix + lane name)"),
        )?;
        Ok(derived)
    }

    pub fn branch_to_lane(&self, branch: &str) -> Option<String> {
        if let Some((l, _)) = self.branches.iter().find(|(_, b)| b == branch) {
            return Some(l.clone());
        }
        if !self.branch_prefix.is_empty() {
            return branch.strip_prefix(&self.branch_prefix).map(String::from);
        }
        Some(branch.to_string())
    }

    /// The lane a branch mirrors, when that lane name is valid and maps back to the branch.
    pub fn syncable_lane_for_branch(&self, branch: &str) -> Option<String> {
        let lane = self.branch_to_lane(branch)?;
        if !is_valid_lane_name(&lane) {
            return None;
        }
        if self.branches.iter().any(|(l, _)| *l == lane) {
            return Some(lane);
        }
        validate_branch_name(&format!("{}{lane}", self.branch_prefix))
            .is_none()
            .then_some(lane)
    }

    pub fn should_sync_lane(&self, lane: &str) -> bool {
        self.lanes.iter().any(|p| glob_match(p, lane))
    }
}

pub fn is_valid_lane_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 800
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "$-_!".contains(c))
}

/// `*` matches anything (legacy globToRegExp).
fn glob_match(pattern: &str, s: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == s;
    }
    let mut rest = s;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            let Some(pos) = rest.find(part) else {
                return false;
            };
            rest = &rest[pos + part.len()..];
        }
    }
    true
}

/// A lane argument: `name` (on the default scope) or `scope/name`.
pub fn parse_lane_target(input: &str, default_scope: &str) -> Result<(String, String)> {
    let t = input.trim();
    if t.is_empty() {
        bail!("bit ci sync: the lane argument is empty");
    }
    if !t.contains('/') {
        return Ok((default_scope.to_string(), t.to_string()));
    }
    let parts: Vec<&str> = t.split('/').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        bail!("bit ci sync: \"{input}\" is not a valid lane target. Use either a lane name (\"my-lane\", resolved against the workspace's defaultScope \"{default_scope}\") or a scope-qualified lane id (\"some-org.some-scope/my-lane\")");
    }
    Ok((parts[0].to_string(), parts[1].to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_and_mapping() {
        let c = SyncConfig::resolve(&json!({})).unwrap();
        assert_eq!(c.main_sync_branch, "bit-sync/main");
        assert_eq!(c.main_sync, MainSync::Pr);
        assert_eq!(c.lane_to_branch("dev").unwrap(), "dev");
        assert!(c.should_sync_lane("anything"));
        let c = SyncConfig::resolve(&json!({ "branchPrefix": "lanes/", "branches": { "x": "feature/x" }, "lanes": ["feat-*"] })).unwrap();
        assert_eq!(c.lane_to_branch("dev").unwrap(), "lanes/dev");
        assert_eq!(c.lane_to_branch("x").unwrap(), "feature/x");
        assert_eq!(c.branch_to_lane("lanes/dev").as_deref(), Some("dev"));
        assert_eq!(c.branch_to_lane("feature/x").as_deref(), Some("x"));
        assert_eq!(c.branch_to_lane("other"), None);
        assert!(c.should_sync_lane("feat-a") && !c.should_sync_lane("dev"));
    }

    #[test]
    fn validation() {
        assert!(validate_branch_name("a..b").is_some());
        assert!(validate_branch_name("refs/heads/main").is_some());
        assert!(validate_branch_name("feature/x").is_none());
        assert!(SyncConfig::resolve(&json!({ "mainSync": "nope" })).is_err());
        assert_eq!(
            parse_lane_target("dev", "s").unwrap(),
            ("s".into(), "dev".into())
        );
        assert_eq!(
            parse_lane_target("o.s/dev", "s").unwrap(),
            ("o.s".into(), "dev".into())
        );
        assert!(parse_lane_target("a/b/c", "s").is_err());
    }
}
