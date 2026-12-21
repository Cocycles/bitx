//! Per-component results of the slow build tasks kept between builds: the compile (teambit.compilation/compiler's,
//! with the TypeScript, Babel or MDX compiler, a passed compile only), the preview bundle (legacy's GeneratePreview),
//! the env's linter (a teambit.defender/linter task) and its tester (teambit.defender/tester's, a passed run only),
//! and `bitx lint`'s (the compile's and the tester's opt-in: [`compile_enabled`], [`test_enabled`]; the compile of
//! the dependencies outside the build, compiled only for their declarations, on: [`dependency_compile_enabled`]). The task still runs - the env's own compiler, bundler, linter and tester, never a stand-in - on
//! what changed, and what didn't gets what the task made for the same inputs before: its result for the component
//! and, for the compile and the preview, the files it wrote into the component's capsule (the compile's dist,
//! declarations and build info; `artifacts/preview/…` and the link file in its dist), byte for byte. A compiler, a
//! linter and a tester run on the components that changed; the preview, whose bundles depend on each other (one
//! compilation: the exports it mangles, its chunks), is reused for an env's components only all together. A
//! compile's files are put back only once the host decides which hits it takes (`deferRestore`, then a `restore` op
//! writing every hit's files or none), before the components that changed compile against them.
//!
//! A component's key is everything the task's output for it can depend on: its capsule as the task finds it (every
//! file but `node_modules` and the other tasks' `artifacts/`, its package.json with its dependencies' versions), the
//! capsules of the build's components it reaches (its dependencies' dists, transitively - a dependency outside the
//! build compiled only for its declarations among them), its aspects' config, the
//! task, the env (its id and its code - a lookup whose env code dir the host can't find isn't cached; for the compile,
//! the workspace components' dirs its code loads too: a workspace env extending another, a transformer it imports), the packages
//! the capsules root and each of those capsules resolve (which copy each one links: the build dedupes the root's
//! `@types` packages over its components, so another set of components can give a capsule's compile other implicit
//! type libraries), the workspace's install (lockfiles, the install plan: every package version, the bundler's and
//! the linter's plugins among them), the workspace config, Bit's runtime, bitx and Node. Anything else changing is a
//! miss. Two things are left out for a task whose output doesn't depend on them (the host says
//! which, per task): the versions in the capsules' package.json (`version_independent`: a linter's results are the
//! same after a version bump; a preview bundle embeds the component's version and keeps them) and the capsule's
//! absolute dir (`path_independent`: the capsules root a result mentions is stored as a placeholder and put back as
//! the current one).
//!
//! Kept in `~/.bitx/cache/tasks/<workspace>/` (`BITX_TASK_CACHE_DIR` instead: a stable path, as for CI), up to
//! [`ENTRIES_PER_COMPONENT`] entries per component and task - the least recently hit goes first - and at most
//! `BITX_TASK_CACHE_MAX_MB` (default [`DEFAULT_MAX_MB`]) for every workspace's together (`~/.bitx/cache/tasks`, or
//! `BITX_TASK_CACHE_DIR`), the least recently hit entries removed past it. `bitx clear-cache` drops it, `BITX_TASK_CACHE=0` (`build --no-cache`) turns it off. To see why a
//! component missed: `BITX_TASK_CACHE_DEBUG=1` logs each key (bitx.log), `BITX_TASK_CACHE_DUMP=<dir>` writes each
//! key's input files - two builds' dumps diffed show what changed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{json, Value};

use crate::workspace::Workspace;

/// Bumped when what an entry holds, or how a key is computed, changes.
const FORMAT: &str = "bitx-task-cache-4";
/// The files that pin a workspace install's versions (pnpm's, bitx's, npm's, yarn's).
const LOCKFILES: [&str; 6] = ["pnpm-lock.yaml", "bit.lock", "node_modules/.bitx-install.json", "package-lock.json", "npm-shrinkwrap.json", "yarn.lock"];

/// The environment variables left out of every key: ones that change from run to run, from terminal to terminal or
/// from branch to branch, and that no task's output reads - a CI run's ids, commit and branch, tokens and secrets
/// that rotate, a shell's or a terminal's session, a version manager's per-shell state, bitx's own switches for the
/// cache and its output. Every other variable is an input (an unknown one makes a miss, never a stale result). The
/// rules: [`VOLATILE_ENV`] (exact names), [`VOLATILE_ENV_PREFIXES`], [`VOLATILE_ENV_SUFFIXES`] and
/// [`VOLATILE_ENV_INFIXES`]; docs/migration-reference.md ("Build caches") lists them.
const VOLATILE_ENV: &[&str] = &[
    // a shell's, a terminal's and a machine's session
    "PWD", "OLDPWD", "SHLVL", "_", "TERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION", "TERM_SESSION_ID", "COLORTERM", "COLUMNS", "LINES", "WINDOWID", "DISPLAY",
    "LaunchInstanceID", "Apple_PubSub_Socket_Render", "TMUX", "TMUX_PANE", "STY", "GPG_TTY", "GPG_AGENT_INFO", "XDG_RUNTIME_DIR", "INVOCATION_ID",
    "JOURNAL_STREAM", "SYSTEMD_EXEC_PID", "HOSTNAME", "HOST", "TMPDIR", "CLAUDECODE", "CURSOR_TRACE_ID", "ImageVersion", "ImageOS",
    // an IDE's or a shell's interactive tools, and who is logged in
    "COMMAND_MODE", "EDITOR", "VISUAL", "GIT_EDITOR", "GIT_PAGER", "GIT_ASKPASS", "SSH_ASKPASS", "PAGER", "LESS", "LESSOPEN", "LESSCLOSE", "MANPATH", "USER",
    "LOGNAME",
    // a version manager's per-shell state (the Node binary itself is in every key, by its resolved path)
    "FNM_MULTISHELL_PATH",
    // GitHub Actions: a run's, an attempt's, a step's, the commit and the branch
    "GITHUB_RUN_ID", "GITHUB_RUN_NUMBER", "GITHUB_RUN_ATTEMPT", "GITHUB_SHA", "GITHUB_WORKFLOW_SHA", "GITHUB_ACTOR", "GITHUB_ACTOR_ID", "GITHUB_TRIGGERING_ACTOR",
    "GITHUB_ENV", "GITHUB_PATH", "GITHUB_OUTPUT", "GITHUB_STATE", "GITHUB_STEP_SUMMARY", "GITHUB_ACTION", "GITHUB_ACTION_PATH", "GITHUB_ACTION_REF",
    "GITHUB_ACTION_REPOSITORY", "GITHUB_REF", "GITHUB_REF_NAME", "GITHUB_REF_TYPE", "GITHUB_HEAD_REF", "GITHUB_BASE_REF", "GITHUB_WORKFLOW_REF", "RUNNER_NAME",
    "RUNNER_TRACKING_ID",
    // GitLab: a job's and a pipeline's ids, the commit, the branch, the merge request, who ran it
    "CI_JOB_ID", "CI_JOB_URL", "CI_JOB_STARTED_AT", "CI_PIPELINE_ID", "CI_PIPELINE_IID", "CI_PIPELINE_URL", "CI_PIPELINE_CREATED_AT", "CI_COMMIT_SHA",
    "CI_COMMIT_SHORT_SHA", "CI_COMMIT_BEFORE_SHA", "CI_COMMIT_MESSAGE", "CI_COMMIT_TITLE", "CI_COMMIT_DESCRIPTION", "CI_COMMIT_TIMESTAMP", "CI_COMMIT_AUTHOR",
    "CI_COMMIT_REF_NAME", "CI_COMMIT_REF_SLUG", "CI_COMMIT_BRANCH", "CI_DEFAULT_BRANCH", "CI_REPOSITORY_URL", "CI_BUILDS_DIR", "CI_CONCURRENT_ID",
    "CI_CONCURRENT_PROJECT_ID",
    // Bitbucket
    "BITBUCKET_BUILD_NUMBER", "BITBUCKET_COMMIT", "BITBUCKET_BRANCH", "BITBUCKET_STEP_RUN_NUMBER", "BITBUCKET_PR_ID", "BITBUCKET_PR_DESTINATION_BRANCH",
    "BITBUCKET_PR_DESTINATION_COMMIT",
    // Azure Pipelines
    "BUILD_BUILDID", "BUILD_BUILDNUMBER", "BUILD_BUILDURI", "BUILD_SOURCEVERSION", "BUILD_SOURCEVERSIONMESSAGE", "BUILD_SOURCEVERSIONAUTHOR", "BUILD_SOURCEBRANCH",
    "BUILD_SOURCEBRANCHNAME", "SYSTEM_JOBID", "SYSTEM_TIMELINEID", "SYSTEM_PLANID", "SYSTEM_JOBATTEMPT", "SYSTEM_STAGEATTEMPT", "SYSTEM_PHASEATTEMPT",
    "SYSTEM_ACCESSTOKEN", "AGENT_ID", "AGENT_NAME", "AGENT_MACHINENAME",
    // Jenkins
    "BUILD_ID", "BUILD_NUMBER", "BUILD_URL", "BUILD_TAG", "BUILD_DISPLAY_NAME", "EXECUTOR_NUMBER", "NODE_NAME", "JENKINS_SERVER_COOKIE", "HUDSON_SERVER_COOKIE",
    "HUDSON_COOKIE", "GIT_COMMIT", "GIT_PREVIOUS_COMMIT", "GIT_PREVIOUS_SUCCESSFUL_COMMIT", "GIT_BRANCH", "GIT_LOCAL_BRANCH", "BRANCH_NAME", "CHANGE_ID",
    "CHANGE_BRANCH", "CHANGE_TARGET", "CHANGE_TITLE", "CHANGE_URL", "CHANGE_AUTHOR", "CHANGE_AUTHOR_DISPLAY_NAME", "CHANGE_AUTHOR_EMAIL", "RUN_DISPLAY_URL",
    "RUN_CHANGES_DISPLAY_URL", "RUN_ARTIFACTS_DISPLAY_URL", "RUN_TESTS_DISPLAY_URL", "WORKSPACE_TMP",
    // Buildkite
    "BUILDKITE_BUILD_ID", "BUILDKITE_BUILD_NUMBER", "BUILDKITE_BUILD_URL", "BUILDKITE_JOB_ID", "BUILDKITE_STEP_ID", "BUILDKITE_COMMIT", "BUILDKITE_MESSAGE",
    "BUILDKITE_BRANCH", "BUILDKITE_PULL_REQUEST", "BUILDKITE_PULL_REQUEST_BASE_BRANCH", "BUILDKITE_AGENT_ID", "BUILDKITE_AGENT_NAME", "BUILDKITE_RETRY_COUNT",
    "BUILDKITE_LAST_HOOK_EXIT_STATUS",
    // CircleCI
    "CIRCLE_BUILD_NUM", "CIRCLE_BUILD_URL", "CIRCLE_WORKFLOW_ID", "CIRCLE_WORKFLOW_JOB_ID", "CIRCLE_WORKFLOW_WORKSPACE_ID", "CIRCLE_PIPELINE_ID", "CIRCLE_SHA1",
    "CIRCLE_BRANCH", "CIRCLE_PULL_REQUEST", "CIRCLE_PULL_REQUESTS", "CIRCLE_PR_NUMBER", "CIRCLE_USERNAME", "CIRCLE_PREVIOUS_BUILD_NUM", "CIRCLE_OIDC_TOKEN_V2",
];
/// [`VOLATILE_ENV`]'s prefixes: a terminal's own, SSH's, macOS's per-session ones, the coding agents', version
/// managers' per-shell state, the Actions runtime's tokens and URLs, GitLab's merge request and runner, who started
/// a run, bitx's cache switches and output.
const VOLATILE_ENV_PREFIXES: &[&str] = &[
    "SSH_", "ITERM_", "VSCODE_", "KITTY_", "WT_", "XPC_", "__CF", "Malloc", "__INTELLIJ_", "GNOME_TERMINAL_", "ZELLIJ", "WEZTERM_", "ALACRITTY_", "CLAUDE_", "__MISE_",
    "DIRENV_", "ACTIONS_", "CI_MERGE_REQUEST_", "CI_EXTERNAL_PULL_REQUEST_", "CI_RUNNER_", "GITLAB_USER_", "SYSTEM_PULLREQUEST_", "BUILD_REQUESTEDFOR",
    "BUILD_QUEUEDBY", "BUILDKITE_BUILD_CREATOR", "BUILDKITE_BUILD_AUTHOR", "BUILDKITE_REBUILT_FROM_", "BUILDKITE_TRIGGERED_FROM_", "BITX_TASK_CACHE",
    "BITX_COMPILE_CACHE", "BITX_DEPENDENCY_COMPILE_CACHE", "BITX_TEST_CACHE", "BITX_BUILD_OUTPUT", "RUST_",
];
/// [`VOLATILE_ENV`]'s suffixes: tokens and passwords (they rotate; what a build does with one - an install's
/// access - doesn't change its output), and ids.
const VOLATILE_ENV_SUFFIXES: &[&str] = &["_TOKEN", "_PASSWORD", "_UUID"];
/// [`VOLATILE_ENV`]'s infixes: a session's (`*SESSION*`), secrets (`*_SECRET*`, `*ACCESS_KEY*`, `*_JWT*`).
const VOLATILE_ENV_INFIXES: &[&str] = &["SESSION", "_SECRET", "ACCESS_KEY", "_JWT"];

/// Whether `name` is left out of every key ([`VOLATILE_ENV`]).
fn volatile_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    VOLATILE_ENV.contains(&name)
        || VOLATILE_ENV_PREFIXES.iter().any(|p| name.starts_with(p))
        || VOLATILE_ENV_SUFFIXES.iter().any(|s| upper.ends_with(s))
        || VOLATILE_ENV_INFIXES.iter().any(|i| upper.contains(i))
}

/// The environment as an input of every key: every variable but the volatile ones ([`volatile_env`]), names and
/// values, sorted (`ws_root`'s path in them as a placeholder: a moved workspace's results still hit; fnm's per-shell
/// dir in PATH as one too: each shell has its own, the Node it links to is in every key).
pub(crate) fn env_digest(ws_root: &Path) -> String {
    let multishell = std::env::var("FNM_MULTISHELL_PATH").ok().filter(|p| !p.is_empty());
    let mut vars: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| (k.to_string_lossy().to_string(), v.to_string_lossy().to_string()))
        .filter(|(k, _)| !volatile_env(k))
        .map(|(k, v)| match &multishell {
            Some(m) if k == "PATH" => (k, v.replace(m.as_str(), "<fnm-multishell>")),
            _ => (k, v),
        })
        .collect();
    vars.sort();
    let lines: Vec<String> = vars.iter().map(|(k, v)| without_workspace_path(&format!("{k}={v}"), ws_root)).collect();
    let digest = crate::hash::sha1_hex(lines.join("\n").as_bytes());
    // (each environment's names and its values' digests - never the values - kept a while: a miss's debug log names
    // the variables it differs from the nearest one in)
    let values: BTreeMap<String, String> = vars.iter().zip(&lines).map(|((k, _), l)| (k.clone(), crate::hash::sha1_hex(l.as_bytes()))).collect();
    let snapshots = environments_dir();
    let nearest = if std::env::var_os("BITX_TASK_CACHE_DEBUG").is_some() { nearest_env(&snapshots, &digest, &values) } else { None };
    keep_env_snapshot(&snapshots, &digest, &values);
    if std::env::var_os("BITX_TASK_CACHE_DEBUG").is_some() {
        crate::progress::log(&format!("task cache: environment {digest}: {}", vars.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(" ")));
        if let Some((other, differ)) = nearest {
            crate::progress::log(&format!("task cache: environment {digest} differs from the nearest one seen before ({other}) in: {}", differ.join(" ")));
        }
    }
    digest
}

