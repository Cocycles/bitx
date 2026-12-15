//! The workspace's own lifecycle scripts, run after an install as pnpm runs a project's: each package's
//! `preinstall`/`install`/`postinstall`, then `preprepare`/`prepare`/`postprepare` - the repo's own setup (`prisma
//! generate`, `nuxt prepare`, git hooks), not its dependencies' (those stay behind allowScripts). Manifest mode
//! only: there the packages are the repo's own. Packages run in parallel, each once the workspace packages it depends
//! on are done; the root package last.
//!
//! They run when the install changed node_modules or the scripts changed since they last passed. A failing script
//! is reported, the install stands (pnpm fails the install there; here a repo's script bitx can't run yet doesn't
//! take the install down with it). `bitx install --ignore-scripts` skips them.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::package_script;
use crate::workspace::Workspace;

/// `bitx install --ignore-scripts`: the workspace's own lifecycle scripts don't run
pub static IGNORE_SCRIPTS: AtomicBool = AtomicBool::new(false);

/// The scripts pnpm runs for a workspace project on install, in order (each event with its pre/post)
const EVENTS: [&str; 2] = ["install", "prepare"];
const STATE: &str = ".bitx-lifecycle";

/// How long one lifecycle script may run (`BITX_LIFECYCLE_TIMEOUT`, seconds; 10 minutes): one that doesn't finish (it
/// waits on something, or starts a server) is stopped with everything it started, and reported
pub(crate) fn timeout() -> Duration {
    Duration::from_secs(
        std::env::var("BITX_LIFECYCLE_TIMEOUT")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|n: &u64| *n > 0)
            .unwrap_or(600),
    )
}

/// One package's lifecycle event that ran
#[derive(Debug, Clone)]
pub struct LifecycleRun {
    /// the package's folder, relative to the workspace (`.` for the root)
    pub dir: String,
    /// the scripts that ran (`postinstall`, `prepare` …)
    pub scripts: Vec<String>,
    pub ok: bool,
    pub output: String,
    pub took: Duration,
}

/// The scripts among `pre<event>`, `<event>`, `post<event>` a package.json has
fn scripts_of(pj: &Value, event: &str) -> Vec<String> {
    [
        format!("pre{event}"),
        event.to_string(),
        format!("post{event}"),
    ]
    .into_iter()
    .filter(|s| {
        pj["scripts"][s]
            .as_str()
            .is_some_and(|l| !l.trim().is_empty())
    })
    .collect()
}

fn read_pj(dir: &Path) -> Value {
    std::fs::read(dir.join("package.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// The workspace's packages with lifecycle scripts (folder → package.json), the root last
fn packages(ws: &Workspace) -> Vec<PathBuf> {
    let cfg = ws.config().ok().flatten();
    let mut dirs: Vec<PathBuf> = crate::workspace::manifest::discover(&ws.root, cfg.as_ref())
        .unwrap_or_default()
        .into_iter()
        .filter(|d| matches!(d.source, "npm" | "pnpm"))
        .map(|d| {
            if d.path.is_empty() || d.path == "." {
                ws.root.clone()
            } else {
                ws.root.join(&d.path)
            }
        })
        .collect();
    if ws.root.join("package.json").is_file() && !dirs.contains(&ws.root) {
        dirs.push(ws.root.clone());
    }
    dirs.retain(|d| {
        EVENTS
            .iter()
            .any(|e| !scripts_of(&read_pj(d), e).is_empty())
    });
    dirs.dedup();
    let root = dirs
        .iter()
        .position(|d| *d == ws.root)
        .map(|i| dirs.remove(i));
    let mut ordered = package_script::dependency_order(&dirs);
    ordered.extend(root);
    ordered
}

/// What the scripts are now: each package's folder and its lifecycle scripts' text
fn fingerprint(ws: &Workspace, dirs: &[PathBuf]) -> String {
    let mut h = String::new();
    for d in dirs {
        let pj = read_pj(d);
        h.push_str(&rel(ws, d));
        for e in EVENTS {
            for s in scripts_of(&pj, e) {
                h.push_str(&format!(
                    "\n{s}={}",
                    pj["scripts"][&s].as_str().unwrap_or("")
                ));
            }
        }
        h.push('\n');
    }
    crate::hash::sha1_hex(h.as_bytes())
}

fn rel(ws: &Workspace, d: &Path) -> String {
    let r = d
        .strip_prefix(&ws.root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if r.is_empty() {
        ".".to_string()
    } else {
        r
    }
}

/// Runs the workspace's own lifecycle scripts after an install (`changed`: it changed node_modules). Empty when
/// nothing ran.
pub fn run(ws: &Workspace, changed: bool) -> Vec<LifecycleRun> {
    if IGNORE_SCRIPTS.load(Ordering::Relaxed)
        || !ws.is_manifest_mode()
        || super::is_bitx_tool_install(&ws.root)
    {
        return Vec::new();
    }
    let dirs = packages(ws);
    if dirs.is_empty() {
        return Vec::new();
    }
    let state = ws.root.join("node_modules").join(STATE);
    let now = fingerprint(ws, &dirs);
    if !changed && std::fs::read_to_string(&state).is_ok_and(|s| s.trim() == now) {
        return Vec::new();
    }
    let root_dir = ws.root.clone();
    let work = |dir: &Path| -> LifecycleRun {
        let pj = read_pj(dir);
        let started = std::time::Instant::now();
        let mut out = LifecycleRun {
            dir: rel(ws, dir),
            scripts: Vec::new(),
            ok: true,
            output: String::new(),
            took: Duration::ZERO,
        };
        for e in EVENTS {
            let scripts = scripts_of(&pj, e);
            if scripts.is_empty() {
                continue;
            }
            out.scripts.extend(scripts);
            match package_script::run_within(&root_dir, dir, e, Some(timeout())) {
                Ok(r) => {
                    out.output.push_str(&r.output);
                    if !r.ok {
                        out.ok = false;
                        break;
                    }
                }
                Err(err) => {
                    out.output.push_str(&format!("{err:#}\n"));
                    out.ok = false;
                    break;
                }
            }
        }
        out.took = started.elapsed();
        out
    };
    let mut runs: Vec<LifecycleRun> = Vec::new();
    // the packages in parallel (each after its workspace dependencies), the root package after all of them
    let (root, rest): (Vec<PathBuf>, Vec<PathBuf>) = dirs.into_iter().partition(|d| *d == ws.root);
    package_script::run_parallel(&rest, package_script::jobs(), work, |_, r| runs.push(r));
    for d in &root {
        runs.push(work(d));
    }
    if runs.iter().all(|r| r.ok) {
        let _ = std::fs::write(&state, &now);
    }
    runs
}
