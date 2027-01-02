//! `bitx watch` / `bitx run <app> -w` (legacy WatchMain): component files are watched and each change recompiled
//! with bitx's compiler, only the components it touched (an app's dev server picks the new dist up).

use std::collections::BTreeSet;
use crate::platform::Canonical;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use notify::{RecursiveMode, Watcher};

use crate::models::ComponentId;
use crate::workspace::Workspace;

pub enum Event {
    /// watching started: the components (with their own directory) as the watch found them - what changes from
    /// here on is reported; what changed before it (since the caller last looked) is this list's to tell
    Ready(Vec<ComponentId>),
    /// components recompiled (ids, files transpiled, ms), or failed (id, error)
    Compiled { ids: Vec<ComponentId>, files: usize, ms: u128, errors: Vec<(ComponentId, String)> },
    /// files of these components changed but nothing compiled (no compiler for them, or the same output): what
    /// shows them (bitx start's UI) refreshes them all the same
    Touched(Vec<ComponentId>),
    /// a change outside any component (workspace.jsonc…): nothing compiled
    Ignored(PathBuf),
    /// .bitmap changed: components added or removed (their directories are watched from now on)
    Components { added: Vec<ComponentId>, removed: Vec<ComponentId> },
    /// .bitmap changed, the same components in it: versions (a snap, a tag), the lane (a switch), a merge
    Bitmap,
    /// another process wrote an IPC event into `<scope>/events` (legacy IpcEvents: `onPostInstall` after an install
    /// elsewhere); `compiled`: the components it recompiled
    Ipc { name: String, compiled: usize },
}

/// Tells the other processes watching this scope (a `bitx watch`, an IDE) that `name` happened: an empty
/// `<scope>/events/<name>` (legacy's IpcEvents.publishIpcEvent).
pub fn publish_event(scope_path: &Path, name: &str) {
    let dir = scope_path.join("events");
    if scope_path.is_dir() && std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join(name), "");
    }
}

/// How often a workspace without a .bitmap re-reads its manifests for added or removed components.
const MANIFEST_RESCAN: Duration = Duration::from_secs(2);

/// How often the component dirs are polled, besides the OS's file events. (A poll of a 500-component workspace's
/// ~7.6k entries took ~0.2 s under load: every second, ~6% of a core; every 2 s, half that, and an edit the OS's
/// events lost is still compiled within ~2 s.)
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// The dirs whose changes are no component's: a change in one is dropped, and the poll doesn't walk them.
const SKIPPED_DIRS: &[&str] = &["node_modules", "dist", ".bit", ".git", "public", "artifacts"];

fn skipped(rel: &Path) -> bool {
    rel.components().any(|c| c.as_os_str().to_str().is_some_and(|n| SKIPPED_DIRS.contains(&n)))
}

/// What the poll compares: a file's modification time and size.
type Stamp = (Option<std::time::SystemTime>, u64);

/// The backup poll: every POLL_INTERVAL, the stamps of what is under the watched roots - but in `SKIPPED_DIRS`, and
/// without following links - compared with the previous poll's; a path that changed, appeared or went is sent. A
/// component dir's node_modules alone (links into node_modules/.pnpm) was most of what notify's PollWatcher walked:
/// following them, half a million entries a second on a 500-component workspace, ~40-70% of a core.
struct Poller {
    state: std::sync::Arc<std::sync::Mutex<PollState>>,
}

#[derive(Default)]
struct PollState {
    /// (root, recursive)
    roots: Vec<(PathBuf, bool)>,
    seen: std::collections::HashMap<PathBuf, Stamp>,
}

impl Poller {
    /// Polls until it's dropped or the receiver is.
    fn new(tx: mpsc::Sender<PathBuf>) -> Result<Poller> {
        let state = std::sync::Arc::new(std::sync::Mutex::new(PollState::default()));
        let weak = std::sync::Arc::downgrade(&state);
        std::thread::Builder::new().name("bitx watch poll".into()).spawn(move || loop {
            std::thread::sleep(POLL_INTERVAL);
            let Some(state) = weak.upgrade() else { break };
            // (locked through the scan: a root added meanwhile takes its baseline after it, not inside it)
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            let mut now = std::collections::HashMap::with_capacity(st.seen.len());
            for (root, recursive) in &st.roots {
                poll_scan(root, *recursive, &mut now);
            }
            let changed = now.iter().filter(|(p, s)| st.seen.get(*p) != Some(*s)).map(|(p, _)| p.clone());
            let gone = st.seen.keys().filter(|p| !now.contains_key(*p)).cloned();
            for p in changed.chain(gone).collect::<Vec<_>>() {
                if tx.send(p).is_err() {
                    return;
                }
            }
            st.seen = now;
        })?;
        Ok(Poller { state })
    }