/// Where [`env_digest`] keeps the environments it saw (a dot dir: never taken for a task's entries, nor counted in
/// the size cap's).
pub fn environments_dir() -> PathBuf {
    tasks_root().join(".environments")
}

/// How many environments [`env_digest`] keeps the names of.
const ENV_SNAPSHOTS: usize = 16;

/// The environment seen before that differs from `values` in the fewest variables, and those variables' names
/// (none when it's the same).
fn nearest_env(dir: &Path, digest: &str, values: &BTreeMap<String, String>) -> Option<(String, Vec<String>)> {
    let mut best: Option<(String, Vec<String>)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(other) = name.strip_suffix(".json") else { continue };
        if other == digest {
            return None;
        }
        let Some(seen) = std::fs::read(e.path()).ok().and_then(|b| serde_json::from_slice::<BTreeMap<String, String>>(&b).ok()) else { continue };
        let differ: Vec<String> = values.keys().chain(seen.keys()).collect::<BTreeSet<_>>().into_iter().filter(|k| values.get(*k) != seen.get(*k)).cloned().collect();
        if best.as_ref().is_none_or(|(_, d)| differ.len() < d.len()) {
            best = Some((other.to_string(), differ));
        }
    }
    best
}

/// Keeps `values` as environment `digest`'s, and the [`ENV_SNAPSHOTS`] most recent environments.
fn keep_env_snapshot(dir: &Path, digest: &str, values: &BTreeMap<String, String>) {
    let file = dir.join(format!("{digest}.json"));
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    // (touched when it's there: the most recent ones stay)
    let _ = std::fs::write(&file, serde_json::to_vec(values).unwrap_or_default());
    let mut all: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .map(|d| d.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect())
        .unwrap_or_default();
    if all.len() > ENV_SNAPSHOTS {
        all.sort();
        for (_, p) in &all[..all.len() - ENV_SNAPSHOTS] {
            let _ = std::fs::remove_file(p);
        }
    }
}
/// A task's own files (other tasks' artifacts aren't an input of the task: a test run's junit report, a schema).
const ARTIFACTS_DIR: &str = "artifacts";
/// The entries kept per component and task: a build at other inputs (another branch, a version bump, a revert)
/// doesn't evict the ones before it.
pub const ENTRIES_PER_COMPONENT: usize = 4;
/// The cache's size cap (every workspace's), in MB, when `BITX_TASK_CACHE_MAX_MB` doesn't set one (`0`: no cap).
pub const DEFAULT_MAX_MB: u64 = 1024;
/// An entry's last hit (milliseconds since the epoch), a file of its own: a hit doesn't rewrite the entry.
const HIT_FILE: &str = "hit";
/// An entry's size in bytes (its files and its record), a file of its own written when it's stored.
const SIZE_FILE: &str = "size";
/// What a path-independent result has in place of the capsules root it was made in.
const CAPSULES_ROOT: &str = "<bitx-capsules-root>";
/// What a key part has in place of the workspace's path, when the task's output doesn't depend on it.
const WORKSPACE_ROOT: &str = "<bitx-workspace-root>";

static DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the cache is on (`BITX_TASK_CACHE=0|off|false` turns it off, and [`disable`]).
pub fn enabled() -> bool {
    !DISABLED.load(std::sync::atomic::Ordering::Relaxed) && !std::env::var("BITX_TASK_CACHE").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether the cache is on for `ws`: [`enabled`], and its workspace.jsonc doesn't turn it off for the team
/// (`"teambit.workspace/workspace": { "taskCache": false }`).
pub fn enabled_for(ws: &Workspace) -> bool {
    enabled() && ws.config().ok().flatten().is_none_or(|c| c["teambit.workspace/workspace"]["taskCache"] != false)
}

/// Whether a build reuses compile output (opt-in, with the cache on: [`enabled_for`]): `BITX_COMPILE_CACHE=1|on|true`,
/// or workspace.jsonc's `"teambit.workspace/workspace": { "compileCache": true }` when the variable isn't set
/// (`BITX_COMPILE_CACHE=0` turns it off for a run).
pub fn compile_enabled(ws: &Workspace) -> bool {
    opted_in(ws, "BITX_COMPILE_CACHE", "compileCache")
}

/// Whether a build reuses test results (opt-in, as [`compile_enabled`]): `BITX_TEST_CACHE=1|on|true`, or
/// workspace.jsonc's `"teambit.workspace/workspace": { "testCache": true }` when the variable isn't set
/// (`BITX_TEST_CACHE=0` turns it off for a run).
pub fn test_enabled(ws: &Workspace) -> bool {
    opted_in(ws, "BITX_TEST_CACHE", "testCache")
}

/// Whether a build reuses the compile of the dependencies outside it - the unmodified workspace components it reaches
/// as workspace copies, compiled only for their declarations (no published package with them to take: a registry
/// that can't be reached, a version published without them, one the build's closure keeps a copy). On with the cache
/// ([`enabled_for`]); `BITX_DEPENDENCY_COMPILE_CACHE=0|off|false` turns it off, as does workspace.jsonc's
/// `"teambit.workspace/workspace": { "dependencyCompileCache": false }`, or turning the compile's reuse off
/// explicitly (`BITX_COMPILE_CACHE=0`, `"compileCache": false`).
pub fn dependency_compile_enabled(ws: &Workspace) -> bool {
    let off = |var: &str| std::env::var(var).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
    if !enabled_for(ws) || off("BITX_DEPENDENCY_COMPILE_CACHE") || off("BITX_COMPILE_CACHE") {
        return false;
    }
    ws.config().ok().flatten().is_none_or(|c| c["teambit.workspace/workspace"]["dependencyCompileCache"] != false && c["teambit.workspace/workspace"]["compileCache"] != false)
}

/// An opt-in part of the cache: with the cache on ([`enabled_for`]), `var` when it's set, else workspace.jsonc's
/// `key` under `teambit.workspace/workspace`.
fn opted_in(ws: &Workspace, var: &str, key: &str) -> bool {
    if !enabled_for(ws) {
        return false;
    }
    match std::env::var(var) {
        Ok(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"),
        Err(_) => ws.config().ok().flatten().is_some_and(|c| c["teambit.workspace/workspace"][key] == true),
    }
}

/// Turns the cache off for this process, as `BITX_TASK_CACHE=0` does (`build --no-cache`).
pub fn disable() {
    DISABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The workspace's cache dir: `BITX_TASK_CACHE_DIR` when it's set (a stable path whatever the workspace's, as in
/// CI), else one per workspace, as its capsules root.
pub fn workspace_dir(ws: &Workspace) -> PathBuf {
    if let Some(dir) = std::env::var_os("BITX_TASK_CACHE_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let key = crate::hash::sha1_hex(ws.root.to_string_lossy().as_bytes());
    tasks_root().join(&key[..12])
}

/// Every workspace's cache dirs: what the size cap is on (`BITX_TASK_CACHE_DIR` when it's set: that dir, the one
/// workspace dir there is).
fn tasks_root() -> PathBuf {
    match std::env::var_os("BITX_TASK_CACHE_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => crate::platform::bitx_dir().join("cache").join("tasks"),
    }
}

/// The cache's size cap in bytes, over every workspace's (None: no cap): `BITX_TASK_CACHE_MAX_MB`, else
/// [`DEFAULT_MAX_MB`].
fn max_bytes() -> Option<u64> {
    let mb = std::env::var("BITX_TASK_CACHE_MAX_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(DEFAULT_MAX_MB);
    (mb > 0).then(|| mb.saturating_mul(1024 * 1024))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A package.json as an input of a task whose output doesn't depend on versions: without its `version`, its
/// `componentId.version`, and the version specs of the build's own components among its dependencies (`in_build`:
/// their package names) - their content is an input already, as capsules the component reaches. None: not JSON.
pub(crate) fn version_free_package_json(bytes: &[u8], in_build: &BTreeSet<String>) -> Option<String> {
    let mut pj: Value = serde_json::from_slice(bytes).ok()?;
    let obj = pj.as_object_mut()?;
    obj.shift_remove("version");
    if let Some(id) = obj.get_mut("componentId").and_then(Value::as_object_mut) {
        id.shift_remove("version");
    }
    for key in ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"] {
        for (name, spec) in obj.get_mut(key).and_then(Value::as_object_mut).into_iter().flatten() {
            if in_build.contains(name) {
                *spec = json!("<in the build>");
            }
        }
    }
    Some(canonical_json(&pj))
}

/// Every string in `v` with `from` as `to` (a result's capsules root as a placeholder, and back).
fn relocate(v: &Value, from: &[String], to: &str) -> Value {
    match v {
        Value::String(s) => Value::String(from.iter().fold(s.clone(), |s, f| if f.is_empty() { s } else { s.replace(f.as_str(), to) })),
        Value::Array(a) => Value::Array(a.iter().map(|x| relocate(x, from, to)).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), relocate(x, from, to))).collect()),
        other => other.clone(),
    }
}

/// An incremental sha1 over labelled parts (each part's length goes in first: no two part lists hash alike).
#[derive(Default)]
pub(crate) struct Digest(sha1_smol::Sha1);

impl Digest {
    pub(crate) fn part(&mut self, label: &str, data: &[u8]) -> &mut Self {
        self.0.update(format!("{label}:{}:", data.len()).as_bytes());
        self.0.update(data);
        self
    }

    pub(crate) fn hex(&self) -> String {
        self.0.digest().to_string()
    }
}

/// A JSON value as a key part: objects with their keys sorted, at every level. The host builds config objects as
/// Bit's aspects load, asynchronously: the same config can come with its keys in another order.
pub(crate) fn canonical_json(v: &Value) -> String {
    fn sorted(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                Value::Object(keys.into_iter().map(|k| (k.clone(), sorted(&m[k]))).collect())
            }
            Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(v).to_string()
}

/// A dir's files (relative paths with `/`, their content's sha1), not following links, without any `node_modules`.
pub(crate) fn tree(dir: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(kind) = e.file_type() else { continue };
            let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if kind.is_dir() {
                if name != "node_modules" {
                    walk(&e.path(), &r, out);
                }
            } else if kind.is_file() {
                out.push((r, e.path()));
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, "", &mut files);
    files.into_par_iter().filter_map(|(r, p)| std::fs::read(&p).ok().map(|b| (r, crate::hash::sha1_hex(&b)))).collect()
}

/// A link file legacy's preview writes (`preview-<timestamp>.js` in a dist, an env's `compositions-…`/`overview-…`:
/// PreviewMain.writeLinkContents) is named for the process that wrote it - a component built in an earlier env of
/// the same build has them, under a new name each build: as an input its name is `<prefix>-<ts>.js`, its content
/// stays in.
fn stamp_free(rel: &str) -> std::borrow::Cow<'_, str> {
    let (dir, name) = rel.rsplit_once('/').map(|(d, n)| (Some(d), n)).unwrap_or((None, rel));
    let (stem, ext) = match name.strip_suffix(".js.map") {
        Some(s) => (s, ".js.map"),
        None => match name.strip_suffix(".js") {
            Some(s) => (s, ".js"),
            None => return rel.into(),
        },
    };
    let Some((prefix, ts)) = stem.rsplit_once('-') else { return rel.into() };
    if ts.len() < 12 || !ts.bytes().all(|b| b.is_ascii_digit()) || prefix.is_empty() {
        return rel.into();
    }
    match dir {
        Some(d) => format!("{d}/{prefix}-<ts>{ext}").into(),
        None => format!("{prefix}-<ts>{ext}").into(),
    }
}

/// The symbolic links under a dir (relative paths with `/`), without any `node_modules`: what [`tree`] can't see. A
/// task that made or removed one (its output a link) isn't cached - an entry keeps files only.
fn links(dir: &Path) -> BTreeSet<String> {
    fn walk(dir: &Path, rel: &str, out: &mut BTreeSet<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(kind) = e.file_type() else { continue };
            let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if kind.is_symlink() {
                out.insert(r);
            } else if kind.is_dir() && name != "node_modules" {
                walk(&e.path(), &r, out);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(dir, "", &mut out);
    out
}

/// The packages a `node_modules` resolves (its top-level entries and a scope's, `@x/y`): each one's link target, a
/// real dir as `dir:<its package.json version>` (an npm or yarn install's copy: its path has no version; dot entries
/// - `.bin`, `.cache`, the store - left out). What [`tree`] leaves out of a capsule
/// and of the capsules root: which copy of a package each resolves (a store copy's path has its version, as a
/// package the build root fetched has), as the build linked them for its components (the root's `@types` packages
/// deduped over the build's components, each capsule's own versions).
///
/// A link into the capsules root (`roots`: its forms) outside any `node_modules` is a workspace component's capsule -
/// the graph keys it, and which capsule it is depends on what the build builds: left out. A link elsewhere outside a
/// `node_modules` (a workspace dir, a `link:` dependency) and a store node of a `file:` or `link:` dependency (its
/// copy isn't a version's) count by their files. A real dir counts by its files too when nothing pins its version
/// (`trust_real_dirs` false: the workspace has no lockfile).
///
/// A package the build root fetched or made, in its `.bitx-packages` - fetched `<name>@<version>`, or a copy made to
/// bind a package to the build's type libraries, `<name>@<version>+types<tag>` - counts by its name and version, and
/// a made copy by what its own `node_modules` resolves too, in turn: which copies of the type libraries it's bound to
/// (what its tag stands for, by what it is rather than by how the build named it).
fn resolved_packages(nm: &Path, roots: &[String], trust_real_dirs: bool) -> Vec<(String, String)> {
    resolved_packages_at(nm, roots, trust_real_dirs, 0)
}

fn resolved_packages_at(nm: &Path, roots: &[String], trust_real_dirs: bool, depth: usize) -> Vec<(String, String)> {
    let content = |dir: &Path| tree_digest(&tree(dir), None);
    let resolve = |at: &Path, target: &str| -> PathBuf {
        let joined = at.parent().unwrap_or(at).join(target);
        let mut out = PathBuf::new();
        for c in joined.components() {
            match c {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                c => out.push(c),
            }
        }
        out
    };
    let mut out = Vec::new();
    for (name, target) in package_entries(nm) {
        let Some(link) = target.strip_prefix("link:") else {
            let version = target.strip_prefix("dir:").unwrap_or_default();
            out.push((name.clone(), if trust_real_dirs { format!("dir:{version}") } else { format!("dir:{version}:{}", content(&nm.join(&name))) }));
            continue;
        };
        let abs = resolve(&nm.join(&name), link);
        let parts: Vec<String> = abs.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
        let in_store = parts.iter().any(|p| p == "node_modules");
        let local_node = parts.iter().position(|p| p == ".pnpm").and_then(|i| parts.get(i + 1)).is_some_and(|n| n.starts_with("file+") || n.starts_with("link+") || n.contains("@file+") || n.contains("@link+"));
        if !in_store {
            // (by its path's parts: any form of the root - Windows' `\\?\`, `\` - and its case there)
            let packages = |p: &String| if cfg!(windows) { p.eq_ignore_ascii_case(crate::build_pipeline::PACKAGES_DIR) } else { p == crate::build_pipeline::PACKAGES_DIR };
            if let Some(i) = parts.iter().position(packages) {
                out.push((name, build_root_package(&abs, &parts[i + 1..], roots, trust_real_dirs, depth)));
                continue;
            }
        }
        if !in_store && roots.iter().any(|r| under_root(&abs.to_string_lossy(), r)) {
            continue;
        }
        if !in_store || local_node {
            out.push((name, format!("{link} files:{}", content(&abs))));
        } else {
            out.push((name, link.to_string()));
        }
    }
    out
}

/// [`resolved_packages`]' key of a package in the build root's `.bitx-packages` (`at`; `rel`: its path's parts in
/// there): `packages:<name>@<version>` without a made copy's `+types<tag>` - its files' digest too when its name has
/// no version (a made copy of one that isn't semver) - and what its own `node_modules` resolves, these keys in turn.
fn build_root_package(at: &Path, rel: &[String], roots: &[String], trust_real_dirs: bool, depth: usize) -> String {
    let joined = rel.join("/");
    let id = match joined.rsplit_once("+types") {
        Some((id, tag)) if !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric()) => id,
        _ => joined.as_str(),
    };
    let versioned = id.rsplit('/').next().is_some_and(|last| last.find('@').is_some_and(|i| i > 0));
    let mut key = format!("packages:{id}");
    if !versioned {
        key.push_str(&format!(" files:{}", tree_digest(&tree(at), None)));
    }
    // (a made copy's dependencies are store copies or other made copies, never itself: a cycle is linked as it is -
    // the bound bounds a broken tree)
    if depth < 16 {
        let deps: Vec<String> = resolved_packages_at(&at.join("node_modules"), roots, trust_real_dirs, depth + 1).into_iter().map(|(n, t)| format!("{n} {t}")).collect();
        if !deps.is_empty() {
            key.push_str(&format!(" bound:[{}]", deps.join("; ")));
        }
    }
    key
}

/// Whether the path `p` is the dir `root` or under it, whichever separator either has and with Windows' verbatim
/// prefix (`\\?\`, which `canonicalize` and a junction's target have) or without - on Windows a sibling capsule's
/// link (a junction to `\\?\C:\…\capsules\comp2`) is under the capsules root `C:\…\capsules` too.
fn under_root(p: &str, root: &str) -> bool {
    let plain = |s: &str| {
        let s = s.strip_prefix(r"\\?\UNC\").map(|r| format!(r"\\{r}")).unwrap_or_else(|| s.strip_prefix(r"\\?\").unwrap_or(s).to_string());
        let s = s.replace('\\', "/");
        let s = s.trim_end_matches('/').to_string();
        if cfg!(windows) { s.to_ascii_lowercase() } else { s }
    };
    let (p, root) = (plain(p), plain(root));
    !root.is_empty() && (p == root || p.starts_with(&format!("{root}/")))
}

/// A `node_modules`' top-level entries and a scope's (`@x/y`), sorted: a link as `link:<its target>`, a real dir as
/// `dir:<its package.json version>` (dot entries - `.bin`, `.cache`, the store - and Bit's `@teambit/_local` left out).
fn package_entries(nm: &Path) -> Vec<(String, String)> {
    fn entries(dir: &Path, prefix: &str, out: &mut Vec<(String, String)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = e.file_type() else { continue };
            let full = format!("{prefix}{name}");
            // (Bit's own link dir for loading the workspace's aspects in its process - made by the first build that
            // loads them - no component's code imports)
            if full == "@teambit/_local" {
                continue;
            }
            if kind.is_symlink() {
                let target = std::fs::read_link(e.path()).map(|t| t.to_string_lossy().to_string()).unwrap_or_default();
                out.push((full, format!("link:{target}")));
            } else if kind.is_dir() && prefix.is_empty() && name.starts_with('@') {
                entries(&e.path(), &format!("{name}/"), out);
            } else if kind.is_dir() {
                let version = std::fs::read(e.path().join("package.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .and_then(|p| p["version"].as_str().map(str::to_string))
                    .unwrap_or_default();
                out.push((full, format!("dir:{version}")));
            }
        }
    }
    let mut out = Vec::new();
    entries(nm, "", &mut out);
    out.sort();
    out
}

/// [`resolved_packages`] as a key part: as they are, and path-independent (the capsules root and the workspace in
/// the link targets as placeholders).
fn resolved_digests(nm: &Path, roots: &[String], ws_root: &Path, trust_real_dirs: bool) -> [String; 2] {
    let lines: Vec<String> = resolved_packages(nm, roots, trust_real_dirs).into_iter().map(|(n, t)| format!("{n} {t}")).collect();
    let text = lines.join("\n");
    let relocated = roots.iter().filter(|r| !r.is_empty()).fold(text.clone(), |t, r| t.replace(r.as_str(), CAPSULES_ROOT));
    let relocated = if ws_root.as_os_str().is_empty() { relocated } else { without_workspace_path(&relocated, ws_root) };
    let digests = [crate::hash::sha1_hex(text.as_bytes()), crate::hash::sha1_hex(relocated.as_bytes())];
    if let Some(dump) = std::env::var_os("BITX_TASK_CACHE_DUMP") {
        // (each state of a node_modules a file of its own: two builds' differ in their names)
        let _ = std::fs::create_dir_all(&dump);
        let _ = std::fs::write(Path::new(&dump).join(format!("packages-{}-{}.txt", slug(&nm.to_string_lossy()), &digests[0][..12])), &text);
    }
    digests
}

/// The digest of a tree's files as a task's input, `skip`: a top-level dir left out.
pub(crate) fn tree_digest(files: &BTreeMap<String, String>, skip: Option<&str>) -> String {
    let mut d = Digest::default();
    let mut inputs: Vec<(std::borrow::Cow<'_, str>, &String)> = files.iter().filter(|(rel, _)| !skip.is_some_and(|s| rel.split('/').next() == Some(s))).map(|(rel, h)| (stamp_free(rel), h)).collect();
    inputs.sort();
    for (rel, hash) in inputs {
        d.part("f", rel.as_bytes()).part("h", hash.as_bytes());
    }
    d.hex()
}

/// A dir an env or a tool runs from: its path when it's an install's immutable copy (a `.pnpm` or bitx store dir,
/// whose path has its version), else its files' digest (a workspace component's dir, compiled in place).
pub(crate) fn code_digest(dir: &Path) -> String {
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let immutable = real.components().any(|c| c.as_os_str() == ".pnpm") || real.starts_with(crate::platform::bitx_dir());
    if immutable {
        return format!("path:{}", real.display());
    }
    format!("tree:{}:{}", real.display(), tree_digest(&tree(&real), None))
}

/// What every entry of a workspace depends on: the cache's format, the workspace's install (its lockfiles and bitx's
/// install plan - every package's version), its config, and the platform. Where the workspace is isn't (its path in
/// those files is a placeholder): a task whose output depends on it has its capsule's dir in its key.
pub(crate) fn workspace_digest(ws: &Workspace) -> Digest {
    let mut d = Digest::default();
    d.part("format", FORMAT.as_bytes()).part("os", std::env::consts::OS.as_bytes()).part("arch", std::env::consts::ARCH.as_bytes());
    let debug = std::env::var_os("BITX_TASK_CACHE_DEBUG").is_some();
    // (npm's and yarn's lockfiles too: an external package manager's install has no store whose paths name versions)
    for f in ["workspace.jsonc", "package.json", "node_modules/.pnpm/lock.yaml"].into_iter().chain(LOCKFILES) {
        let bytes = std::fs::read(ws.root.join(f)).unwrap_or_default();
        let text = without_workspace_path(&String::from_utf8_lossy(&bytes), &ws.root);
        if debug {
            crate::progress::log(&format!("task cache: workspace input {f}: {}", crate::hash::sha1_hex(text.as_bytes())));
        }
        if let Some(dump) = std::env::var_os("BITX_TASK_CACHE_DUMP") {
            let _ = std::fs::create_dir_all(&dump);
            let _ = std::fs::write(Path::new(&dump).join(format!("workspace-{}", slug(f))), &text);
        }
        d.part(f, text.as_bytes());
    }
    // (patch-package's patches, applied over an npm or yarn install after it: not in its lockfile)
    d.part("patches", tree_digest(&tree(&ws.root.join("patches")), None).as_bytes());
    // (the environment every task runs in: `env_digest`)
    d.part("env", env_digest(&ws.root).as_bytes());
    d
}

/// `text` with the workspace's path (as given and resolved) as a placeholder, in every form [`path_forms`] gives.
fn without_workspace_path(text: &str, root: &Path) -> String {
    let mut forms = vec![root.to_string_lossy().to_string()];
    if let Ok(real) = std::fs::canonicalize(root) {
        forms.push(real.to_string_lossy().to_string());
    }
    path_forms(forms).iter().fold(text.to_string(), |t, f| t.replace(f.as_str(), WORKSPACE_ROOT))
}

/// The forms paths have in a file: as is, without Windows' verbatim prefix (`canonicalize` adds it, Node's
/// `realpath` doesn't), with `/` separators, and each one escaped as in a JSON (or double-quoted YAML) string - an
/// install records the workspace's root in `.bitx-install.json` so, `C:\\ws` on Windows. Longest first, none empty.
fn path_forms(mut forms: Vec<String>) -> Vec<String> {
    for f in forms.clone() {
        if let Some(rest) = f.strip_prefix(r"\\?\UNC\") {
            forms.push(format!(r"\\{rest}"));
        } else if let Some(rest) = f.strip_prefix(r"\\?\") {
            forms.push(rest.to_string());
        }
    }
    for f in forms.clone() {
        if f.contains('\\') {
            forms.push(f.replace('\\', "/"));
        }
    }
    for f in forms.clone() {
        let quoted = serde_json::to_string(&f).unwrap_or_default();
        if let Some(escaped) = quoted.strip_prefix('"').and_then(|q| q.strip_suffix('"')).filter(|e| *e != f) {
            forms.push(escaped.to_string());
        }
    }
    forms.retain(|f| !f.is_empty());
    forms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    forms.dedup();
    forms
}

/// Entries on disk: `<root>/<task>/<component>/<key>/` with `entry.json` (the result, the files written, the files
/// removed), `files/` (the files' bytes) and `hit` (its last hit). A component keeps its
/// [`ENTRIES_PER_COMPONENT`] most recently hit entries per task; the whole cache (`gc_root`: every workspace's
/// stores) is kept under its size cap, from the least recently hit entry on, once a store that stored is dropped.
pub(crate) struct Store {
    root: PathBuf,
    gc_root: PathBuf,
    max_bytes: Option<u64>,
    stored: std::cell::Cell<bool>,
}

fn slug(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' }).collect()
}

/// An entry's last hit: its `hit` file, else when it was written.
fn last_hit(entry: &Path) -> u64 {
    std::fs::read_to_string(entry.join(HIT_FILE)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or_else(|| {
        std::fs::metadata(entry.join("entry.json")).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
    })
}

/// An entry's size: the one it recorded when stored ([`SIZE_FILE`]), else its files' (an entry an older bitx stored:
/// recorded then, so the walk is once).
fn entry_size(entry: &Path) -> u64 {
    std::fs::read_to_string(entry.join(SIZE_FILE)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or_else(|| {
        let size = dir_size(entry);
        let _ = std::fs::write(entry.join(SIZE_FILE), size.to_string());
        size
    })
}

/// The bytes of a dir's files.
fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(_) => e.metadata().map(|m| m.len()).unwrap_or(0),
            Err(_) => 0,
        })
        .sum()
}

/// The entries under `dir` (a dir with an `entry.json`), at any depth.
fn entries_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if !e.file_type().is_ok_and(|t| t.is_dir()) || e.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if e.path().join("entry.json").is_file() {
            out.push(e.path());
        } else {
            entries_under(&e.path(), out);
        }
    }
}

/// An entry's files copied beside their places in a capsule ([`Store::stage`]), not in them yet.
pub(crate) struct Staged {
    id: String,
    /// (the copy, its place)
    files: Vec<(PathBuf, PathBuf)>,
    /// the dirs the staging made, outermost first
    made: Vec<PathBuf>,
    /// the files the task removed
    removed: Vec<PathBuf>,
}

impl Staged {
    /// The copies removed, and the dirs made for them when they're empty again: the capsule as it was.
    fn undo(&self) {
        for (tmp, _) in &self.files {
            let _ = std::fs::remove_file(tmp);
        }
        for d in self.made.iter().rev() {
            let _ = std::fs::remove_dir(d);
        }
    }

    /// The copies moved into place, the task's removed files removed. Err: some were, not all (the copies not moved
    /// are removed: no staged file is left in the capsule).
    fn commit(&self) -> std::result::Result<(), String> {
        for (i, (tmp, to)) in self.files.iter().enumerate() {
            if let Err(e) = std::fs::rename(tmp, to) {
                for (left, _) in &self.files[i..] {
                    let _ = std::fs::remove_file(left);
                }
                return Err(format!("moving {} into place: {e}", to.display()));
            }
        }
        for f in &self.removed {
            match std::fs::remove_file(f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("removing {}: {e}", f.display())),
                _ => {}
            }
        }
        Ok(())
    }
}

impl Store {
    /// `gc_root`: the dir whose size the cap is on (it holds `root`).
    pub(crate) fn new(root: PathBuf, gc_root: PathBuf) -> Self {
        Store { root, gc_root, max_bytes: max_bytes(), stored: std::cell::Cell::new(false) }
    }

    fn entry_dir(&self, task: &str, id: &str, key: &str) -> PathBuf {
        self.root.join(slug(task)).join(slug(id)).join(key)
    }

    /// The entry's record (None: no entry for this key); a hit, recorded as the entry's last.
    pub(crate) fn get(&self, task: &str, id: &str, key: &str) -> Option<Value> {
        let dir = self.entry_dir(task, id, key);
        let bytes = std::fs::read(dir.join("entry.json")).ok()?;
        let record = serde_json::from_slice(&bytes).ok()?;
        let _ = std::fs::write(dir.join(HIT_FILE), now_ms().to_string());
        Some(record)
    }

    /// Whether the entry has all its files.
    pub(crate) fn complete(&self, task: &str, id: &str, key: &str, record: &Value) -> bool {
        let from = self.entry_dir(task, id, key).join("files");
        record["files"].as_array().into_iter().flatten().filter_map(Value::as_str).all(|f| from.join(f).is_file())
    }

    /// Writes the entry's files into `dir` (and removes what the task removed). False: the entry is incomplete.
    pub(crate) fn restore(&self, task: &str, id: &str, key: &str, record: &Value, dir: &Path) -> bool {
        let from = self.entry_dir(task, id, key).join("files");
        let files: Vec<&str> = record["files"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !self.complete(task, id, key, record) {
            return false;
        }
        for f in files {
            let to = dir.join(f);
            let _ = std::fs::create_dir_all(to.parent().unwrap_or(dir));
            let _ = std::fs::remove_file(&to);
            if std::fs::copy(from.join(f), &to).is_err() {
                return false;
            }
        }
        for f in record["removed"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let _ = std::fs::remove_file(dir.join(f));
        }
        true
    }

    /// Copies the entry's files beside their places in `dir` (`<file>.bitx-restore-<pid>`), each checked against the
    /// hash it was stored with: the first half of an all-or-nothing restore ([`Staged::commit`] moves them into
    /// place). An entry that can't be staged (a file missing, unreadable or not what was stored) is removed, and
    /// what was staged of it undone: None.
    pub(crate) fn stage(&self, task: &str, id: &str, key: &str, record: &Value, dir: &Path) -> Option<Staged> {
        let entry = self.entry_dir(task, id, key);
        let from = entry.join("files");
        let hashes = record["hashes"].as_object();
        let mut staged = Staged { id: id.to_string(), files: Vec::new(), made: Vec::new(), removed: Vec::new() };
        let tag = format!(".bitx-restore-{}", std::process::id());
        for f in record["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let to = dir.join(f);
            let parent = to.parent().unwrap_or(dir).to_path_buf();
            let mut missing: Vec<PathBuf> = parent.ancestors().take_while(|a| a.starts_with(dir) && !a.exists()).map(Path::to_path_buf).collect();
            missing.reverse();
            let tmp = PathBuf::from(format!("{}{tag}", to.display()));
            let copied = std::fs::create_dir_all(&parent).is_ok() && {
                staged.made.extend(missing);
                std::fs::copy(from.join(f), &tmp).is_ok()
            };
            if copied {
                staged.files.push((tmp.clone(), to));
            }
            let verified = copied && hashes.and_then(|h| h.get(f)).and_then(Value::as_str).is_none_or(|want| std::fs::read(&tmp).is_ok_and(|b| crate::hash::sha1_hex(&b) == want));
            if !verified {
                staged.undo();
                crate::progress::log(&format!("task cache {task} {id}: entry {key} can't be restored ({f}): removed"));
                let _ = std::fs::remove_dir_all(&entry);
                return None;
            }
        }
        staged.removed = record["removed"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|f| dir.join(f)).collect();
        Some(staged)
    }

    /// Stores an entry (its files read from `dir`), beside the component's other entries for the task - the least
    /// recently hit of them removed past [`ENTRIES_PER_COMPONENT`]. `hashes`: each file's sha1 as the task left it - a
    /// copy that doesn't match (a file still being written) isn't kept.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put(&self, task: &str, id: &str, key: &str, result: &Value, dir: Option<&Path>, files: &[String], removed: &[String], hashes: &serde_json::Map<String, Value>) -> Result<()> {
        let comp = self.root.join(slug(task)).join(slug(id));
        std::fs::create_dir_all(&comp)?;
        let tmp = comp.join(format!(".{key}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp)?;
        let mut size: u64 = 0;
        if let Some(dir) = dir {
            for f in files {
                let to = tmp.join("files").join(f);
                std::fs::create_dir_all(to.parent().unwrap_or(&tmp))?;
                size += std::fs::copy(dir.join(f), &to).with_context(|| format!("caching {f}"))?;
                if let Some(want) = hashes.get(f).and_then(Value::as_str) {
                    if crate::hash::sha1_hex(&std::fs::read(&to)?) != want {
                        let _ = std::fs::remove_dir_all(&tmp);
                        anyhow::bail!("{f} changed while it was cached");
                    }
                }
            }
        }
        let record = json!({ "key": key, "result": result, "files": files, "removed": removed, "hashes": hashes });
        let record = serde_json::to_vec(&record)?;
        size += record.len() as u64;
        std::fs::write(tmp.join("entry.json"), &record)?;
        std::fs::write(tmp.join(HIT_FILE), now_ms().to_string())?;
        // (its size, for the size cap: reading it beats walking every entry's files after every build)
        std::fs::write(tmp.join(SIZE_FILE), size.to_string())?;
        let _ = std::fs::remove_dir_all(comp.join(key));
        std::fs::rename(&tmp, comp.join(key))?;
        self.stored.set(true);
        // the component's entries for the task past the most recently hit ones; another process's temp dir left
        // behind (an interrupted build) once it's an hour old
        let mut kept: Vec<(u64, PathBuf)> = Vec::new();
        for e in std::fs::read_dir(&comp)?.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > 3600);
                if old {
                    let _ = std::fs::remove_dir_all(e.path());
                }
                continue;
            }
            kept.push((if name == key { u64::MAX } else { last_hit(&e.path()) }, e.path()));
        }
        kept.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, dir) in kept.into_iter().skip(ENTRIES_PER_COMPONENT) {
            let _ = std::fs::remove_dir_all(dir);
        }
        Ok(())
    }

    /// Keeps the cache dir under its size cap: the least recently hit entries removed until it fits. Returns the
    /// entries removed.
    pub(crate) fn gc(&self) -> usize {
        let Some(max) = self.max_bytes else { return 0 };
        let started = std::time::Instant::now();
        let mut entries = Vec::new();
        entries_under(&self.gc_root, &mut entries);
        let mut sized: Vec<(u64, u64, PathBuf)> = entries.into_par_iter().map(|e| (last_hit(&e), entry_size(&e), e)).collect();
        let mut total: u64 = sized.iter().map(|(_, size, _)| size).sum();
        if std::env::var_os("BITX_TASK_CACHE_DEBUG").is_some() {
            crate::progress::log(&format!("task cache: size cap check of {} entries ({} MB) in {} ms", sized.len(), total / (1024 * 1024), started.elapsed().as_millis()));
        }
        if total <= max {
            return 0;
        }
        sized.sort_by_key(|(hit, _, _)| *hit);
        let mut removed = 0;
        for (_, size, dir) in sized {
            if total <= max {
                break;
            }
            if std::fs::remove_dir_all(&dir).is_ok() {
                total = total.saturating_sub(size);
                removed += 1;
            }
        }
        crate::progress::log(&format!("task cache: {removed} least recently used entries removed (over {} MB)", max / (1024 * 1024)));
        removed
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if self.stored.get() {
            self.gc();
        }
    }
}

/// The build pipeline's side of the cache, answering the build host's `cache` messages: `lookup` (each component's
/// key, its entry when there's one, the entry's files written into the capsule) and `store` (the task's result for
/// components it ran on, with what it wrote into their capsules since the lookup).
pub struct BuildCache {
    store: Option<Store>,
    base: String,
    /// every capsule a key can have: the build's and its compile-only dependencies' (a compile, and the tasks after
    /// it, read theirs as they read a dependency's in the build)
    capsules: HashMap<String, PathBuf>,
    /// a capsule of the build's (its parent is the capsules root a path-independent result names)
    in_root: Option<PathBuf>,
    ws_root: PathBuf,
    /// the package names of the build's components (their version specs aren't a version-independent input)
    packages: BTreeSet<String>,
    /// what the capsules root's `node_modules` resolves ([`resolved_digests`]: as it is, path-independent): every
    /// capsule's packages it doesn't have itself - an `@types` package its compile takes as an implicit type library,
    /// a package it reaches without declaring it. The build decides them for its components (legacy's dedupe of the
    /// build's versions): another set of components can resolve another copy
    root_packages: [String; 2],
    /// each capsule's own `node_modules` resolved ([`resolved_digests`]), by id: the versions it gets that the root's
    /// aren't
    own_packages: HashMap<String, [String; 2]>,
    /// the capsule files the components of a lookup were keyed on (they and the capsules they reach), by task and
    /// lookup (its env and its number: two lookups of an env's task - two waves of its compile, both looked up before
    /// either is stored - each keep their own)
    inputs: HashMap<(String, String), HashMap<String, BTreeMap<String, String>>>,
    /// the lookups so far (numbering their inputs)
    lookups: u64,
    /// each missed component's key inputs at its lookup, by task: the capsules (it and those it reaches)
    keyed_on: HashMap<(String, String), Missed>,
}

/// A component a lookup missed, until the task's result for it is stored.
struct Missed {
    /// the capsules its key was computed on (it and those it reaches)
    on: BTreeSet<String>,
    /// its lookup's inputs (`BuildCache::inputs`: the env and the lookup's number)
    env: String,
    path_independent: bool,
    /// (a task keeping files) the links in its capsule at the lookup: one made or removed since isn't kept
    links: Option<BTreeSet<String>>,
    /// the dirs the task writes its output to in each capsule (a compiler's dist): their files, as they were at the
    /// lookup, are in the key - a compile-only dependency's copy holds the workspace's compile there - and the task
    /// rewriting them isn't an input changing under it
    outputs: Vec<String>,
}

/// What a build's every entry depends on besides the workspace: Bit's runtime (`bit`: its package dir), bitx
/// (`bitx`: its version and the build host's code), Node.
fn build_base(mut d: Digest, bit: &Path, node: &Path, bitx: &str) -> String {
    let bit_version = std::fs::read(bit.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v["version"].as_str().map(String::from)).unwrap_or_default();
    d.part("bit", bit.to_string_lossy().as_bytes()).part("bit-version", bit_version.as_bytes());
    d.part("bitx", bitx.as_bytes());
    d.part("node", std::fs::canonicalize(node).unwrap_or_else(|_| node.to_path_buf()).to_string_lossy().as_bytes());
    d.hex()
}

/// bitx as an input: its version and the build host's code (the tasks' wrappers: what a cached result goes through).
fn bitx_identity() -> String {
    format!("{}:{}", crate::remote::CLIENT_VERSION, crate::hash::sha1_hex(crate::build_pipeline::HOST.as_bytes()))
}

impl BuildCache {
    /// `bit`: the Bit package running the pipeline; `node`: the Node binary; `compile_only`: the dependencies outside
    /// the build compiled for their declarations.
    pub fn new(ws: &Workspace, bit: &Path, node: &Path, capsules: &[crate::build_pipeline::Capsule], compile_only: &[crate::build_pipeline::Capsule]) -> Self {
        let dir = workspace_dir(ws);
        let all: Vec<&crate::build_pipeline::Capsule> = capsules.iter().chain(compile_only).collect();
        let in_root = capsules.first().map(|c| c.dir.clone());
        // (off, none of the cache's work runs: no digests, no listings)
        let on = enabled_for(ws);
        let (root_packages, own_packages) = if on { Self::resolved(in_root.as_deref(), all.iter().map(|c| (c.id.to_string(), c.dir.as_path())), &ws.root) } else { Default::default() };
        BuildCache {
            store: on.then(|| Store::new(dir.join("build"), tasks_root())),
            base: if on { build_base(workspace_digest(ws), bit, node, &bitx_identity()) } else { String::new() },
            capsules: all.iter().map(|c| (c.id.to_string(), c.dir.clone())).collect(),
            in_root,
            ws_root: ws.root.clone(),
            packages: all.iter().map(|c| c.package.clone()).collect(),
            root_packages,
            own_packages,
            inputs: HashMap::new(),
            lookups: 0,
            keyed_on: HashMap::new(),
        }
    }