    /// Polls `root` from now on: what is there now is the baseline (no event for it).
    fn watch(&self, root: &Path, recursive: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut now = std::collections::HashMap::new();
        poll_scan(root, recursive, &mut now);
        st.seen.extend(now);
        st.roots.push((root.to_path_buf(), recursive));
    }
}

/// `root` (followed if it's a link) and, if it's a dir, its entries - all the way down when `recursive` - into
/// `into`: links aren't followed below the root, `SKIPPED_DIRS` aren't entered.
fn poll_scan(root: &Path, recursive: bool, into: &mut std::collections::HashMap<PathBuf, Stamp>) {
    let stamp = |m: &std::fs::Metadata| (m.modified().ok(), m.len());
    let Ok(meta) = std::fs::metadata(root) else { return };
    into.insert(root.to_path_buf(), stamp(&meta));
    if !meta.is_dir() {
        return;
    }
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            if e.file_name().to_str().is_some_and(|n| SKIPPED_DIRS.contains(&n)) {
                continue;
            }
            // (DirEntry::metadata doesn't follow links)
            let Ok(m) = e.metadata() else { continue };
            if recursive && m.is_dir() {
                dirs.push(path.clone());
            }
            into.insert(path, stamp(&m));
        }
    }
}

/// Watch until the process ends, calling `on_event` after each batch of changes (changes within 100 ms are one).
pub fn watch(ws: &Workspace, mut on_event: impl FnMut(Event)) -> Result<()> {
    // in a Bit Cloud cloud workspace: a change Bit Cloud shows (a component's files, .bitmap, workspace.jsonc) tells
    // it, debounced (not the start, nor another process's IPC event: that process tells it itself)
    let mut on_event = |e: Event| {
        let tells_cloud = match &e {
            Event::Compiled { .. } | Event::Touched(_) | Event::Components { .. } | Event::Bitmap => true,
            Event::Ignored(p) => p.file_name().is_some_and(|n| n == crate::workspace::WORKSPACE_JSONC),
            Event::Ready(_) | Event::Ipc { .. } => false,
        };
        if tells_cloud {
            crate::cloud_workspace::changed_while_watching();
        }
        on_event(e)
    };
    let (tx, rx) = mpsc::channel::<PathBuf>();
    let handler = |tx: mpsc::Sender<PathBuf>| {
        move |res: notify::Result<notify::Event>| {
            if let Ok(e) = res {
                if matches!(e.kind, notify::EventKind::Create(_) | notify::EventKind::Modify(_) | notify::EventKind::Remove(_)) {
                    for p in e.paths {
                        let _ = tx.send(p);
                    }
                }
            }
        }
    };
    let mut watcher = notify::recommended_watcher(handler(tx.clone()))?;
    // BITX_WATCH_POLL_ONLY=1: no OS events, the poll alone (how a watch does when FSEvents drops them: tests)
    let os_events = std::env::var("BITX_WATCH_POLL_ONLY").map_or(true, |v| v != "1");
    // a poll of the component dirs (and .bitmap) every second backs the OS events up: FSEvents lags by tens of
    // seconds under heavy disk load (legacy's watcher logs its buffer overflowing, and misses edits), and a change
    // seen twice is compiled once (the compile cache)
    let poller = Poller::new(tx)?;
    // each component's root dir (not the whole workspace: node_modules is huge)
    let component_dirs = |ws: &Workspace| -> Result<Vec<(String, ComponentId)>> {
        let bitmap = ws.bitmap()?;
        let mut dirs: Vec<(String, ComponentId)> = bitmap.entries.iter().filter(|e| e.root_dir() != ".").map(|e| (e.root_dir().to_string(), e.id())).collect();
        dirs.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        Ok(dirs)
    };
    // (a manifest being written right now doesn't parse yet: read again a moment later)
    let mut dirs = {
        let mut tries = 0;
        loop {
            match component_dirs(ws) {
                Ok(d) => break d,
                Err(_) if tries < 50 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(e),
            }
        }
    };
    let mut watched: BTreeSet<String> = BTreeSet::new();
    // macOS: one FSEvents stream on the whole workspace (node_modules' events are dropped by `skipped`): FSEvents
    // watches trees at no per-directory cost, and notify restarts its stream for every path added to it
    let one_stream = cfg!(target_os = "macos");
    let watch_new = |dirs: &[(String, ComponentId)], watched: &mut BTreeSet<String>, watcher: &mut notify::RecommendedWatcher, poller: &Poller| -> Result<()> {
        for (d, _) in dirs {
            // a nested component's dir is covered by its parent's watch
            if watched.contains(d) || watched.iter().any(|w| d.starts_with(&format!("{w}/"))) {
                continue;
            }
            let abs = ws.root.join(d);
            if abs.is_dir() {
                if !one_stream && os_events {
                    watcher.watch(&abs, RecursiveMode::Recursive)?;
                }
                poller.watch(&abs, true);
                watched.insert(d.clone());
            }
        }
        Ok(())
    };
    watch_new(&dirs, &mut watched, &mut watcher, &poller)?;
    // .bitmap: components added or removed (elsewhere than macOS the root itself, not recursively: node_modules is
    // huge for inotify)
    let bitmap_path = ws.root.join(".bitmap");
    if os_events && one_stream {
        watcher.watch(&ws.root, RecursiveMode::Recursive)?;
    } else if os_events {
        let _ = watcher.watch(&ws.root, RecursiveMode::NonRecursive);
    }
    if bitmap_path.is_file() {
        poller.watch(&bitmap_path, false);
    }
    // the scope's IPC events (legacy watchScopeFiles: polled, the scope dir is ignored otherwise)
    let events_dir = ws.scope_path.join("events");
    std::fs::create_dir_all(&events_dir)?;
    poller.watch(&events_dir, false);
    let events_dir = events_dir.canonical().unwrap_or(events_dir);
    // components come from the manifests when there's no .bitmap: a new package (its package.json / Cargo.toml /
    // pyproject.toml),
    // bit.lock or workspace.jsonc changing can add or remove components, and on Linux the root isn't watched
    // recursively - so the manifests are also re-read every couple of seconds (cheap: globs and small files)
    let manifest_mode = ws.is_manifest_mode();
    let defines_components = |p: &Path| -> bool {
        let Ok(rel) = p.strip_prefix(&ws.root) else { return false };
        if skipped(rel) {
            return false;
        }
        rel.file_name().and_then(|n| n.to_str()).is_some_and(|n| matches!(n, ".bitmap" | "bit.lock" | "workspace.jsonc" | "pnpm-workspace.yaml") || crate::toolchain::MANIFESTS.contains(&n))
    };
    // read again now that everything is watched: a component added between the first read and the watchers starting
    // (a `bit add` right as the watch starts) is in neither - the read was before it, the watchers came after it (the
    // poller takes the changed .bitmap as its baseline) - so Ready names it, and later changes come as events
    if let Ok(now) = component_dirs(ws) {
        if now != dirs {
            let _ = watch_new(&now, &mut watched, &mut watcher, &poller);
            dirs = now;
        }
    }
    on_event(Event::Ready(dirs.iter().map(|(_, id)| id.clone()).collect()));
    let mut last_rediscover = Instant::now();
    // one env host for the watch's compiles (Node and the env's compiler loaded once, not per edit)
    let host = crate::env_host::EnvHost::for_workspace(ws);
    // (loaded beside the loop: the first edit doesn't wait for Node and the env's compilers, and edits that don't
    // need them aren't held up - a compile that does waits on the host's lock)
    std::thread::scope(|s| -> Result<()> {
        s.spawn(|| crate::compile::warm_host(ws, &host));
        loop {
            let first = if manifest_mode {
                match rx.recv_timeout(MANIFEST_RESCAN) {
                    Ok(p) => Some(p),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(e) => return Err(e.into()),
                }
            } else {
                Some(rx.recv()?)
            };
            let mut paths: Vec<PathBuf> = first.into_iter().collect();
            let until = Instant::now() + Duration::from_millis(100);
            while let Some(left) = until.checked_duration_since(Instant::now()) {
                match rx.recv_timeout(left) {
                    Ok(p) => paths.push(p),
                    Err(_) => break,
                }
            }
            let rescan_due = manifest_mode && last_rediscover.elapsed() >= MANIFEST_RESCAN;
            if rescan_due || paths.iter().any(|p| p == &bitmap_path || defines_components(p)) {
                last_rediscover = Instant::now();
                if let Ok(now) = component_dirs(ws) {
                    let before: BTreeSet<ComponentId> = dirs.iter().map(|(_, id)| id.clone()).collect();
                    let after: BTreeSet<ComponentId> = now.iter().map(|(_, id)| id.clone()).collect();
                    let added: Vec<ComponentId> = after.difference(&before).cloned().collect();
                    let removed: Vec<ComponentId> = before.difference(&after).cloned().collect();
                    let _ = watch_new(&now, &mut watched, &mut watcher, &poller);
                    dirs = now;
                    if !added.is_empty() || !removed.is_empty() {
                        if !added.is_empty() {
                            let only: Vec<String> = added.iter().map(|i| i.to_string()).collect();
                            let _ = crate::compile::compile_with(ws, &only, false, &host);
                        }
                        on_event(Event::Components { added, removed });
                    } else if paths.iter().any(|p| p == &bitmap_path) {
                        on_event(Event::Bitmap);
                    }
                }
            }
            let mut events: BTreeSet<String> = BTreeSet::new();
            for p in &paths {
                let in_events = p.parent().is_some_and(|d| d.canonical().is_ok_and(|d| d == events_dir));
                if let (true, Some(name)) = (in_events, p.file_name()) {
                    events.insert(name.to_string_lossy().to_string());
                }
            }
            for name in events {
                // an install elsewhere may have replaced the components' packages: what's stale compiles again
                let compiled = if name == "onPostInstall" {
                    // (the install may have replaced the compilers' packages too)
                    host.restart();
                    crate::compile::compile_with(ws, &[], false, &host).map(|r| r.compiled).unwrap_or(0)
                } else {
                    0
                };
                on_event(Event::Ipc { name, compiled });
            }
            let mut ids: BTreeSet<ComponentId> = BTreeSet::new();
            for p in &paths {
                if p == &bitmap_path {
                    continue;
                }
                let Ok(rel) = p.strip_prefix(&ws.root) else { continue };
                if skipped(rel) {
                    continue;
                }
                // (with '/' like the .bitmap's root dirs: on Windows the OS reports remote-scope\comp1\index.js)
                let rel = rel.to_string_lossy().replace('\\', "/");
                match dirs.iter().find(|(d, _)| rel.starts_with(&format!("{d}/"))) {
                    Some((_, id)) => {
                        ids.insert(id.clone());
                    }
                    None => on_event(Event::Ignored(p.clone())),
                }
            }
            if ids.is_empty() {
                continue;
            }
            let t = Instant::now();
            let only: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
            let (compiled, files, errors) = match crate::compile::compile_with(ws, &only, false, &host) {
                Ok(r) => (r.compiled, r.files, r.errors),
                Err(e) => (0, 0, ids.iter().map(|i| (i.clone(), format!("{e:#}"))).collect()),
            };
            // nothing compiled: a file whose content didn't change (a late event of the startup, an editor's touch), or a
            // component nothing compiles (a plain package) - no compile to report, but its files may be new
            if compiled == 0 && errors.is_empty() {
                on_event(Event::Touched(ids.into_iter().collect()));
                continue;
            }
            on_event(Event::Compiled { ids: ids.into_iter().collect(), files, ms: t.elapsed().as_millis(), errors });
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_poll_sees_a_component_file_change_but_not_its_node_modules() {
        let root = std::env::temp_dir().join(format!("bitx-watch-poll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let file = root.join("comp/index.ts");
        let dep = root.join("comp/node_modules/dep/index.js");
        std::fs::create_dir_all(dep.parent().unwrap()).unwrap();
        std::fs::write(&file, "export const a = 1;\n").unwrap();
        std::fs::write(&dep, "module.exports = 1;\n").unwrap();
        let (tx, rx) = mpsc::channel();
        let poller = Poller::new(tx).unwrap();
        poller.watch(&root.join("comp"), true);
        assert!(!poller.state.lock().unwrap().seen.contains_key(&dep), "node_modules was walked");
        std::fs::write(&dep, "module.exports = 2;\n").unwrap();
        std::fs::write(&file, "export const a = 22;\n").unwrap();
        let mut got = Vec::new();
        let until = Instant::now() + POLL_INTERVAL * 5;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(p) => {
                    let done = p == file;
                    got.push(p);
                    if done {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(got.contains(&file), "{got:?}");
        assert!(!got.iter().any(|p| p.components().any(|c| c.as_os_str() == "node_modules")), "{got:?}");
    }
}