    /// What the capsules root (`in_root`'s parent) and each capsule resolve ([`resolved_digests`]): the build linked
    /// them before it starts, they stay as they are through it.
    fn resolved<'a>(in_root: Option<&Path>, capsules: impl Iterator<Item = (String, &'a Path)>, ws_root: &Path) -> ([String; 2], HashMap<String, [String; 2]>) {
        let roots = in_root.map(|d| capsules_root_of(d).1).unwrap_or_default();
        // (a real dir's version is its copy's when a lockfile pins it; else its files count)
        let trust = ws_root.as_os_str().is_empty() || LOCKFILES.iter().any(|f| ws_root.join(f).is_file());
        // (the capsules root's node_modules, and every node_modules above it up to the filesystem's root: Node and
        // TypeScript resolve a package a capsule doesn't have there, and TypeScript's automatic types - a compile
        // without `types` - include every `node_modules/@types` up the tree; those above count by their versions)
        let root = in_root
            .and_then(Path::parent)
            .map(|r| {
                // (those above that exist only: a path-independent key doesn't depend on how deep the root is)
                let parts: Vec<[String; 2]> = r.ancestors().enumerate().filter(|(i, a)| *i == 0 || a.join("node_modules").is_dir()).map(|(i, a)| resolved_digests(&a.join("node_modules"), &roots, ws_root, i > 0 || trust)).collect();
                [0, 1].map(|i| crate::hash::sha1_hex(parts.iter().map(|p| p[i].as_str()).collect::<Vec<_>>().join("\n").as_bytes()))
            })
            .unwrap_or_default();
        (root, capsules.map(|(id, dir)| (id, resolved_digests(&dir.join("node_modules"), &roots, ws_root, trust))).collect())
    }

    #[cfg(test)]
    fn for_test(store: PathBuf, capsules: HashMap<String, PathBuf>) -> Self {
        let packages = capsules.keys().map(|id| format!("@{}", id.replace('/', "."))).collect();
        let in_root = capsules.values().next().cloned();
        let (root_packages, own_packages) = Self::resolved(in_root.as_deref(), capsules.iter().map(|(id, d)| (id.clone(), d.as_path())), Path::new(""));
        BuildCache { store: Some(Store::new(store.clone(), store)), base: "test".into(), capsules, in_root, ws_root: PathBuf::new(), packages, root_packages, own_packages, inputs: HashMap::new(), lookups: 0, keyed_on: HashMap::new() }
    }

    pub fn handle(&mut self, msg: &Value) -> Value {
        let r = match msg["op"].as_str() {
            Some("lookup") => self.lookup(msg),
            Some("store") => self.put(msg),
            Some("restore") => self.restore(msg),
            // (the host's why a task isn't cached, for bitx's log)
            Some("note") => {
                crate::progress::log(&format!("task cache: {}", msg["text"].as_str().unwrap_or_default()));
                Ok(json!({}))
            }
            other => Err(anyhow::anyhow!("unknown cache op {other:?}")),
        };
        r.unwrap_or_else(|e| {
            crate::progress::log(&format!("task cache: {e:#}"));
            json!({ "error": format!("{e:#}") })
        })
    }

    /// The `restore` op: the entries a `deferRestore` lookup found (`components`: each one's id and key), their
    /// files written into the capsules, all of them or none: every entry's files are staged first ([`Store::stage`]),
    /// then moved into place. By id: `done`; `missed` (nothing of it was written - an entry couldn't be staged, and that
    /// one is removed: the task runs on them all; or another one's move failed before its own); `broken: <why>` (its
    /// move failed: the capsule holds part of it, no staged copy left).
    fn restore(&mut self, msg: &Value) -> Result<Value> {
        let Some(store) = &self.store else { return Ok(json!({ "off": true })) };
        let task = Self::task_of(msg);
        let wanted: Vec<(&str, &str)> = msg["components"].as_array().into_iter().flatten().filter_map(|c| Some((c["id"].as_str()?, c["key"].as_str()?))).collect();
        let mut staged: Vec<Staged> = Vec::new();
        for (id, key) in &wanted {
            // (read again: the lookup found the entry, it may have gone since - another build's GC)
            let one = self.capsules.get(*id).and_then(|dir| store.get(&task, id, key).and_then(|rec| store.stage(&task, id, key, &rec, dir)));
            match one {
                Some(s) => staged.push(s),
                None => {
                    for s in &staged {
                        s.undo();
                    }
                    return Ok(json!({ "restored": wanted.iter().map(|(id, _)| (id.to_string(), json!("missed"))).collect::<serde_json::Map<_, _>>() }));
                }
            }
        }
        let mut out = serde_json::Map::new();
        let mut failed: Option<String> = None;
        for s in &staged {
            // (one whose files weren't written yet: nothing of it is in its capsule - the task runs on it)
            if let Some(why) = &failed {
                s.undo();
                crate::progress::log(&format!("task cache {task} {}: not restored: another component's restore failed ({why})", s.id));
                out.insert(s.id.clone(), json!("missed"));
                continue;
            }
            match s.commit() {
                Ok(()) => {
                    out.insert(s.id.clone(), json!("done"));
                }
                Err(why) => {
                    crate::progress::log(&format!("task cache {task} {}: restored in part: {why}", s.id));
                    out.insert(s.id.clone(), json!(format!("broken: {why}")));
                    failed = Some(why);
                }
            }
        }
        Ok(json!({ "restored": out }))
    }

    fn task_of(msg: &Value) -> String {
        format!("{}:{}", msg["task"]["aspectId"].as_str().unwrap_or_default(), msg["task"]["name"].as_str().unwrap_or_default())
    }

    fn lookup(&mut self, msg: &Value) -> Result<Value> {
        let Some(store) = &self.store else { return Ok(json!({ "off": true })) };
        let task = Self::task_of(msg);
        let with_files = msg["files"] == true;
        let together = msg["together"] == true;
        // (the files of a hit written later, by a `restore` op - the host decides first which hits it takes: a
        // compile's every entry of an env must hit, and its hits are written once the wave's misses compiled)
        let defer_restore = msg["deferRestore"] == true;
        // what the task's output doesn't depend on (the host knows the task): the versions in package.json, the
        // capsule's absolute dir
        let version_independent = msg["versionIndependent"] == true;
        let path_independent = msg["pathIndependent"] == true;
        let env = msg["env"].as_str().unwrap_or_default().to_string();
        // the task's inputs every component shares: the env (its id, its code) and what the host adds
        let mut d = Digest::default();
        d.part("base", self.base.as_bytes()).part("task", task.as_bytes()).part("env", env.as_bytes());
        d.part("mode", format!("versions:{}, path:{}", !version_independent, !path_independent).as_bytes());
        // (an env whose code the host couldn't find: nothing it ran is known - not cached)
        let Some(env_dir) = msg["envDir"].as_str().filter(|d| !d.is_empty()) else {
            crate::progress::log(&format!("task cache {task}: not cached: the env's code dir is unknown ({env})"));
            return Ok(json!({ "off": true }));
        };
        // (an env in the workspace is hashed at its path: path-independent, at the workspace's)
        let code = code_digest(Path::new(env_dir));
        let code = if path_independent { without_workspace_path(&code, &self.ws_root) } else { code };
        d.part("env-code", code.as_bytes());
        // the workspace components' dirs the env's code loads (a workspace env it extends, a transformer it imports):
        // their files as the env's own
        for dir in msg["envCodeDirs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let code = code_digest(Path::new(dir));
            let code = if path_independent { without_workspace_path(&code, &self.ws_root) } else { code };
            d.part("env-code-dir", code.as_bytes());
        }
        // the packages the capsules root resolves for every capsule (`@types` deduped over the build's components)
        d.part("root-packages", self.root_packages[usize::from(path_independent)].as_bytes());
        // (path-independent: the capsules root and the workspace in the host's part - a linter's or a tester's config
        // naming a file in them - as placeholders)
        let roots = self.in_root.as_ref().map(|dir| capsules_root_of(dir).1).filter(|_| path_independent).unwrap_or_default();
        let extra = canonical_json(&relocate(&msg["extra"], &roots, CAPSULES_ROOT));
        let extra = if path_independent { without_workspace_path(&extra, &self.ws_root) } else { extra };
        d.part("extra", extra.as_bytes());
        let shared = d.hex();
        let debug = std::env::var_os("BITX_TASK_CACHE_DEBUG").is_some();
        if debug {
            crate::progress::log(&format!("task cache {task}: shared {shared} (base {}, env {}, extra {})", self.base, msg["env"], msg["extra"]));
        }
        // the build's dependency graph (in-build ids), each component's closure of it
        let graph: HashMap<String, Vec<String>> = msg["graph"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()))
            .collect();
        let components: Vec<&Value> = msg["components"].as_array().into_iter().flatten().collect();
        let ids: Vec<String> = components.iter().filter_map(|c| c["id"].as_str().map(String::from)).collect();
        let closure = |id: &str| -> BTreeSet<String> {
            let mut seen = BTreeSet::new();
            let mut stack: Vec<String> = graph.get(id).cloned().unwrap_or_default();
            while let Some(n) = stack.pop() {
                if n != id && seen.insert(n.clone()) {
                    stack.extend(graph.get(&n).cloned().unwrap_or_default());
                }
            }
            seen
        };
        let closures: HashMap<String, BTreeSet<String>> = ids.iter().map(|id| (id.clone(), closure(id))).collect();
        // every capsule involved, hashed once
        let mut involved: BTreeSet<String> = ids.iter().cloned().collect();
        involved.extend(closures.values().flatten().cloned());
        let trees: HashMap<String, BTreeMap<String, String>> = involved.par_iter().filter_map(|id| Some((id.clone(), tree(self.capsules.get(id)?)))).collect();
        // (version-independent: each capsule's package.json as its version-free form)
        let version_free = |id: &String, t: &BTreeMap<String, String>| -> BTreeMap<String, String> {
            let mut t = t.clone();
            if t.contains_key("package.json") {
                let bytes = self.capsules.get(id).and_then(|d| std::fs::read(d.join("package.json")).ok()).unwrap_or_default();
                let free = version_free_package_json(&bytes, &self.packages).unwrap_or_else(|| String::from_utf8_lossy(&bytes).to_string());
                t.insert("package.json".into(), crate::hash::sha1_hex(free.as_bytes()));
            }
            t
        };
        let digests: HashMap<&String, String> = trees.iter().map(|(id, t)| (id, if version_independent { tree_digest(&version_free(id, t), Some(ARTIFACTS_DIR)) } else { tree_digest(t, Some(ARTIFACTS_DIR)) })).collect();
        let mut keyed: Vec<(String, PathBuf, String)> = Vec::new();
        for c in components {
            let Some(id) = c["id"].as_str() else { continue };
            let Some(dir) = self.capsules.get(id) else { continue };
            let Some(own) = digests.get(&id.to_string()) else { continue };
            let mut k = Digest::default();
            k.part("shared", shared.as_bytes()).part("id", id.as_bytes());
            if !path_independent {
                k.part("dir", dir.to_string_lossy().as_bytes());
            }
            k.part("tree", own.as_bytes());
            let resolved = |n: &str| self.own_packages.get(n).map(|p| p[usize::from(path_independent)].as_str()).unwrap_or("");
            k.part("own-packages", resolved(id).as_bytes());
            k.part("config", canonical_json(&c["config"]).as_bytes());
            for dep in &closures[id] {
                k.part("dep", dep.as_bytes()).part("dep-tree", digests.get(dep).map(String::as_str).unwrap_or("outside the build").as_bytes());
                k.part("dep-packages", resolved(dep).as_bytes());
            }
            if let Some(dump) = std::env::var_os("BITX_TASK_CACHE_DUMP") {
                // every input file of the key, for comparing two builds' keys
                let mut lines = vec![format!("shared {shared}"), format!("config {}", c["config"]), format!("root-packages {}", self.root_packages[usize::from(path_independent)])];
                for n in std::iter::once(&id.to_string()).chain(closures[id].iter()) {
                    lines.push(format!("{n} own-packages {}", resolved(n)));
                    for (rel, h) in trees.get(n).into_iter().flatten() {
                        lines.push(format!("{n} {rel} {h}"));
                    }
                }
                let _ = std::fs::create_dir_all(&dump);
                let _ = std::fs::write(Path::new(&dump).join(format!("{}.txt", slug(&format!("{task}-{id}")))), lines.join("\n"));
            }
            if debug {
                crate::progress::log(&format!("task cache {task} {id}: key {} (tree {own}, {} deps)", k.hex(), closures[id].len()));
            }
            keyed.push((id.to_string(), dir.clone(), k.hex()));
        }
        // a task whose output for a component depends on the others it runs with (a bundler's compilation: which
        // exports it mangles, its chunks) is cached as a whole: every component's key has the set's, and it's reused
        // only when every component is
        if together {
            let mut set = Digest::default();
            let mut sorted: Vec<&(String, PathBuf, String)> = keyed.iter().collect();
            sorted.sort();
            for (id, _, key) in sorted {
                set.part(id, key.as_bytes());
            }
            let set = set.hex();
            for (_, _, key) in keyed.iter_mut() {
                *key = Digest::default().part("component", key.as_bytes()).part("set", set.as_bytes()).hex();
            }
        }
        // (this lookup's own: `Missed::env` names it)
        let snapshot = format!("{env}#{}", self.lookups);
        self.lookups += 1;
        self.inputs.insert((task.clone(), snapshot.clone()), trees);
        let records: Vec<Option<Value>> = keyed.iter().map(|(id, _, key)| store.get(&task, id, key).filter(|rec| !with_files || store.complete(&task, id, key, rec))).collect();
        let all = records.iter().all(Option::is_some);
        let mut entries = serde_json::Map::new();
        let (mut hits, total) = (0, keyed.len());
        for ((id, dir, key), rec) in keyed.iter().zip(records) {
            let rec = rec.filter(|_| all || !together).filter(|rec| !with_files || defer_restore || store.restore(&task, id, key, rec, dir));
            match rec {
                Some(rec) => {
                    hits += 1;
                    // (a path-independent result made in another capsules root: this build's in its place)
                    let result = if path_independent { relocate(&rec["result"], &[CAPSULES_ROOT.to_string()], &capsules_root_of(dir).0) } else { rec["result"].clone() };
                    entries.insert(id.clone(), json!({ "key": key, "hit": true, "result": result }));
                }
                None => {
                    let mut on = closures.get(id).cloned().unwrap_or_default();
                    on.insert(id.clone());
                    let links = with_files.then(|| links(dir));
                    let outputs = msg["outputDirs"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|d| !d.is_empty() && !d.starts_with('.') && !d.contains("..")).map(|d| d.trim_end_matches('/').to_string()).collect();
                    self.keyed_on.insert((task.clone(), id.clone()), Missed { on, env: snapshot.clone(), path_independent, links, outputs });
                    entries.insert(id.clone(), json!({ "key": key, "hit": false }));
                }
            }
        }
        if !self.keyed_on.iter().any(|((t, _), m)| *t == task && m.env == snapshot) {
            self.inputs.remove(&(task.clone(), snapshot));
        }
        crate::progress::log(&format!("task cache {task}: {hits} of {total} components reused"));
        Ok(json!({ "entries": entries }))
    }

    fn put(&mut self, msg: &Value) -> Result<Value> {
        let Some(store) = &self.store else { return Ok(json!({ "off": true })) };
        let task = Self::task_of(msg);
        let with_files = msg["files"] == true;
        let mut stored = 0;
        // the capsules as the task left them, read once
        let mut now: HashMap<String, BTreeMap<String, String>> = HashMap::new();
        for c in msg["components"].as_array().into_iter().flatten() {
            let (Some(id), Some(key)) = (c["id"].as_str(), c["key"].as_str()) else { continue };
            let Some(dir) = self.capsules.get(id) else { continue };
            let Some(Missed { on, env, path_independent, links: links_before, outputs }) = self.keyed_on.remove(&(task.clone(), id.to_string())) else { continue };
            if with_files && links_before.as_ref().is_some_and(|before| *before != links(dir)) {
                crate::progress::log(&format!("task cache {task} {id}: not stored: the task made or removed a link in its capsule"));
                continue;
            }
            let Some(inputs) = self.inputs.get(&(task.clone(), env.clone())) else { continue };
            for n in &on {
                if !now.contains_key(n) {
                    if let Some(d) = self.capsules.get(n) {
                        now.insert(n.clone(), tree(d));
                    }
                }
            }
            // what the key was computed on must be what the task ran on: a file of its inputs that changed since the
            // lookup (still being written then, or the task's own change of an input) leaves the key unreliable -
            // the result isn't kept. (The task's new files and other tasks' artifacts aren't inputs; nor is what it
            // rewrites in its output dirs: their files as they were before it ran are in the key.)
            let output = |rel: &str| outputs.iter().any(|o| rel.strip_prefix(o.as_str()).is_some_and(|r| r.starts_with('/')));
            let changed = on.iter().find_map(|n| {
                let (before, after) = (inputs.get(n)?, now.get(n)?);
                before.iter().find(|(rel, hash)| rel.split('/').next() != Some(ARTIFACTS_DIR) && !output(rel) && after.get(*rel) != Some(*hash)).map(|(rel, _)| format!("{n}: {rel}"))
            });
            if let Some(what) = changed {
                crate::progress::log(&format!("task cache {task} {id}: not stored: an input changed while the task ran ({what})"));
                continue;
            }
            let (mut files, mut removed) = (Vec::new(), Vec::new());
            let mut hashes = serde_json::Map::new();
            if with_files {
                let (Some(before), Some(after)) = (inputs.get(id), now.get(id)) else { continue };
                files = after.iter().filter(|(rel, hash)| before.get(*rel) != Some(*hash)).map(|(rel, _)| rel.clone()).collect();
                removed = before.keys().filter(|rel| !after.contains_key(*rel)).cloned().collect();
                hashes = files.iter().map(|f| (f.clone(), json!(after[f]))).collect();
            }
            // (a path-independent result keeps the capsules root it mentions as a placeholder)
            let result = if path_independent { relocate(&c["result"], &capsules_root_of(dir).1, CAPSULES_ROOT) } else { c["result"].clone() };
            match store.put(&task, id, key, &result, with_files.then_some(dir.as_path()), &files, &removed, &hashes) {
                Ok(()) => stored += 1,
                Err(e) => crate::progress::log(&format!("task cache {task} {id}: not stored: {e:#}")),
            }
        }
        // a lookup's inputs no missed component waits on any more
        let waiting: BTreeSet<(String, String)> = self.keyed_on.iter().map(|((t, _), m)| (t.clone(), m.env.clone())).collect();
        self.inputs.retain(|k, _| waiting.contains(k));
        Ok(json!({ "stored": stored }))
    }
}

/// A capsule's capsules root (its parent): as this build names it, and every form a result, a key's extra or a link
/// target can have it in (its path as given and resolved, in each of [`path_forms`]' forms, longest first).
fn capsules_root_of(capsule: &Path) -> (String, Vec<String>) {
    let root = capsule.parent().unwrap_or(capsule);
    let given = root.to_string_lossy().to_string();
    let mut forms = vec![given.clone()];
    if let Ok(real) = std::fs::canonicalize(root) {
        forms.push(real.to_string_lossy().to_string());
    }
    (given, path_forms(forms))
}

/// A config file a linter (or the TypeScript program a type-aware one builds) looks up from a component's dir to the
/// workspace root.
fn is_tool_config(name: &str) -> bool {
    const PREFIXES: [&str; 9] = [".eslint", "eslint.config", ".oxlint", "oxlint", "tsconfig", "jsconfig", ".prettier", "prettier.config", "biome"];
    name == "package.json" || name == ".editorconfig" || name == ".browserslistrc" || PREFIXES.iter().any(|p| name.starts_with(p))
}

/// `bitx lint`'s results kept per component: its key is the component's dir (every file but node_modules: its
/// files and the config files written into it) and its package's (a workspace component's compiled files), the
/// config files in the dirs above it, the same for every workspace component it depends on (transitively: what a
/// type-aware rule reads), the env (its id, version and code), the workspace's install (the linter's plugins) and
/// config. `--fix` is never cached.
pub struct LintCache {
    store: Store,
    base: Digest,
    root: PathBuf,
    /// id → root dir, every workspace component
    dirs: HashMap<String, String>,
    /// id → its workspace component dependencies (status's), read on first use
    deps: Option<HashMap<String, Vec<String>>>,
    digests: HashMap<String, String>,
    configs: HashMap<String, String>,
}

impl LintCache {
    /// None: the cache is off.
    pub fn new(ws: &Workspace) -> Option<Self> {
        if !enabled_for(ws) {
            return None;
        }
        let bitmap = ws.bitmap().ok()?;
        Some(LintCache {
            store: Store::new(workspace_dir(ws).join("lint"), tasks_root()),
            base: workspace_digest(ws),
            root: ws.root.clone(),
            dirs: bitmap.entries.iter().map(|e| (e.id().to_string(), e.root_dir().to_string())).collect(),
            deps: None,
            digests: HashMap::new(),
            configs: HashMap::new(),
        })
    }

    fn deps(&mut self, ws: &Workspace) -> &HashMap<String, Vec<String>> {
        if self.deps.is_none() {
            let st = crate::status::status(ws);
            let dirs = &self.dirs;
            let map = match st {
                Ok(st) => st.components.iter().map(|c| (c.id.to_string(), c.issues.ordered.components.iter().map(|d| d.id.to_string()).filter(|d| dirs.contains_key(d)).collect())).collect(),
                Err(e) => {
                    crate::progress::log(&format!("lint cache: no dependencies ({e:#}): every component depends on every other"));
                    let all: Vec<String> = dirs.keys().cloned().collect();
                    dirs.keys().map(|k| (k.clone(), all.clone())).collect()
                }
            };
            self.deps = Some(map);
        }
        self.deps.as_ref().unwrap()
    }

    /// A workspace component's own digest: its dir and its package's dir.
    fn digest(&mut self, id: &str) -> String {
        if let Some(d) = self.digests.get(id) {
            return d.clone();
        }
        let dir = self.dirs.get(id).cloned().unwrap_or_default();
        let pkg = crate::deps::detect::component_package_name(&crate::models::ComponentId::parse_scoped(id).0);
        let (own, package) = rayon::join(|| tree_digest(&tree(&self.root.join(&dir)), None), || tree_digest(&tree(&self.root.join("node_modules").join(&pkg)), None));
        let d = format!("{own}:{package}");
        self.digests.insert(id.to_string(), d.clone());
        d
    }

    /// The config files of the dirs from the workspace root down to `dir`'s parent.
    fn configs(&mut self, dir: &str) -> String {
        let parent = Path::new(dir).parent().map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        if let Some(c) = self.configs.get(&parent) {
            return c.clone();
        }
        let mut d = Digest::default();
        let mut at = self.root.clone();
        let mut levels = vec![at.clone()];
        for part in parent.split('/').filter(|p| !p.is_empty()) {
            at = at.join(part);
            levels.push(at.clone());
        }
        for level in levels {
            let mut names: Vec<String> = std::fs::read_dir(&level).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| is_tool_config(n)).collect();
            names.sort();
            for n in names {
                d.part("config", level.join(&n).to_string_lossy().as_bytes()).part("content", &std::fs::read(level.join(&n)).unwrap_or_default());
            }
        }
        let c = d.hex();
        self.configs.insert(parent, c.clone());
        c
    }

    /// A component's key; `env`: what the env host loads the env from (its id, version, main and dirs).
    pub fn key(&mut self, ws: &Workspace, id: &str, env: &Value) -> String {
        let mut closure = BTreeSet::new();
        let mut stack: Vec<String> = self.deps(ws).get(id).cloned().unwrap_or_default();
        while let Some(n) = stack.pop() {
            if n != id && closure.insert(n.clone()) {
                stack.extend(self.deps(ws).get(&n).cloned().unwrap_or_default());
            }
        }
        let mut d = Digest::default();
        d.part("base", self.base.hex().as_bytes()).part("tool", b"lint").part("env", env.to_string().as_bytes());
        for k in ["envMain", "coreReactDir", "aspectEnvDir"] {
            if let Some(p) = env[k].as_str().filter(|p| !p.is_empty()) {
                let p = Path::new(p);
                // (an env's main is in its package's dist: the package is the env's code)
                let code = if k == "envMain" { p.ancestors().find(|a| a.join("package.json").is_file()).unwrap_or(p) } else { p };
                d.part(k, code_digest(code).as_bytes());
            }
        }
        let dir = self.dirs.get(id).cloned().unwrap_or_default();
        d.part("id", id.as_bytes()).part("own", self.digest(id).as_bytes()).part("configs", self.configs(&dir).as_bytes());
        for dep in closure {
            d.part("dep", dep.as_bytes()).part("dep-digest", self.digest(&dep).as_bytes());
        }
        d.hex()
    }

    pub fn get(&self, id: &str, key: &str) -> Option<Value> {
        self.store.get("lint", id, key).map(|r| r["result"].clone())
    }

    pub fn put(&self, id: &str, key: &str, result: &Value) {
        if let Err(e) = self.store.put("lint", id, key, result, None, &[], &[], &serde_json::Map::new()) {
            crate::progress::log(&format!("lint cache {id}: not stored: {e:#}"));
        }
    }
}

/// A linter's totals over its components' results, as its own are (`legacy`: each component's result): a count is
/// the sum of the components' counts, a `totalComponentsWith<X>` the number of components with a `total<X>`.
pub fn lint_totals<'a>(rows: impl Iterator<Item = &'a Value> + Clone, keys: &[String]) -> serde_json::Map<String, Value> {
    keys.iter()
        .map(|k| {
            let n: u64 = match k.strip_prefix("totalComponentsWith") {
                Some(rest) => rows.clone().filter(|r| r[format!("total{rest}")].as_u64().unwrap_or(0) > 0).count() as u64,
                None => rows.clone().map(|r| r[k].as_u64().unwrap_or(0)).sum(),
            };
            (k.clone(), json!(n))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The env's code dir of the tests' lookups (none: its digest is an empty tree's).
    const TEST_ENV_DIR: &str = "/nonexistent/bitx-test-env";

    fn test_store(tmp: &Path, max_bytes: Option<u64>) -> Store {
        Store { root: tmp.join("store/build"), gc_root: tmp.join("store"), max_bytes, stored: std::cell::Cell::new(false) }
    }

    #[test]
    fn per_run_and_per_session_variables_are_left_out_of_the_key_and_what_selects_a_tool_isnt() {
        for v in [
            "CLAUDE_CODE_SESSION_ID", "STARSHIP_SESSION_KEY", "SECURITYSESSIONID", "HOSTNAME", "TMPDIR", "FNM_MULTISHELL_PATH", "__MISE_DIFF", "DIRENV_DIFF",
            "COMMAND_MODE", "EDITOR", "VISUAL", "GIT_ASKPASS", "LESS", "LESSOPEN", "LOGNAME", "USER", "MallocNanoZone", "MallocStackLogging", "PAGER", "MANPATH",
            "GITHUB_TOKEN", "NPM_TOKEN", "CI_JOB_JWT_V2", "DB_PASSWORD", "AWS_SECRET_ACCESS_KEY", "AWS_ACCESS_KEY_ID", "CI_REPOSITORY_URL", "GITHUB_REF_NAME",
            "CI_COMMIT_REF_NAME", "BITBUCKET_PIPELINE_UUID", "BUILD_SOURCEBRANCH", "CI_MERGE_REQUEST_IID", "ZELLIJ_SESSION_NAME", "WEZTERM_PANE",
        ] {
            assert!(volatile_env(v), "{v} is keyed");
        }
        for v in ["PATH", "NODE_OPTIONS", "NODE_ENV", "TZ", "LANG", "BROWSERSLIST_ENV", "BABEL_ENV", "NVM_BIN", "FNM_DIR", "CI", "GITHUB_EVENT_NAME", "CI_COMMIT_TAG"] {
            assert!(!volatile_env(v), "{v} isn't keyed");
        }
    }

    /// Sets an entry's last hit (the tests' clock: a hit in the same millisecond as another isn't ordered).
    fn hit_at(store: &Store, id: &str, key: &str, ms: u64) {
        std::fs::write(store.entry_dir("t", id, key).join(HIT_FILE), ms.to_string()).unwrap();
    }

    #[test]
    fn an_entry_restores_its_files_and_keeps_the_older_one() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-{}", uuid::Uuid::new_v4().simple()));
        let capsule = tmp.join("capsule");
        std::fs::create_dir_all(capsule.join("artifacts/preview")).unwrap();
        std::fs::write(capsule.join("artifacts/preview/a.js"), "bundle").unwrap();
        std::fs::write(capsule.join("gone.txt"), "x").unwrap();
        let store = test_store(&tmp, None);
        store.put("t", "s/c", "k1", &json!({ "n": 1 }), Some(&capsule), &["artifacts/preview/a.js".into()], &[], &Default::default()).unwrap();
        store.put("t", "s/c", "k2", &json!({ "n": 2 }), Some(&capsule), &["artifacts/preview/a.js".into()], &["gone.txt".into()], &Default::default()).unwrap();
        assert_eq!(store.get("t", "s/c", "k1").unwrap()["result"]["n"], 1, "a new entry doesn't evict the one before it");
        let rec = store.get("t", "s/c", "k2").unwrap();
        assert_eq!(rec["result"]["n"], 2);
        let other = tmp.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("gone.txt"), "x").unwrap();
        assert!(store.restore("t", "s/c", "k2", &rec, &other));
        assert_eq!(std::fs::read_to_string(other.join("artifacts/preview/a.js")).unwrap(), "bundle");
        assert!(!other.join("gone.txt").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_tree_digest_leaves_out_node_modules_and_the_skipped_dir() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-tree-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(tmp.join("node_modules/x")).unwrap();
        std::fs::create_dir_all(tmp.join("artifacts")).unwrap();
        std::fs::write(tmp.join("index.js"), "1").unwrap();
        let before = tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR));
        std::fs::write(tmp.join("node_modules/x/index.js"), "2").unwrap();
        std::fs::write(tmp.join("artifacts/out.txt"), "3").unwrap();
        assert_eq!(tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR)), before);
        std::fs::write(tmp.join("preview-1795278221776.js"), "a link file").unwrap();
        let linked = tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR));
        std::fs::rename(tmp.join("preview-1795278221776.js"), tmp.join("preview-1795278229999.js")).unwrap();
        assert_eq!(tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR)), linked, "a link file's timestamp isn't an input");
        std::fs::write(tmp.join("preview-1795278229999.js"), "another link").unwrap();
        assert_ne!(tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR)), linked, "its content is");
        std::fs::write(tmp.join("index.js"), "changed").unwrap();
        assert_ne!(tree_digest(&tree(&tmp), Some(ARTIFACTS_DIR)), before);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The preview's lookup message for comp1 (reaching comp2) and comp2, with each one's config in `order`.
    fn preview_lookup(reversed: bool) -> Value {
        let config = if reversed { json!([["teambit.envs/envs", { "env": "x", "options": { "b": 2, "a": 1 } }]]) } else { json!([["teambit.envs/envs", { "options": { "a": 1, "b": 2 }, "env": "x" }]]) };
        json!({
            "op": "lookup", "task": { "aspectId": "teambit.preview/preview", "name": "GeneratePreview" }, "env": "teambit.harmony/node", "envDir": TEST_ENV_DIR,
            "files": true, "together": true, "graph": { "s/comp1": ["s/comp2"], "s/comp2": [] },
            "components": [{ "id": "s/comp1", "config": config }, { "id": "s/comp2", "config": config }],
        })
    }

    fn keys(answer: &Value) -> Vec<String> {
        ["s/comp1", "s/comp2"].iter().map(|id| answer["entries"][id]["key"].as_str().unwrap().to_string()).collect()
    }

    /// A build: lookup, the task writing its bundles (and `meanwhile` run while it does), store.
    fn build(cache: &mut BuildCache, caps: &Path, reversed: bool, meanwhile: impl Fn()) -> Value {
        let answer = cache.handle(&preview_lookup(reversed));
        let all_hit = ["s/comp1", "s/comp2"].iter().all(|id| answer["entries"][id]["hit"] == true);
        if !all_hit {
            for c in ["comp1", "comp2"] {
                std::fs::create_dir_all(caps.join(c).join("artifacts/preview")).unwrap();
                std::fs::write(caps.join(c).join("artifacts/preview/bundle.js"), format!("bundle of {c} {}", uuid::Uuid::new_v4())).unwrap();
            }
            meanwhile();
            let components: Vec<Value> = ["s/comp1", "s/comp2"].iter().map(|id| json!({ "id": id, "key": answer["entries"][id]["key"], "result": { "metadata": {} } })).collect();
            cache.handle(&json!({ "op": "store", "task": { "aspectId": "teambit.preview/preview", "name": "GeneratePreview" }, "files": true, "components": components }));
        }
        answer
    }

    fn two_capsules() -> (PathBuf, BuildCache) {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-build-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        for c in ["comp1", "comp2"] {
            std::fs::create_dir_all(caps.join(c).join("dist")).unwrap();
            std::fs::write(caps.join(c).join("dist/index.js"), format!("module.exports = '{c}';")).unwrap();
        }
        let capsules = ["comp1", "comp2"].iter().map(|c| (format!("s/{c}"), caps.join(c))).collect();
        (tmp.clone(), BuildCache::for_test(tmp.join("store"), capsules))
    }

    /// The key is the same whatever order the host's config objects come in (Bit loads aspects asynchronously), and
    /// a second build reuses the first one's bundles byte for byte.
    #[test]
    fn a_key_doesnt_depend_on_config_key_order_and_a_second_build_reuses_the_bundles() {
        let (tmp, mut cache) = two_capsules();
        let caps = tmp.join("capsules");
        let first = build(&mut cache, &caps, false, || {});
        let bundle = std::fs::read(caps.join("comp1/artifacts/preview/bundle.js")).unwrap();
        std::fs::remove_dir_all(caps.join("comp1/artifacts")).unwrap();
        std::fs::remove_dir_all(caps.join("comp2/artifacts")).unwrap();
        let second = build(&mut cache, &caps, true, || panic!("the second build bundled again"));
        assert_eq!(keys(&first), keys(&second));
        assert_eq!(second["entries"]["s/comp1"]["hit"], true, "{second}");
        assert_eq!(std::fs::read(caps.join("comp1/artifacts/preview/bundle.js")).unwrap(), bundle);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// An input still being written when the key was computed (here: changed while the task ran) leaves the key
    /// unreliable: nothing is kept, and the next build bundles again rather than reuse what another input made.
    #[test]
    fn a_result_whose_inputs_changed_while_the_task_ran_isnt_kept() {
        let (tmp, mut cache) = two_capsules();
        let caps = tmp.join("capsules");
        let dep = caps.join("comp2/dist/index.js");
        build(&mut cache, &caps, false, || std::fs::write(&dep, "module.exports = 'comp2, written late';").unwrap());
        let second = build(&mut cache, &caps, false, || {});
        assert_eq!(second["entries"]["s/comp1"]["hit"], false, "{second}");
        // (this build's inputs held still: the third reuses it)
        let third = build(&mut cache, &caps, false, || panic!("the third build bundled again"));
        assert_eq!(third["entries"]["s/comp1"]["hit"], true, "{third}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_level() {
        assert_eq!(canonical_json(&json!({ "b": [{ "y": 1, "x": 2 }], "a": null })), canonical_json(&json!({ "a": null, "b": [{ "x": 2, "y": 1 }] })));
        assert_ne!(canonical_json(&json!([1, 2])), canonical_json(&json!([2, 1])));
    }

    /// A component keeps its most recently hit entries per task: a new one evicts the least recently hit past
    /// [`ENTRIES_PER_COMPONENT`], and a hit keeps an entry.
    #[test]
    fn a_component_keeps_its_most_recently_hit_entries() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-lru-{}", uuid::Uuid::new_v4().simple()));
        let store = test_store(&tmp, None);
        let put = |key: &str| store.put("t", "s/c", key, &json!({ "key": key }), None, &[], &[], &Default::default()).unwrap();
        for (i, key) in ["k0", "k1", "k2", "k3"].iter().enumerate() {
            put(key);
            hit_at(&store, "s/c", key, 1000 + i as u64);
        }
        // k0, the oldest, is hit: k1 is now the least recently hit
        assert!(store.get("t", "s/c", "k0").is_some());
        put("k4");
        let left: BTreeSet<String> = std::fs::read_dir(tmp.join("store/build/t/s_c")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert_eq!(left, ["k0", "k2", "k3", "k4"].iter().map(|s| s.to_string()).collect::<BTreeSet<_>>());
        // another task's and component's entries are their own
        store.put("t", "s/other", "k9", &json!({}), None, &[], &[], &Default::default()).unwrap();
        assert!(store.get("t", "s/c", "k2").is_some());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Over the size cap, the least recently hit entries go first - any task's, any store's in the dir - until the
    /// cache fits.
    #[test]
    fn gc_removes_the_least_recently_hit_entries_over_the_cap() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-gc-{}", uuid::Uuid::new_v4().simple()));
        let capsule = tmp.join("capsule");
        std::fs::create_dir_all(&capsule).unwrap();
        std::fs::write(capsule.join("bundle.js"), vec![b'x'; 10_000]).unwrap();
        let store = test_store(&tmp, Some(25_000));
        for (i, id) in ["s/a", "s/b", "s/c", "s/d"].iter().enumerate() {
            store.put("t", id, "k", &json!({}), Some(&capsule), &["bundle.js".into()], &[], &Default::default()).unwrap();
            hit_at(&store, id, "k", 1000 + i as u64);
        }
        hit_at(&store, "s/a", "k", 5000);
        assert_eq!(store.gc(), 2, "4 × 10 KB over a 25 KB cap: two entries go");
        let kept: Vec<bool> = ["s/a", "s/b", "s/c", "s/d"].iter().map(|id| store.entry_dir("t", id, "k").is_dir()).collect();
        assert_eq!(kept, [true, false, false, true], "s/b and s/c were the least recently hit");
        assert_eq!(store.gc(), 0, "under the cap: nothing more");
        // the cap is on every workspace's entries together: another workspace's store under the same root, its
        // entry hit more recently, evicts this one's least recently hit
        let other = Store { root: tmp.join("store/other-workspace/build"), gc_root: tmp.join("store"), max_bytes: Some(25_000), stored: std::cell::Cell::new(false) };
        other.put("t", "s/x", "k", &json!({}), Some(&capsule), &["bundle.js".into()], &[], &Default::default()).unwrap();
        std::fs::write(other.entry_dir("t", "s/x", "k").join(HIT_FILE), "6000").unwrap();
        assert_eq!(other.gc(), 1);
        assert!(!store.entry_dir("t", "s/d", "k").is_dir() && store.entry_dir("t", "s/a", "k").is_dir() && other.entry_dir("t", "s/x", "k").is_dir());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_version_free_package_json_drops_the_versions_only() {
        let in_build: BTreeSet<String> = ["@s/dep".to_string()].into();
        let pj = |version: &str, dep: &str| {
            json!({ "name": "@s/c", "version": version, "componentId": { "scope": "s", "name": "c", "version": version }, "dependencies": { "@s/dep": dep, "lodash": "4.17.21" }, "peerDependencies": { "@s/dep": format!("^{dep}") } }).to_string()
        };
        let free = |s: String| version_free_package_json(s.as_bytes(), &in_build).unwrap();
        assert_eq!(free(pj("1.0.0", "2.0.0")), free(pj("1.0.1", "2.0.5")), "own and in-build dependencies' versions left out");
        let other_pkg = pj("1.0.0", "2.0.0").replace("4.17.21", "4.17.20");
        assert_ne!(free(pj("1.0.0", "2.0.0")), free(other_pkg), "a package outside the build keeps its version");
        assert_ne!(free(pj("1.0.0", "2.0.0")), free(pj("1.0.0", "2.0.0").replace("\"@s/c\"", "\"@s/renamed\"")), "the rest stays in");
        assert!(version_free_package_json(b"not json", &in_build).is_none());
    }

    /// A lint-like lookup of comp1 (reaching comp2) and comp2: `version_independent` and `path_independent` as a
    /// linter's, else as a preview's (no files kept: the result only).
    fn mode_lookup(independent: bool, env: &str) -> Value {
        json!({
            "op": "lookup", "task": { "aspectId": "teambit.defender/linter", "name": "Lint" }, "env": env, "envDir": TEST_ENV_DIR,
            "versionIndependent": independent, "pathIndependent": independent,
            "graph": { "s/comp1": ["s/comp2"], "s/comp2": [] },
            "components": [{ "id": "s/comp1", "config": null }, { "id": "s/comp2", "config": null }],
        })
    }

    /// A lookup and, for the components it missed, a store of `result` for each.
    fn run(cache: &mut BuildCache, lookup: &Value, result: impl Fn(&str) -> Value) -> usize {
        let answer = cache.handle(lookup);
        let ids = ["s/comp1", "s/comp2"];
        let missed: Vec<Value> = ids.iter().filter(|id| answer["entries"][**id]["hit"] != true).map(|id| json!({ "id": id, "key": answer["entries"][*id]["key"], "result": result(id) })).collect();
        if !missed.is_empty() {
            cache.handle(&json!({ "op": "store", "task": lookup["task"], "components": missed }));
        }
        ids.len() - missed.len()
    }

    /// Capsules comp1 and comp2 under `root`, each with a package.json at `version` (comp1 depending on comp2 at it).
    fn versioned_capsules(root: &Path, version: &str) -> HashMap<String, PathBuf> {
        for c in ["comp1", "comp2"] {
            let dir = root.join(c);
            std::fs::create_dir_all(dir.join("dist")).unwrap();
            std::fs::write(dir.join("dist/index.js"), format!("module.exports = '{c}';")).unwrap();
            let deps = if c == "comp1" { json!({ "@s.comp2": version }) } else { json!({}) };
            std::fs::write(dir.join("package.json"), json!({ "name": format!("@s.{c}"), "version": version, "componentId": { "scope": "s", "name": c, "version": version }, "dependencies": deps }).to_string()).unwrap();
        }
        ["comp1", "comp2"].iter().map(|c| (format!("s/{c}"), root.join(c))).collect()
    }

    /// Every component's package.json version bumped (its own and its dependencies'): a version-independent task (a
    /// linter) hits, a version-dependent one (the preview: its bundles embed the version) misses.
    #[test]
    fn a_version_bump_hits_a_version_independent_task_only() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-version-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let mut cache = BuildCache::for_test(tmp.join("store"), versioned_capsules(&caps, "1.0.0"));
        assert_eq!(run(&mut cache, &mode_lookup(true, "e"), |_| json!({ "row": 1 })), 0);
        assert_eq!(run(&mut cache, &mode_lookup(false, "e"), |_| json!({ "row": 1 })), 0);
        versioned_capsules(&caps, "1.0.1");
        assert_eq!(run(&mut cache, &mode_lookup(true, "e"), |_| panic!("the linter ran again after a version bump")), 2);
        assert_eq!(run(&mut cache, &mode_lookup(false, "e"), |_| json!({ "row": 1 })), 0, "the version-dependent task misses");
        // a change of content still misses, version-independent or not
        std::fs::write(caps.join("comp2/dist/index.js"), "module.exports = 'changed';").unwrap();
        assert_eq!(run(&mut cache, &mode_lookup(true, "e"), |_| json!({ "row": 2 })), 0, "comp2 changed, and comp1 reaches it");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The same capsules under another root (a workspace moved, another CI checkout path, one cache dir): a
    /// path-independent task hits, its result's paths in this root; a path-dependent one misses.
    #[test]
    fn a_relocated_capsules_root_hits_a_path_independent_task_with_its_paths() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-path-{}", uuid::Uuid::new_v4().simple()));
        let (a, b) = (tmp.join("a/capsules"), tmp.join("b/capsules"));
        let mut cache = BuildCache::for_test(tmp.join("store"), versioned_capsules(&a, "1.0.0"));
        let report = |root: &Path, id: &str| json!({ "output": format!("{}/{}/index.js: 1 warning", root.display(), id.replace("s/", "")) });
        let a2 = a.clone();
        run(&mut cache, &mode_lookup(true, "e"), |id| report(&a2, id));
        run(&mut cache, &mode_lookup(false, "e"), |id| report(&a2, id));
        let mut moved = BuildCache::for_test(tmp.join("store"), versioned_capsules(&b, "1.0.0"));
        let answer = moved.handle(&mode_lookup(true, "e"));
        assert_eq!(answer["entries"]["s/comp1"]["hit"], true, "{answer}");
        assert_eq!(answer["entries"]["s/comp1"]["result"], report(&b, "s/comp1"), "the result names this build's capsules");
        assert_eq!(run(&mut moved, &mode_lookup(false, "e"), |id| report(&b, id)), 0, "the path-dependent task misses");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Builds at inputs X, then Y, then X again: X's entries are still there.
    #[test]
    fn a_build_at_other_inputs_doesnt_evict_the_first_ones() {
        let (tmp, mut cache) = two_capsules();
        let caps = tmp.join("capsules");
        build(&mut cache, &caps, false, || {});
        std::fs::write(caps.join("comp2/dist/index.js"), "module.exports = 'Y';").unwrap();
        build(&mut cache, &caps, false, || {});
        std::fs::write(caps.join("comp2/dist/index.js"), "module.exports = 'comp2';").unwrap();
        let again = build(&mut cache, &caps, false, || panic!("X bundled again"));
        assert!(["s/comp1", "s/comp2"].iter().all(|id| again["entries"][*id]["hit"] == true), "{again}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Two envs' lookups before either stores (a lookup's inputs are its own, by task and env, not the last
    /// lookup's): each env's result is kept.
    #[test]
    fn a_lookup_of_another_env_before_the_store_keeps_the_first_ones_inputs() {
        let (tmp, mut cache) = two_capsules();
        let caps = tmp.join("capsules");
        let task = json!({ "aspectId": "teambit.preview/preview", "name": "GeneratePreview" });
        let lookup = |id: &str, env: &str| json!({ "op": "lookup", "task": task, "env": env, "envDir": TEST_ENV_DIR, "files": true, "graph": {}, "components": [{ "id": id, "config": null }] });
        let first = cache.handle(&lookup("s/comp1", "env-a"));
        let second = cache.handle(&lookup("s/comp2", "env-b"));
        for (c, answer) in [("comp1", &first), ("comp2", &second)] {
            std::fs::create_dir_all(caps.join(c).join("artifacts/preview")).unwrap();
            std::fs::write(caps.join(c).join("artifacts/preview/bundle.js"), c).unwrap();
            let id = format!("s/{c}");
            let stored = cache.handle(&json!({ "op": "store", "task": task, "files": true, "components": [{ "id": id, "key": answer["entries"][&id]["key"], "result": {} }] }));
            assert_eq!(stored["stored"], 1, "{c}: {stored}");
        }
        assert!(cache.inputs.is_empty(), "no lookup's inputs kept once every result is stored");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A compile's lookup of comp1 (reaching comp2, and `dep` outside the lookup: a compile-only dependency) and comp2,
    /// its hits' files written later (`deferRestore`).
    fn compile_lookup() -> Value {
        json!({
            "op": "lookup", "task": { "aspectId": "teambit.compilation/compiler", "name": "TSCompiler" }, "env": "e", "envDir": TEST_ENV_DIR,
            "files": true, "deferRestore": true, "versionIndependent": true,
            "graph": { "s/comp1": ["s/comp2", "s/dep"], "s/comp2": [], "s/dep": [] },
            "components": [{ "id": "s/comp1", "config": null }, { "id": "s/comp2", "config": null }],
        })
    }

    /// A compile: the lookup, and for the components it missed their dist written and stored. Returns the lookup's
    /// answer.
    fn compile(cache: &mut BuildCache, caps: &Path, dist: &str) -> Value {
        let answer = cache.handle(&compile_lookup());
        let missed: Vec<&str> = ["s/comp1", "s/comp2"].into_iter().filter(|id| answer["entries"][*id]["hit"] != true).collect();
        for id in &missed {
            let c = id.trim_start_matches("s/");
            std::fs::create_dir_all(caps.join(c).join("dist")).unwrap();
            std::fs::write(caps.join(c).join("dist/index.js"), format!("{dist} {c}")).unwrap();
            std::fs::write(caps.join(c).join("dist/index.d.ts"), format!("declare {c}")).unwrap();
        }
        let components: Vec<Value> = missed.iter().map(|id| json!({ "id": id, "key": answer["entries"][*id]["key"], "result": { "rows": [{}] } })).collect();
        if !components.is_empty() {
            cache.handle(&json!({ "op": "store", "task": compile_lookup()["task"], "files": true, "components": components }));
        }
        answer
    }

    fn restore_op(answer: &Value) -> Value {
        let components: Vec<Value> = ["s/comp1", "s/comp2"].iter().map(|id| json!({ "id": id, "key": answer["entries"][*id]["key"] })).collect();
        json!({ "op": "restore", "task": compile_lookup()["task"], "components": components })
    }

    /// comp1, comp2 and dep (a compile-only dependency of comp1's) as fresh capsules, each with its source only.
    fn compile_capsules(tmp: &Path) -> HashMap<String, PathBuf> {
        let caps = tmp.join("capsules");
        for c in ["comp1", "comp2", "dep"] {
            let _ = std::fs::remove_dir_all(caps.join(c));
            std::fs::create_dir_all(caps.join(c)).unwrap();
            std::fs::write(caps.join(c).join("index.ts"), format!("export const {c} = 1;")).unwrap();
        }
        ["comp1", "comp2", "dep"].iter().map(|c| (format!("s/{c}"), caps.join(c))).collect()
    }

    /// A deferred lookup's hits get their files only from the `restore` op - every component's or none: an entry
    /// whose file isn't what was stored restores nothing (and is removed), another one's files aren't written either.
    #[test]
    fn a_deferred_restore_writes_every_hits_files_or_none() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-restore-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let mut cache = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        compile(&mut cache, &caps, "compiled");
        compile_capsules(&tmp);
        let answer = cache.handle(&compile_lookup());
        assert!(["s/comp1", "s/comp2"].iter().all(|id| answer["entries"][*id]["hit"] == true), "{answer}");
        assert!(!caps.join("comp1/dist").exists(), "a deferred lookup wrote the files");
        let restored = cache.handle(&restore_op(&answer));
        assert_eq!(restored["restored"], json!({ "s/comp1": "done", "s/comp2": "done" }));
        assert_eq!(std::fs::read_to_string(caps.join("comp1/dist/index.js")).unwrap(), "compiled comp1");
        assert_eq!(std::fs::read_to_string(caps.join("comp2/dist/index.d.ts")).unwrap(), "declare comp2");

        // comp2's entry's file changed in the cache: nothing is restored, comp2's entry is gone, comp1's stays
        let key2 = answer["entries"]["s/comp2"]["key"].as_str().unwrap();
        let entry2 = tmp.join("store/teambit.compilation_compiler_TSCompiler/s_comp2").join(key2);
        std::fs::write(entry2.join("files/dist/index.js"), "tampered").unwrap();
        compile_capsules(&tmp);
        let answer = cache.handle(&compile_lookup());
        let restored = cache.handle(&restore_op(&answer));
        assert_eq!(restored["restored"], json!({ "s/comp1": "missed", "s/comp2": "missed" }));
        assert!(!caps.join("comp1/dist").exists() && !caps.join("comp2/dist").exists(), "a restore that failed wrote files");
        let left: Vec<String> = std::fs::read_dir(&caps.join("comp1")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert_eq!(left, ["index.ts"], "the staging left files behind");
        assert!(!entry2.exists(), "the bad entry is still there");
        assert_eq!(cache.handle(&compile_lookup())["entries"]["s/comp1"]["hit"], true);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A restore whose move fails part of the way: that component is broken, with no staged copy left in its capsule;
    /// one not written yet is missed (the task runs on it), nothing of it in its capsule.
    #[test]
    fn a_move_that_fails_leaves_no_staged_files_and_misses_the_rest() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-move-fails-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let mut cache = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        compile(&mut cache, &caps, "compiled");
        compile_capsules(&tmp);
        let answer = cache.handle(&compile_lookup());
        // (a dir where comp1's dist/index.js goes: its move fails)
        std::fs::create_dir_all(caps.join("comp1/dist/index.js")).unwrap();
        std::fs::write(caps.join("comp1/dist/index.js/keep"), "x").unwrap();
        let restored = cache.handle(&restore_op(&answer));
        assert!(restored["restored"]["s/comp1"].as_str().is_some_and(|s| s.starts_with("broken")), "{restored}");
        assert_eq!(restored["restored"]["s/comp2"], "missed", "{restored}");
        let staged_left = |dir: &Path| walkdir_names(dir).into_iter().any(|n| n.contains(".bitx-restore-"));
        assert!(!staged_left(&caps.join("comp1")), "staged copies left in comp1: {:?}", walkdir_names(&caps.join("comp1")));
        assert!(!caps.join("comp2/dist").exists(), "comp2's files were written");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Every file's path under `dir`, recursively.
    fn walkdir_names(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            out.push(p.to_string_lossy().to_string());
            if p.is_dir() {
                out.extend(walkdir_names(&p));
            }
        }
        out
    }

    /// A capsule holding a compile's output dir already (a compile-only dependency's copy of the workspace's
    /// component, with the workspace's compile in its dist): the compile rewriting files there is stored when the
    /// lookup names the dir as its output - its files as they were are in the key, so another workspace compile
    /// misses - and a hit puts back what the compile wrote, leaving the rest as it is. Without it, it isn't stored.
    #[test]
    fn a_compile_rewriting_its_output_dir_is_stored_and_keyed_on_what_was_there() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-outputs-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let fresh = |workspace_dist: &str| {
            let capsules = compile_capsules(&tmp);
            for c in ["comp1", "comp2"] {
                std::fs::create_dir_all(caps.join(c).join("dist")).unwrap();
                std::fs::write(caps.join(c).join("dist/index.js"), format!("{workspace_dist} {c}")).unwrap();
                std::fs::write(caps.join(c).join("dist/extra.js"), "the workspace's own").unwrap();
            }
            capsules
        };
        let lookup = |outputs: bool| {
            let mut l = compile_lookup();
            if outputs {
                l["outputDirs"] = json!(["dist"]);
            }
            l
        };
        let compile_with = |cache: &mut BuildCache, outputs: bool| {
            let answer = cache.handle(&lookup(outputs));
            let missed: Vec<&str> = ["s/comp1", "s/comp2"].into_iter().filter(|id| answer["entries"][*id]["hit"] != true).collect();
            for id in &missed {
                let c = id.trim_start_matches("s/");
                std::fs::write(caps.join(c).join("dist/index.js"), format!("compiled {c}")).unwrap();
                std::fs::write(caps.join(c).join("dist/index.d.ts"), format!("declare {c}")).unwrap();
            }
            let components: Vec<Value> = missed.iter().map(|id| json!({ "id": id, "key": answer["entries"][*id]["key"], "result": { "rows": [{}] } })).collect();
            let stored = if components.is_empty() { json!({}) } else { cache.handle(&json!({ "op": "store", "task": compile_lookup()["task"], "files": true, "components": components })) };
            (answer, stored)
        };

        // without the output dir named: the compile changed an input, it isn't stored
        let mut cache = BuildCache::for_test(tmp.join("store-plain"), fresh("workspace"));
        let (_, stored) = compile_with(&mut cache, false);
        assert_eq!(stored["stored"], 0, "{stored}");

        let mut cache = BuildCache::for_test(tmp.join("store"), fresh("workspace"));
        let (_, stored) = compile_with(&mut cache, true);
        assert_eq!(stored["stored"], 2, "{stored}");
        fresh("workspace");
        let answer = cache.handle(&lookup(true));
        assert!(["s/comp1", "s/comp2"].iter().all(|id| answer["entries"][*id]["hit"] == true), "{answer}");
        assert_eq!(cache.handle(&restore_op(&answer))["restored"], json!({ "s/comp1": "done", "s/comp2": "done" }));
        assert_eq!(std::fs::read_to_string(caps.join("comp1/dist/index.js")).unwrap(), "compiled comp1");
        assert_eq!(std::fs::read_to_string(caps.join("comp1/dist/index.d.ts")).unwrap(), "declare comp1");
        assert_eq!(std::fs::read_to_string(caps.join("comp1/dist/extra.js")).unwrap(), "the workspace's own");

        // another workspace compile in the dist: a miss
        fresh("recompiled");
        let answer = cache.handle(&lookup(true));
        assert!(["s/comp1", "s/comp2"].iter().all(|id| answer["entries"][*id]["hit"] == false), "{answer}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Two lookups of an env's task, both before either is stored (two waves of a compile looked up first, as one unit):
    /// each keeps what its own components were keyed on - the second doesn't drop the first's - and both are stored.
    #[test]
    fn two_lookups_of_an_envs_task_before_their_stores_are_both_stored() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-two-lookups-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let mut cache = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        let wave = |id: &str| {
            let mut l = compile_lookup();
            l["components"] = json!([{ "id": id, "config": null }]);
            l
        };
        let (second, first) = (cache.handle(&wave("s/comp2")), cache.handle(&wave("s/comp1")));
        for (answer, id) in [(&second, "s/comp2"), (&first, "s/comp1")] {
            assert_eq!(answer["entries"][id]["hit"], false, "{answer}");
            let c = id.trim_start_matches("s/");
            std::fs::create_dir_all(caps.join(c).join("dist")).unwrap();
            std::fs::write(caps.join(c).join("dist/index.js"), format!("compiled {c}")).unwrap();
        }
        for (answer, id) in [(&second, "s/comp2"), (&first, "s/comp1")] {
            let stored = cache.handle(&json!({ "op": "store", "task": compile_lookup()["task"], "files": true, "components": [{ "id": id, "key": answer["entries"][id]["key"], "result": { "rows": [{}] } }] }));
            assert_eq!(stored["stored"], 1, "{id}: {stored}");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A compile-only dependency (a capsule outside the lookup, in the graph) is an input of its dependents' keys.
    #[test]
    fn a_compile_only_dependency_is_in_its_dependents_keys() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-compile-only-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let mut cache = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        compile(&mut cache, &caps, "compiled");
        compile_capsules(&tmp);
        std::fs::write(caps.join("dep/index.ts"), "export const dep = 2;").unwrap();
        let answer = cache.handle(&compile_lookup());
        assert_eq!(answer["entries"]["s/comp1"]["hit"], false, "{answer}");
        assert_eq!(answer["entries"]["s/comp2"]["hit"], true, "{answer}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The copy of a package the capsules root resolves (an `@types` package the build deduped over its components:
    /// another set of components, another version) and a capsule's own version of one are inputs: another one misses
    /// - the capsule, and what reaches it - and the first one hits again.
    #[cfg(unix)]
    #[test]
    fn the_packages_the_capsules_root_and_a_capsule_resolve_are_in_the_keys() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-resolved-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let link = |at: &Path, to: &str| {
            let _ = std::fs::remove_file(at);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(to, at).unwrap();
        };
        let types = caps.join("node_modules/@types/node");
        let at = |v: &str| format!("../.pnpm/@types+node@{v}/node_modules/@types/node");
        link(&types, &at("20.0.0"));
        let mut cache = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        compile(&mut cache, &caps, "compiled");
        let hits = |answer: &Value| ["s/comp1", "s/comp2"].map(|id| answer["entries"][id]["hit"] == true);

        link(&types, &at("16.0.0"));
        let mut other = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        let answer = other.handle(&compile_lookup());
        assert_eq!(hits(&answer), [false, false], "another root @types/node: {answer}");

        link(&types, &at("20.0.0"));
        let mut again = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        let answer = again.handle(&compile_lookup());
        assert_eq!(hits(&answer), [true, true], "the first root again: {answer}");

        let capsules = compile_capsules(&tmp);
        link(&caps.join("comp2/node_modules/react"), "../../node_modules/.pnpm/react@19.0.0/node_modules/react");
        let mut own = BuildCache::for_test(tmp.join("store"), capsules);
        let answer = own.handle(&compile_lookup());
        assert_eq!(hits(&answer), [false, false], "comp2's own react (comp1 reaches comp2): {answer}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A copy the build root made to bind a package to the build's type libraries (`.bitx-packages/<name>@<version>+
    /// types<n>`) is in the keys by what it's bound to, not by the order the build made it in (`n`).
    #[cfg(unix)]
    #[test]
    fn a_made_copy_is_in_the_keys_by_the_type_library_its_bound_to() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-made-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let link = |at: &Path, to: &Path| {
            let _ = std::fs::remove_file(at);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(to, at).unwrap();
        };
        // the root's @ci/ui is a made copy bound to `types`, `n`th made
        let bind = |n: usize, types: &str| {
            let _ = std::fs::remove_dir_all(caps.join(".bitx-packages"));
            let made = caps.join(format!(".bitx-packages/@ci/ui@1.0.0+types{n}"));
            std::fs::create_dir_all(&made).unwrap();
            std::fs::write(made.join("package.json"), r#"{"name":"@ci/ui","version":"1.0.0"}"#).unwrap();
            link(&made.join("node_modules/@types/ci-react"), &caps.join(format!("node_modules/.pnpm/@types+ci-react@{types}/node_modules/@types/ci-react")));
            link(&caps.join("node_modules/@ci/ui"), &made);
        };
        bind(0, "18.0.0");
        let mut cache = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        compile(&mut cache, &caps, "compiled");
        let hits = |answer: &Value| ["s/comp1", "s/comp2"].map(|id| answer["entries"][id]["hit"] == true);

        bind(0, "19.0.0");
        let mut other = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        let answer = other.handle(&compile_lookup());
        assert_eq!(hits(&answer), [false, false], "the made copy bound to another type library: {answer}");

        bind(3, "18.0.0");
        let mut again = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        let answer = again.handle(&compile_lookup());
        assert_eq!(hits(&answer), [true, true], "the first binding, made in another order: {answer}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// An npm or yarn install's real dir (no store path naming its version) is in the keys by its package.json's
    /// version.
    #[test]
    fn a_real_dir_packages_version_is_in_the_keys() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-real-dir-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let pkg = caps.join("node_modules/@types/node");
        std::fs::create_dir_all(&pkg).unwrap();
        let version = |v: &str| std::fs::write(pkg.join("package.json"), format!(r#"{{"name":"@types/node","version":"{v}"}}"#)).unwrap();
        version("20.0.0");
        let mut cache = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        compile(&mut cache, &caps, "compiled");
        let hits = |answer: &Value| ["s/comp1", "s/comp2"].map(|id| answer["entries"][id]["hit"] == true);

        version("16.0.0");
        let mut other = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        let answer = other.handle(&compile_lookup());
        assert_eq!(hits(&answer), [false, false], "another version in the real dir: {answer}");

        version("20.0.0");
        let mut again = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        let answer = again.handle(&compile_lookup());
        assert_eq!(hits(&answer), [true, true], "the first version again: {answer}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A lookup without the env's code dir (the host couldn't resolve it) isn't cached: nothing it ran is known.
    #[test]
    fn a_lookup_without_the_envs_code_isnt_cached() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-no-env-{}", uuid::Uuid::new_v4().simple()));
        let mut cache = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        let mut lookup = compile_lookup();
        lookup.as_object_mut().unwrap().remove("envDir");
        assert_eq!(cache.handle(&lookup)["off"], true);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A task that made a link in its capsule (an entry keeps files only) isn't stored.
    #[cfg(unix)]
    #[test]
    fn a_task_that_made_a_link_isnt_stored() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-link-{}", uuid::Uuid::new_v4().simple()));
        let caps = tmp.join("capsules");
        let mut cache = BuildCache::for_test(tmp.join("store"), compile_capsules(&tmp));
        let answer = cache.handle(&compile_lookup());
        std::fs::create_dir_all(caps.join("comp2/dist")).unwrap();
        std::os::unix::fs::symlink(caps.join("comp2/index.ts"), caps.join("comp2/dist/index.ts")).unwrap();
        let stored = cache.handle(&json!({ "op": "store", "task": compile_lookup()["task"], "files": true, "components": [{ "id": "s/comp2", "key": answer["entries"]["s/comp2"]["key"], "result": { "rows": [] } }] }));
        assert_eq!(stored["stored"], 0, "{stored}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// bitx is an input of every key: another version (or build host) misses everything.
    #[test]
    fn another_bitx_is_another_base() {
        let tmp = std::env::temp_dir().join(format!("bitx-task-cache-base-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let base = |bitx: &str| build_base(Digest::default(), &tmp, &tmp, bitx);
        assert_eq!(base("0.1.0:abc"), base("0.1.0:abc"));
        assert_ne!(base("0.1.0:abc"), base("0.1.1:abc"));
        assert_ne!(base("0.1.0:abc"), base("0.1.0:def"));
        let (tmp2, mut cache) = two_capsules();
        let caps = tmp2.join("capsules");
        build(&mut cache, &caps, false, || {});
        cache.base = base("another bitx");
        let after = build(&mut cache, &caps, false, || {});
        assert_eq!(after["entries"]["s/comp1"]["hit"], false, "{after}");
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::remove_dir_all(&tmp2);
    }

    /// A sibling capsule's link is under the capsules root in Windows' forms too: a junction's verbatim target, `\`
    /// separators, a relative symlink resolved without the prefix - left out of every component's key, as on Linux
    /// (it was hashed by its files there, so any edit, build output or version bump in one capsule missed them all).
    #[test]
    fn a_sibling_capsule_is_under_the_capsules_root_in_windows_forms() {
        let root = r"C:\Users\r\AppData\Local\bitx\capsules\abc";
        for p in [r"\\?\C:\Users\r\AppData\Local\bitx\capsules\abc\comp2", r"C:\Users\r\AppData\Local\bitx\capsules\abc\comp2", "C:/Users/r/AppData/Local/bitx/capsules/abc/comp2", root] {
            assert!(under_root(p, root), "{p}");
            assert!(under_root(p, &format!(r"\\?\{root}")), "{p}");
        }
        assert!(!under_root(r"C:\Users\r\AppData\Local\bitx\capsules\abcd\comp2", root));
        assert!(!under_root(r"C:\Users\r\ws\comp2", root));
        assert!(under_root("/tmp/caps/x/comp2", "/tmp/caps/x") && !under_root("/tmp/caps/xy/comp2", "/tmp/caps/x"));
    }

    /// A workspace moved on Windows: its root in a JSON file (an install's `.bitx-install.json`, the resolved path
    /// with its verbatim prefix, escaped), in Node's form (no prefix) and with `/` is the placeholder at either path,
    /// so the workspace's inputs - and the keys of a path-independent task - are the same.
    #[test]
    fn the_workspace_path_is_left_out_in_its_windows_and_json_forms() {
        let at = |root: &str| {
            let real = format!(r"\\?\{root}");
            let state = json!({ "root": real, "plan": "p" }).to_string();
            let text = format!("{state}\n{}\\node_modules\n{}/node_modules\n{root}", root, root.replace('\\', "/"));
            let mut forms = vec![root.to_string()];
            forms.push(real);
            path_forms(forms).iter().fold(text, |t, f| t.replace(f.as_str(), WORKSPACE_ROOT))
        };
        let here = at(r"C:\a\checkout\ws");
        assert!(!here.contains("checkout"), "{here}");
        assert_eq!(here, at(r"D:\b\moved"));
        let unix = without_workspace_path(&json!({ "root": "/tmp/ws/x" }).to_string(), Path::new("/tmp/ws"));
        assert_eq!(unix, json!({ "root": format!("{WORKSPACE_ROOT}/x") }).to_string());
    }

    /// The capsules root on Windows - as given, resolved (`\\?\`), with `/` separators or JSON-escaped in a string - is
    /// a placeholder in a result, a key's extra and the link targets, the same as on Linux: a result or a key made in
    /// one capsules root is the same in another, and a hit's result names this build's.
    #[test]
    fn the_capsules_root_is_relocated_in_its_windows_and_json_forms() {
        let at = |root: &str| {
            let forms = path_forms(vec![root.to_string(), format!(r"\\?\{root}")]);
            let embedded = json!({ "outDir": format!(r"{root}\comp1\dist") }).to_string();
            let v = json!({
                "given": format!(r"{root}\comp1\dist\index.js"),
                "real": format!(r"\\?\{root}\comp1\src"),
                "slashed": format!("{}/comp1/x.ts", root.replace('\\', "/")),
                "embedded": embedded,
            });
            let relocated = relocate(&v, &forms, CAPSULES_ROOT);
            let links = format!(r"comp2 \\?\{root}\comp2") + &format!("\ncomp3 {}/comp3", root.replace('\\', "/"));
            (relocated, forms.iter().fold(links, |t, f| t.replace(f.as_str(), CAPSULES_ROOT)))
        };
        let (here, links) = at(r"C:\Users\r\AppData\Local\bitx\capsules\abc");
        assert!(!here.to_string().contains("AppData") && !links.contains("AppData"), "{here} {links}");
        assert_eq!((here.clone(), links), at(r"D:\caps\other"));
        let back = relocate(&here, &[CAPSULES_ROOT.to_string()], r"E:\caps\x");
        assert_eq!(back["given"], json!(r"E:\caps\x\comp1\dist\index.js"));
    }
}
