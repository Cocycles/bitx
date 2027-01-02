//! Component previews: each env's own dev server, run from its package by preview_host.js (no Bit runtime).
//! Envs whose previews build the same way share one server (their getDevEnvId); a server starts on the first
//! request for it, from entry files bitx generates the way Bit's preview aspect does: one link file per preview
//! type (compositions, overview) mapping the server's components to their compiled modules, and the preview
//! runtime entry (the prebuilt bundle @teambit/preview ships).

use std::collections::{BTreeMap, HashMap, HashSet};
use crate::platform::Canonical;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use super::model::{Comp, Snapshot};

pub(crate) const SCRIPT: &str = include_str!("preview_host.js");

#[derive(Clone)]
struct EnvInfo {
    dir: PathBuf,
    mounter: Option<String>,
    docs_template: Option<String>,
    host_dependencies: Value,
}

#[derive(Clone)]
struct Group {
    /// the server's id: its first env (by the workspace's component order)
    main: String,
    envs: Vec<String>,
    /// bitx's default preview (envs that run only on Bit's runtime)
    default: bool,
    /// the dev env id its envs share (getDevEnvId; None for the default preview)
    key: Option<String>,
}

/// The envs planned so far and their servers. Only ever grows: a group keeps its index (running servers are
/// keyed by it), an env its group.
#[derive(Default)]
struct Plan {
    envs: HashMap<String, EnvInfo>,
    groups: Vec<Group>,
    /// env (with version) → its group
    by_env: HashMap<String, usize>,
}

impl Plan {
    /// the group previewing `env`'s components: its own, else - an env not planned (yet) - the default preview
    fn group_for(&self, env: &str) -> Option<usize> {
        self.by_env.get(env).copied().or_else(|| self.groups.iter().position(|g| g.default))
    }

    /// `/preview/<main env>/…` → its group
    fn group_of(&self, path: &str) -> Option<usize> {
        let rest = path.strip_prefix("/preview/").or_else(|| path.strip_prefix("/_hmr/"))?;
        self.groups.iter().position(|g| rest == g.main || rest.starts_with(&format!("{}/", g.main)))
    }

    /// a server as the terminal shows it
    fn display(&self, i: usize) -> String {
        let g = &self.groups[i];
        if g.default { "default preview (core & aspect envs)".to_string() } else { super::console::short_env(&g.main) }
    }
}

/// What planning envs at runtime did (`Previews::plan_new`)
#[derive(Default)]
pub struct Planned {
    /// env → the server previewing it (its display name)
    pub envs: Vec<(String, String)>,
    /// servers new since: (index, display name)
    pub servers: Vec<(usize, String)>,
    /// envs left without a preview server, and why
    pub failed: Vec<(String, String)>,
    /// envs not installed yet (planned once they are)
    pub missing: Vec<String>,
}
#[derive(Default)]
struct Server {
    state: Mutex<ServerState>,
    changed: Condvar,
}

#[derive(Default)]
struct ServerState {
    port: Option<u16>,
    failed: Option<String>,
    child: Option<Child>,
}

pub enum Poll {
    Ready(u16),
    /// starting: the server's main env
    Starting(String),
    Failed(String),
}

pub struct Previews {
    root: PathBuf,
    node: Option<PathBuf>,
    script: PathBuf,
    plan: RwLock<Plan>,
    /// envs planned at runtime, being planned, or found without a preview: not asked again
    asked: Mutex<HashSet<String>>,
    /// envs reported as not installed (said once)
    missing: Mutex<HashSet<String>>,
    /// one planning at a time (the default preview is added once)
    planning: Mutex<()>,
    servers: Mutex<HashMap<usize, Arc<Server>>>,
    /// ports handed to servers (servers start in parallel: a free port must not be given twice)
    ports: Mutex<std::collections::HashSet<u16>>,
    /// once per process, like Bit's (the link files' names)
    stamp: u128,
    /// dev server processes started before the workspace was loaded (`prewarm`), by the server they're for
    prewarmed: Mutex<HashMap<usize, Child>>,
    /// the component packages (real paths) start's compile rewrote after `prewarm`: a prewarmed process that loaded
    /// code from one is stale
    recompiled: Mutex<Vec<PathBuf>>,
}

impl Drop for Previews {
    fn drop(&mut self) {
        for s in self.servers.lock().unwrap().values() {
            if let Some(mut c) = s.state.lock().unwrap().child.take() {
                let _ = c.kill();
            }
        }
        for (_, mut c) in self.prewarmed.lock().unwrap().drain() {
            stop(&mut c);
        }
    }
}

/// The preview host script, where every start in the workspace finds it: node_modules/.cache/bitx/preview, named by
/// its content (written once - not a file per process in the system's temp dir, which kept them all, and where a
/// busy one made creating a file take seconds)
fn host_script(root: &Path) -> PathBuf {
    let dir = root.join("node_modules/.cache/bitx/preview");
    let script = dir.join(format!("host-{}.cjs", &crate::hash::sha1_hex(SCRIPT.as_bytes())[..16]));
    if std::fs::read(&script).ok().as_deref() != Some(SCRIPT.as_bytes()) {
        let _ = std::fs::create_dir_all(&dir);
        if crate::platform::write_replacing(&script, SCRIPT.as_bytes()).is_err() {
            // (a workspace bitx can't write into: the temp dir)
            let tmp = std::env::temp_dir().join(format!("bitx-preview-host-{}.cjs", std::process::id()));
            let _ = std::fs::write(&tmp, SCRIPT);
            return tmp;
        }
    }
    script
}

/// The servers the last start warmed (node_modules/.cache/bitx/preview/warm.json): what `prewarm` starts next time
fn warm_file(root: &Path) -> PathBuf {
    root.join("node_modules/.cache/bitx/preview/warm.json")
}

/// What a dev server's process is started with: the env it loads before it gets the rest of its job
fn pre_job(main: &str, dir: &Path, default: bool) -> Value {
    json!({ "id": main, "dir": dir, "isDefault": default })
}

/// A dev server's Node process for `pre` (`pre_job`): it loads the env, then waits for its job on stdin. Its output
/// goes to start's log.
fn spawn_server(node: &Path, script: &Path, root: &Path, pre: &Value) -> Result<Child> {
    let log = std::fs::OpenOptions::new().create(true).append(true).open(root.join("node_modules/.cache/bitx/start.log")).ok();
    let mut cmd = crate::env_host::node_command(node);
    // (its own group: its workers go with it, see `children`)
    crate::children::own_tree(&mut cmd);
    // its servers on this machine only (`bitx start` proxies them): not started without that
    crate::node_env::listen_on_loopback(&mut cmd)?;
    let mut child = cmd
        .arg("--max-old-space-size=4096")
        .arg(script)
        .arg("serve")
        .arg(root)
        .arg(pre.to_string())
        .current_dir(root)
        // its job, then bitx's word that files changed (see `compiled`)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", node.display()))?;
    // stopped with bitx, however bitx ends (a closed terminal, a kill): see `children`
    crate::children::register_tree(&child);
    if let Some(err) = child.stderr.take() {
        let name = if pre["isDefault"].as_bool() == Some(true) { "default preview".to_string() } else { format!("preview {}", pre["id"].as_str().unwrap_or("?")) };
        std::thread::spawn(move || {
            let mut log = log;
            crate::diag::host::HostLog::tee(name, err, |bytes| {
                if let Some(f) = log.as_mut() {
                    use std::io::Write;
                    let _ = f.write_all(bytes);
                }
            })
        });
    }
    Ok(child)
}

/// A dev server's job, as the first line on its stdin
fn send_job(c: &mut Child, line: &str) -> Result<()> {
    use std::io::Write;
    let stdin = c.stdin.as_mut().ok_or_else(|| anyhow!("the dev server has no stdin"))?;
    stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).context("sending the dev server its job")
}

fn stop(c: &mut Child) {
    crate::children::kill_tree(c);
    let _ = c.wait();
    crate::children::unregister_tree(c.id());
}

/// Dev server processes started at the very start of `bitx start` (before compiling and loading the workspace): the
/// servers the last start warmed, each loading its env meanwhile - most of a dev server's start when its build is
/// cached. `Previews::claim_prewarmed` gives those still planned the same way to their servers; the rest are
/// stopped. With them, the compile cache as it was when they started: what start's compile rewrites since (a
/// workspace env, a component it loads) makes a process that loaded it stale, and its server starts a new one.
struct Prewarm {
    procs: Vec<(Value, Child)>,
    compiled: Option<serde_json::Map<String, Value>>,
}
static PREWARMED: Mutex<Option<Prewarm>> = Mutex::new(None);

/// The compile cache's entries (package → content key: compile.rs's `CACHE`)
fn compile_cache(root: &Path) -> Option<serde_json::Map<String, Value>> {
    std::fs::read(root.join("node_modules").join(crate::compile::CACHE)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned())
}

/// Start the dev server processes the last start in `root` warmed (see `PREWARMED`); `BITX_PREVIEW_PREWARM=0` doesn't.
pub fn prewarm(root: &Path) {
    if std::env::var_os("BITX_PREVIEW_PREWARM").is_some_and(|v| v == "0") {
        return;
    }
    let real = root.canonical().unwrap_or_else(|_| root.to_path_buf());
    let Some(list) = std::fs::read(warm_file(&real)).ok().and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok()) else { return };
    let Some(node) = crate::env_host::node_binary() else { return };
    let script = host_script(&real);
    // (read before any process starts: what changes after is what they may have loaded as it was)
    let compiled = compile_cache(&real);
    let mut procs = Vec::new();
    for pre in list.into_iter().take(4) {
        // (an env no longer where it was installed: nothing to load)
        if !pre["dir"].as_str().is_some_and(|d| Path::new(d).is_dir()) {
            continue;
        }
        if let Ok(c) = spawn_server(&node, &script, &real, &pre) {
            procs.push((pre, c));
        }
    }
    *PREWARMED.lock().unwrap() = Some(Prewarm { procs, compiled });
}

/// The install's background step (`__warm-env-data`) for `bitx start`: the workspace's envs asked how they preview,
/// as start asks them (`Previews::plan`), their answers cached - an install that resolved other packages leaves
/// none, and asking them is most of the next start's wait (seconds per env). A start meanwhile waits for these
/// answers (`probe_lock`). Returns the preview servers planned.
pub fn warm_probes(ws: crate::workspace::Workspace) -> Result<usize> {
    let model = super::model::Model::load(ws)?;
    let snap = model.snapshot();
    Ok(Previews::plan(&model.ws.root, &snap).server_count())
}

/// An installed env's package: the workspace's link for a workspace env, else its version in node_modules/.pnpm.
fn env_dir(root: &Path, snap: &Snapshot, env: &str) -> Option<PathBuf> {
    let (id, version) = env.rsplit_once('@').filter(|(b, _)| !b.is_empty()).unwrap_or((env, ""));
    let pkg = crate::deps::detect::component_package_name(&crate::models::ComponentId::parse(id).0);
    let linked = root.join("node_modules").join(&pkg);
    if snap.find(id).is_some() || version.is_empty() {
        return linked.join("package.json").exists().then_some(linked);
    }
    let pkg_version = if crate::hash::is_hash(version) { format!("0.0.0-{version}") } else { version.to_string() };
    // the copy the current install uses (its graph): node_modules/.pnpm also keeps copies a running dev server
    // still needed when the install ran, with dependencies from an older resolution
    let graph: Option<Value> = std::fs::read(root.join("node_modules").join(crate::install::GRAPH_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let node = format!("{pkg}@{pkg_version}");
    let installed = graph.as_ref().and_then(|g| g["nodes"].as_object()).and_then(|nodes| {
        nodes
            .iter()
            .filter(|(id, _)| *id == &node || id.starts_with(&format!("{node}(")))
            .max_by_key(|(id, deps)| (deps.as_array().map(|a| a.len()).unwrap_or(0), std::cmp::Reverse(id.len())))
            .map(|(id, _)| root.join("node_modules/.pnpm").join(crate::install::node_dir(id)).join("node_modules").join(&pkg))
            .filter(|p| p.join("dist").is_dir())
    });
    if installed.is_some() {
        return installed;
    }
    let prefix = format!("{}@{pkg_version}", pkg.replace('/', "+"));
    let mut found: Vec<PathBuf> = std::fs::read_dir(root.join("node_modules/.pnpm"))
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n == prefix || n.starts_with(&format!("{prefix}_"))
        })
        .map(|e| e.path().join("node_modules").join(&pkg))
        .filter(|p| p.join("dist").is_dir())
        .collect();
    found.sort();
    found.into_iter().next().or_else(|| linked.join("package.json").exists().then_some(linked))
}

impl Previews {
    /// Ask every env the workspace's components use how it previews (in parallel), and group them into servers.
    pub fn plan(root: &Path, snap: &Snapshot) -> Previews {
        // the real path: bundler rules match the files' resolved paths (macOS's /tmp is /private/tmp)
        let real = root.canonical().unwrap_or_else(|_| root.to_path_buf());
        let node = crate::env_host::node_binary();
        let script = host_script(&real);
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let previews = Previews {
            root: real,
            node,
            script,
            plan: RwLock::new(Plan::default()),
            asked: Mutex::new(HashSet::new()),
            missing: Mutex::new(HashSet::new()),
            planning: Mutex::new(()),
            servers: Mutex::new(HashMap::new()),
            ports: Mutex::new(Default::default()),
            stamp,
            prewarmed: Mutex::new(HashMap::new()),
            recompiled: Mutex::new(Vec::new()),
        };
        let mut order: Vec<String> = Vec::new();
        for c in &snap.comps {
            if let Some(e) = &c.report.env {
                if !order.contains(e) {
                    order.push(e.clone());
                }
            }
        }
        previews.add(snap, &order);
        // planned once: an env left without a preview isn't asked again
        previews.asked.lock().unwrap().extend(order);
        previews
    }

    /// Plan `order`'s envs: ask each how it previews (in parallel), then place it with the group of its dev env
    /// id, else in a new group (in `order`); an env that runs only on Bit's runtime (core envs, envs written as
    /// Bit aspects, envs not installed) with bitx's default preview. Returns the envs left without a preview
    /// server, and why.
    fn add(&self, snap: &Snapshot, order: &[String]) -> Vec<(String, String)> {
        let root = self.root.as_path();
        let jobs: Vec<(String, PathBuf)> = order.iter().filter_map(|e| env_dir(root, snap, e).map(|d| (e.clone(), d))).collect();
        // what an env answered last time, while nothing it answers from changed: Node loading each env's code
        // (its bundler, its plugins) is most of start's wait before the URL - seconds warm, tens of them cold
        // (read under the lock: answers another bitx is asking now are waited for, then read)
        let lock = probe_lock(root);
        let mut cache = ProbeCache::load(root);
        let (mut answers, mut ask): (Vec<Value>, Vec<(String, PathBuf)>) = (Vec::new(), Vec::new());
        // a bitx upgraded since (its probe script is another): the last answers now, asked again behind start
        let mut recheck: Vec<(String, PathBuf, Value)> = Vec::new();
        for (e, d) in &jobs {
            match cache.get(e, d) {
                Some(a) => answers.push(a),
                None => match cache.get_stale(e, d) {
                    Some(a) => {
                        answers.push(a.clone());
                        recheck.push((e.clone(), d.clone(), a));
                    }
                    None => ask.push((e.clone(), d.clone())),
                },
            }
        }
        if !recheck.is_empty() {
            crate::progress::log_file(&format!("preview: {} env(s) planned from the previous bitx's answers, asked again in the background", recheck.len()));
            if let Some(node) = self.node.clone() {
                let (script, root) = (self.script.clone(), self.root.clone());
                std::thread::spawn(move || recheck_answers(&node, &script, &root, recheck));
            }
        }
        let dirs: HashMap<String, PathBuf> = jobs.into_iter().collect();
        if let Some(node) = self.node.as_ref().filter(|_| !ask.is_empty()) {
            let t = std::time::Instant::now();
            let chunks: Vec<Vec<(String, PathBuf)>> = ask.chunks(ask.len().div_ceil(4).max(1)).map(|c| c.to_vec()).collect();
            let fresh: Vec<Value> = std::thread::scope(|s| {
                let handles: Vec<_> = chunks.into_iter().map(|chunk| s.spawn(|| probe(node, &self.script, root, chunk))).collect();
                handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
            });
            for a in &fresh {
                if let Some(dir) = a["id"].as_str().and_then(|id| dirs.get(id)) {
                    cache.put(a, dir);
                }
            }
            crate::progress::log_file(&format!("preview: asked {} env(s) how they preview ({} answered from the cache) in {} ms", ask.len(), answers.len(), t.elapsed().as_millis()));
            answers.extend(fresh);
        }
        let mut infos: HashMap<String, (String, EnvInfo)> = HashMap::new();
        let mut why: HashMap<String, String> = HashMap::new();
        for a in answers {
            let Some(id) = a["id"].as_str() else { continue };
            if let Some(err) = a["error"].as_str() {
                if !err.starts_with("Error: no *.bit-env.js") && err != "no preview" {
                    super::console::get().detail(&format!("{id} has no preview server: {err}"));
                    // (its components go to the default preview, or have none: why, in bitx.log)
                    crate::progress::log_file(&format!("preview: {id} has no preview server of its own: {}", crate::progress::clip(&err, crate::diag::host::MAX_MESSAGE)));
                }
                why.insert(id.to_string(), err.lines().next().unwrap_or(err).to_string());
                continue;
            }
            let Some(key) = a["devEnvId"].as_str() else { continue };
            infos.insert(id.to_string(), (key.to_string(), env_info(dirs[id].clone(), &a)));
        }
        let has_default = self.plan.read().unwrap().groups.iter().any(|g| g.default);
        let fallback: Vec<String> = order.iter().filter(|e| !infos.contains_key(*e)).cloned().collect();
        // the default preview, probed once: the rspack React preview with its own mounter and docs page
        let default = match (&self.node, fallback.is_empty() || has_default) {
            (Some(node), false) => super::runtime::default_preview(root).and_then(|pkg| {
                let key = stamp(&pkg.join("package.json")).map(|s| format!("default|{}|{s}", pkg.display()));
                let a = key.as_ref().and_then(|k| cache.entries.get(k).cloned()).or_else(|| {
                    let a = probe_default(node, &self.script, root, &pkg).filter(|a| a["error"].is_null())?;
                    if let Some(k) = key.clone() {
                        cache.insert(k, a.clone());
                    }
                    Some(a)
                })?;
                Some(env_info(pkg, &a))
            }),
            _ => None,
        };
        cache.save();
        drop(lock);
        let mut plan = self.plan.write().unwrap();
        // groups by dev env id, in the order their envs first appear
        for e in order {
            let Some((key, info)) = infos.remove(e) else { continue };
            let i = match plan.groups.iter().position(|g| g.key.as_deref() == Some(key.as_str())) {
                Some(i) => i,
                None => {
                    plan.groups.push(Group { main: e.clone(), envs: vec![], default: false, key: Some(key) });
                    plan.groups.len() - 1
                }
            };
            plan.groups[i].envs.push(e.clone());
            plan.by_env.insert(e.clone(), i);
            plan.envs.insert(e.clone(), info);
        }
        if fallback.is_empty() {
            return vec![];
        }
        let i = match (plan.groups.iter().position(|g| g.default), default) {
            (Some(i), _) => i,
            (None, Some(info)) => {
                plan.groups.push(Group { main: fallback[0].clone(), envs: vec![], default: true, key: None });
                plan.envs.insert(fallback[0].clone(), info);
                plan.groups.len() - 1
            }
            (None, None) => {
                let reason = |e: &String| why.get(e).cloned().unwrap_or_else(|| "it runs on Bit's runtime only, and bitx's default preview isn't available".into());
                return fallback.iter().map(|e| (e.clone(), reason(e))).collect();
            }
        };
        let info = plan.envs[&plan.groups[i].main].clone();
        for e in fallback {
            plan.groups[i].envs.push(e.clone());
            plan.by_env.insert(e.clone(), i);
            plan.envs.insert(e, info.clone());
        }
        vec![]
    }

    /// The envs the workspace's components use that aren't planned (new since start), not asked yet.
    pub fn unplanned(&self, snap: &Snapshot) -> Vec<String> {
        let plan = self.plan.read().unwrap();
        let asked = self.asked.lock().unwrap();
        let mut out: Vec<String> = Vec::new();
        for e in snap.comps.iter().filter_map(|c| c.report.env.as_ref()) {
            if !plan.by_env.contains_key(e) && !asked.contains(e) && !out.contains(e) {
                out.push(e.clone());
            }
        }
        out
    }

    /// Plan envs new since start (`unplanned`) - Node runs each env's code: off the watch thread. Servers running
    /// keep running; a new env joins the server of its dev env id (its next build has the env's components),
    /// else gets a new server. An env not installed yet is left for later: planned once it is.
    pub fn plan_new(&self, snap: &Snapshot, envs: &[String]) -> Planned {
        let mut out = Planned::default();
        let root = self.root.as_path();
        // a core env is never installed: it previews with the default preview
        let (installed, missing): (Vec<String>, Vec<String>) = envs.iter().cloned().partition(|e| crate::deps::core_aspects::is_core_env(e) || env_dir(root, snap, e).is_some());
        let mut said = self.missing.lock().unwrap();
        out.missing = missing.into_iter().filter(|e| said.insert(e.clone())).collect();
        drop(said);
        if installed.is_empty() {
            return out;
        }
        // each env once, however many events ask for it while it's being planned
        let installed: Vec<String> = {
            let mut asked = self.asked.lock().unwrap();
            installed.into_iter().filter(|e| asked.insert(e.clone())).collect()
        };
        if installed.is_empty() {
            return out;
        }
        let _one = self.planning.lock().unwrap();
        let before = self.server_count();
        out.failed = self.add(snap, &installed);
        let plan = self.plan.read().unwrap();
        out.envs = installed.iter().filter_map(|e| plan.by_env.get(e).map(|i| (e.clone(), plan.display(*i)))).collect();
        out.servers = (before..plan.groups.len()).map(|i| (i, plan.display(i))).collect();
        out
    }

    pub fn server_count(&self) -> usize {
        self.plan.read().unwrap().groups.len()
    }

    /// a server as the terminal shows it
    pub fn display(&self, i: usize) -> String {
        self.plan.read().unwrap().display(i)
    }

    /// the components server `i` previews
    pub fn components_of(&self, i: usize, snap: &Snapshot) -> usize {
        let plan = self.plan.read().unwrap();
        snap.comps.iter().filter(|c| c.report.env.as_ref().is_some_and(|e| plan.groups[i].envs.contains(e))).count()
    }

    /// every server: (display name, components it previews)
    pub fn listing(&self, snap: &Snapshot) -> Vec<(usize, String, usize)> {
        let mut out: Vec<(usize, String, usize)> = (0..self.server_count()).map(|i| (i, self.display(i), self.components_of(i, snap))).collect();
        out.sort_by_key(|(_, _, n)| std::cmp::Reverse(*n));
        out
    }

    /// the server (its main env) previewing `env`'s components: its env's, else - an env not planned (yet) -
    /// the default preview, when there is one
    pub fn server_for(&self, env: &str) -> Option<String> {
        let plan = self.plan.read().unwrap();
        plan.group_for(env).map(|i| plan.groups[i].main.clone())
    }

    /// `/preview/<main env>/…` → that server's port, started (and listening) first
    pub fn port_for_path(&self, path: &str, snap: &Snapshot) -> Option<Result<u16>> {
        let i = self.plan.read().unwrap().group_of(path)?;
        Some(self.ensure(i, snap))
    }

    /// The server for `path` without waiting: its port once listening, else whether it's starting (`start`:
    /// the caller should start it - group index) - a held request would block the browser's few connections,
    /// and every other preview behind it
    pub fn poll(&self, path: &str) -> Option<(Poll, Option<usize>)> {
        let (i, main) = {
            let plan = self.plan.read().unwrap();
            let i = plan.group_of(path)?;
            (i, plan.groups[i].main.clone())
        };
        let server = self.servers.lock().unwrap().get(&i).cloned();
        Some(match server {
            Some(s) => {
                let st = s.state.lock().unwrap();
                match (&st.port, &st.failed) {
                    (Some(p), _) => (Poll::Ready(*p), None),
                    (_, Some(e)) => (Poll::Failed(e.clone()), None),
                    _ => (Poll::Starting(main), None),
                }
            }
            None => (Poll::Starting(main), Some(i)),
        })
    }

    /// Servers to start right away: all of them when there are few; else the largest, until they preview most
    /// of the workspace's components (each is a Node process: the long tail starts when first viewed)
    pub fn to_warm(&self, snap: &Snapshot) -> Vec<usize> {
        const ALL_UNDER: usize = 4;
        const MAX_WARM: usize = 4;
        const COVERAGE: f64 = 0.8;
        let mut order: Vec<(usize, usize)> = (0..self.server_count()).map(|i| (i, self.components_of(i, snap))).collect();
        order.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        if order.len() <= ALL_UNDER {
            return order.into_iter().map(|(i, _)| i).collect();
        }
        let total: usize = order.iter().map(|(_, n)| n).sum();
        let mut covered = 0;
        let mut out = Vec::new();
        for (i, n) in order {
            if out.len() >= MAX_WARM || (covered as f64) >= COVERAGE * total as f64 {
                break;
            }
            covered += n;
            out.push(i);
        }
        out
    }

    /// The servers `warm` (about to start) take the processes `prewarm` started for them - the same env, from the same
    /// directory - and the rest are stopped; `warm` is what the next start prewarms.
    pub fn claim_prewarmed(&self, warm: &[usize]) {
        let pres: Vec<(usize, Value)> = {
            let plan = self.plan.read().unwrap();
            warm.iter().filter_map(|&i| plan.envs.get(&plan.groups[i].main).map(|e| (i, pre_job(&plan.groups[i].main, &e.dir, plan.groups[i].default)))).collect()
        };
        let (mut started, before) = match PREWARMED.lock().unwrap().take() {
            Some(p) => (p.procs, p.compiled),
            None => (Vec::new(), None),
        };
        // the packages compiled since they started (all of them, when there was no compile cache yet)
        let before = before.unwrap_or_default();
        *self.recompiled.lock().unwrap() = compile_cache(&self.root)
            .unwrap_or_default()
            .iter()
            .filter(|(pkg, key)| before.get(*pkg) != Some(*key))
            .map(|(pkg, _)| {
                let dir = self.root.join("node_modules").join(pkg);
                dir.canonical().unwrap_or(dir)
            })
            .collect();
        let mut claimed = self.prewarmed.lock().unwrap();
        for (i, pre) in &pres {
            if let Some(at) = started.iter().position(|(p, _)| p == pre) {
                claimed.insert(*i, started.remove(at).1);
            }
        }
        for (_, mut c) in started {
            stop(&mut c);
        }
        let list = Value::Array(pres.into_iter().map(|(_, p)| p).collect());
        let file = warm_file(&self.root);
        if std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).as_ref() != Some(&list) {
            if let Some(d) = file.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = crate::platform::write_replacing(&file, list.to_string().as_bytes());
        }
    }

    pub fn ensure(&self, i: usize, snap: &Snapshot) -> Result<u16> {
        let (server, start) = {
            let mut servers = self.servers.lock().unwrap();
            match servers.get(&i) {
                Some(s) => (s.clone(), false),
                None => {
                    let s = Arc::new(Server::default());
                    servers.insert(i, s.clone());
                    (s, true)
                }
            }
        };
        if start {
            if let Err(e) = self.start(i, snap, &server) {
                let mut st = server.state.lock().unwrap();
                st.failed = Some(format!("{e:#}"));
                server.changed.notify_all();
            }
        }
        let mut st = server.state.lock().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(180);
        loop {
            if let Some(p) = st.port {
                return Ok(p);
            }
            if let Some(e) = &st.failed {
                return Err(anyhow!("{e}"));
            }
            let left = deadline.checked_duration_since(std::time::Instant::now()).ok_or_else(|| anyhow!("the preview server didn't start in 3 minutes"))?;
            st = server.changed.wait_timeout(st, left).unwrap().0;
        }
    }

    fn start(&self, i: usize, snap: &Snapshot, server: &Arc<Server>) -> Result<()> {
        let node = self.node.as_ref().ok_or_else(|| anyhow!("Node.js is needed for previews (none found on PATH)"))?;
        let (g, main, entry, display) = {
            let plan = self.plan.read().unwrap();
            let g = plan.groups[i].clone();
            let main = plan.envs[&g.main].clone();
            (g, main, self.write_entries(&plan, i, snap)?, plan.display(i))
        };
        // free on every interface the dev server may listen on (it binds `::`)
        let port = {
            let mut taken = self.ports.lock().unwrap();
            // Bit's preview range first; when it's full (other workspaces' servers), any free port the OS gives
            let p = (3300..3400)
                .find(|p| !taken.contains(p) && super::server::port_free(*p))
                .or_else(|| {
                    (0..20).find_map(|_| {
                        let p = std::net::TcpListener::bind(("127.0.0.1", 0)).ok()?.local_addr().ok()?.port();
                        (!taken.contains(&p) && super::server::port_free(p)).then_some(p)
                    })
                })
                .ok_or_else(|| anyhow!("no free port for a preview server"))?;
            taken.insert(p);
            p
        };
        let job = json!({
            "id": g.main,
            "related": g.envs.iter().filter(|e| **e != g.main).collect::<Vec<_>>(),
            "dir": main.dir,
            "entry": entry,
            "port": port,
            "hostDependencies": main.host_dependencies,
            "isDefault": g.default,
            // the default preview's host dependencies (react…) come from the project that installed it - the
            // workspace, or bitx's own install in ~/.bitx - not from the package's own dependencies
            "hostRootDir": if g.default { host_root(&main.dir) } else { None },
            "packages": snap.comps.iter().map(|c| crate::deps::detect::component_package_name(&c.id)).collect::<Vec<_>>(),
            // its bundler's persistent cache: node_modules/.cache/bitx/<bundler>/<cacheName>-<n> (cleared by name below)
            "cacheName": cache_name(&g.main),
        });
        let console = super::console::get();
        console.server(&display, super::console::State::Compiling(std::time::Instant::now()));
        let pre = pre_job(&g.main, &main.dir, g.default);
        // the process `prewarm` started for this server (its env loaded meanwhile), else a new one; then its job
        let spawn = {
            let (node, script, root, pre) = (node.clone(), self.script.clone(), self.root.clone(), pre.clone());
            move || spawn_server(&node, &script, &root, &pre)
        };
        let job_line = format!("{job}\n");
        let fresh = {
            let job_line = job_line.clone();
            move || -> Result<Child> {
                let mut c = spawn()?;
                if let Err(e) = send_job(&mut c, &job_line) {
                    stop(&mut c);
                    return Err(e);
                }
                Ok(c)
            }
        };
        let prewarmed = self.prewarmed.lock().unwrap().remove(&i);
        console.detail(&format!("[preview] {display}: {}", if prewarmed.is_some() { "the process started with bitx start takes its job" } else { "starting its process" }));
        // a prewarmed process is told what was compiled since it started: it's stale if it loaded any of it
        let mut pre_job_value = job.clone();
        pre_job_value["recompiled"] = json!(*self.recompiled.lock().unwrap());
        let mut child = match prewarmed {
            Some(mut c) => match send_job(&mut c, &format!("{pre_job_value}\n")) {
                Ok(()) => c,
                // (gone meanwhile: a new one)
                Err(_) => {
                    stop(&mut c);
                    fresh()?
                }
            },
            None => fresh()?,
        };
        let mut out = child.stdout.take().unwrap();
        let mut pid = child.id();
        server.state.lock().unwrap().child = Some(child);
        let (server, name, mut t0, root, main_env) = (server.clone(), display, std::time::Instant::now(), self.root.clone(), g.main.clone());
        std::thread::spawn(move || {
            let mut first = true;
            let mut retried = false;
            // crashes after a first build, the last one's time (a minute without one starts the count again)
            let (mut crashes, mut last_crash) = (0u32, None::<std::time::Instant>);
            let mut stale: Option<String> = None;
            loop {
                for line in BufReader::new(&mut out).lines().map_while(Result::ok) {
                    let Ok(ev) = serde_json::from_str::<Value>(&line) else { continue };
                    match ev["event"].as_str() {
                        Some("listening") => {
                            let mut st = server.state.lock().unwrap();
                            st.port = ev["port"].as_u64().map(|p| p as u16).or(Some(port));
                            server.changed.notify_all();
                        }
                        Some("done") => {
                            let console = super::console::get();
                            if first {
                                first = false;
                                console.server(&name, super::console::State::Ready(t0.elapsed()));
                            } else if let Some(ms) = ev["ms"].as_u64() {
                                console.detail(&format!("[rebuilt] {name} in {ms} ms"));
                            }
                            let errors = ev["errors"].as_u64().unwrap_or(0);
                            if errors > 0 {
                                // the line that says what to fix (a hint the host added: `→ file line N: …`), else the error's first
                                // line that isn't the loader chain ("Module build failed (from …)")
                                let what = ev["message"].as_str().map(|m| {
                                    let lines: Vec<&str> = m.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                                    let pick = lines.iter().find(|l| l.starts_with('→')).map(|l| l.trim_start_matches('→').trim().to_string())
                                        .or_else(|| lines.iter().find(|l| !l.contains("Module build failed")).map(|l| l.trim_start_matches(['×', '╰', '─', '▶', ' ']).to_string()))
                                        .unwrap_or_else(|| lines.first().map(|l| l.to_string()).unwrap_or_default());
                                    format!(": {pick}")
                                }).unwrap_or_default();
                                let log = console.log_path().map(|p| format!(" (log: {})", p.display())).unwrap_or_default();
                                console.line(&format!(" {} {name}: {errors} compile error{}{what}{log}", console.yellow("⚠"), if errors == 1 { "" } else { "s" }));
                            }
                        }
                        // (a prewarmed process that loaded code compiled since: a new one, below)
                        Some("stale") => stale = Some(ev["file"].as_str().unwrap_or_default().to_string()),
                        Some("failed") => {
                            let err = ev["error"].as_str().unwrap_or("failed").to_string();
                            super::console::get().server(&name, super::console::State::Failed(err.lines().next().unwrap_or("failed").to_string()));
                            super::console::get().detail(&err);
                            crate::progress::log_file(&format!("preview {name}: failed: {}", crate::progress::clip(&err, crate::diag::host::MAX_MESSAGE)));
                            let mut st = server.state.lock().unwrap();
                            st.failed = Some(err);
                            server.changed.notify_all();
                        }
                        _ => {}
                    }
                }
                // (its output ended: it exited)
                crate::children::unregister_tree(pid);
                // (bitx going away: no new server, and its build cache stays for the next start)
                if crate::children::shutting_down() {
                    return;
                }
                if let Some(file) = stale.take() {
                    super::console::get().detail(&format!("[preview] {name}: its early process loaded code compiled since ({file}): starting a new one"));
                    if let Ok(mut c) = fresh() {
                        out = c.stdout.take().unwrap();
                        pid = c.id();
                        server.state.lock().unwrap().child = Some(c);
                        continue;
                    }
                }
                // gone before its first build, without an error of its own: rspack aborting on its persistent cache - one
                // left half-written by a dev server killed mid-save panics every start after ("should have connection").
                // Started once more without it
                if first && !retried && server.state.lock().unwrap().failed.is_none() && clear_build_cache(&root, &main_env) {
                    retried = true;
                    super::console::get().detail(&format!("{name} exited during its first build: started again without its build cache"));
                    if let Ok(mut c) = fresh() {
                        out = c.stdout.take().unwrap();
                        pid = c.id();
                        server.state.lock().unwrap().child = Some(c);
                        continue;
                    }
                }
                // gone after it served, without an error of its own: the bundler crashing mid-rebuild (rspack panics on
                // a burst of changes - an agent writing a component's files), so started again: the build cache cleared
                // from the second crash on, and three within a minute of each other leave it failed
                if !first && server.state.lock().unwrap().failed.is_none() && !interrupted(&server) {
                    let now = std::time::Instant::now();
                    if last_crash.is_some_and(|t| now.duration_since(t) > Duration::from_secs(60)) {
                        crashes = 0;
                    }
                    crashes += 1;
                    last_crash = Some(now);
                    if crashes <= 3 {
                        let cleared = crashes > 1 && clear_build_cache(&root, &main_env);
                        let console = super::console::get();
                        console.detail(&format!("[preview] {name} exited after it served: started again{}", if cleared { " without its build cache" } else { "" }));
                        crate::progress::log_file(&format!("preview {name}: exited after it served, restart {crashes}{}", if cleared { " (build cache cleared)" } else { "" }));
                        // (the one that exited reaped: no zombie left for each restart)
                        let old = server.state.lock().unwrap().child.take();
                        if let Some(mut old) = old {
                            let _ = old.wait();
                        }
                        if let Ok(mut c) = fresh() {
                            console.server(&name, super::console::State::Compiling(now));
                            (first, t0) = (true, now);
                            out = c.stdout.take().unwrap();
                            pid = c.id();
                            server.state.lock().unwrap().child = Some(c);
                            continue;
                        }
                    }
                }
                break;
            }
            // stopped with bitx (the terminal's Ctrl-C reaches it too, often a moment before bitx's handler has run):
            // not a failure - nothing to report on the way out
            if interrupted(&server) {
                return;
            }
            let mut st = server.state.lock().unwrap();
            if st.failed.is_none() {
                let log = super::console::get().log_path().map(|p| format!(" (log: {})", p.display())).unwrap_or_default();
                super::console::get().server(&name, super::console::State::Failed(format!("exited{log}")));
                // (crashed past its restarts: failed, not a dead port the previews would keep asking)
                if st.port.is_none() || crashes > 3 {
                    st.port = None;
                    st.failed = Some("the preview server exited".into());
                }
            }
            server.changed.notify_all();
        });
        Ok(())
    }

    /// Components just compiled: their dist files, told to every running dev server - it rebuilds now, with
    /// exactly those files changed. Its own file watcher alone came late (most of a second) or not at all (on
    /// Windows a recompile's dist often never reached it), and the preview showed the change seconds later, or
    /// on the next one.
    pub fn compiled(&self, ids: &[crate::models::ComponentId]) {
        // (no dev server running yet: nothing to tell)
        if !self.servers.lock().unwrap().values().any(|s| s.state.lock().unwrap().child.is_some()) {
            return;
        }
        let files: Vec<PathBuf> = ids
            .iter()
            .flat_map(|id| crate::compile::walkdir_files(&self.root.join("node_modules").join(crate::deps::detect::component_package_name(id)).join("dist")).unwrap_or_default())
            .collect();
        if files.is_empty() {
            return;
        }
        let line = json!({ "invalidate": files }).to_string();
        for server in self.servers.lock().unwrap().values() {
            let mut st = server.state.lock().unwrap();
            if let Some(stdin) = st.child.as_mut().and_then(|c| c.stdin.as_mut()) {
                use std::io::Write;
                let _ = writeln!(stdin, "{line}").and_then(|_| stdin.flush());
            }
        }
    }

    /// Rewrite the entries of the servers started so far (unchanged files aren't touched): a component added,
    /// removed, or with new composition/docs files - or an env that joined it - reaches its running server,
    /// which rebuilds.
    pub fn refresh(&self, snap: &Snapshot) {
        let started: Vec<usize> = self.servers.lock().unwrap().keys().copied().collect();
        let plan = self.plan.read().unwrap();
        for i in started {
            if let Err(e) = self.write_entries(&plan, i, snap) {
                super::console::get().detail(&format!("rewriting {}'s preview entries: {e:#}", plan.groups[i].main));
            }
        }
    }

    /// The server's entries: a link file per preview type, then the preview runtime.
    fn write_entries(&self, plan: &Plan, i: usize, snap: &Snapshot) -> Result<Vec<String>> {
        let g = &plan.groups[i];
        // under .bit_roots: the one place in node_modules dev servers watch (rspack ignores the rest, webpack
        // treats .pnpm as immutable), so a rewritten link file - a component added, a new composition - rebuilds
        let dir = self.root.join("node_modules/.bit_roots/.bitx-preview").join(&g.main);
        std::fs::create_dir_all(&dir)?;
        let preview_bundle = super::runtime::preview_bundle(&self.root)?;
        // the registry the link files register with (no @teambit/preview import)
        let registry = dir.join("bitx-preview-modules.js");
        write_if_changed(&registry, super::runtime::PREVIEW_MODULES_JS)?;
        // the server's components: its main env's first, then its other envs'
        let in_group = |c: &&std::sync::Arc<Comp>, main: bool| c.report.env.as_ref().is_some_and(|e| plan.group_for(e) == Some(i) && ((*e == g.main) == main));
        let comps: Vec<&Arc<Comp>> = snap.comps.iter().filter(|c| in_group(c, true)).chain(snap.comps.iter().filter(|c| in_group(c, false))).collect();
        let mut entries = Vec::new();
        let previews = crate::previews::Matcher::at(&self.root);
        for (prefix, template) in [("compositions", "mounter"), ("overview", "docs")] {
            let files = |c: &Comp| -> Vec<String> {
                let rels: Vec<&String> = match prefix {
                    "compositions" => c.hashes.keys().filter(|p| previews.is_preview(p)).collect(),
                    _ => c.report.dev_files.iter().filter(|(a, _)| a == "teambit.docs/docs").flat_map(|(_, f)| f.iter()).collect(),
                };
                let pkg = crate::deps::detect::component_package_name(&c.id);
                rels.into_iter().map(|r| preview_module(&self.root, &pkg, c.root_dir.as_deref(), r).to_string_lossy().into_owned()).collect()
            };
            let tpl = |env: &str| -> Option<String> {
                let e = plan.envs.get(env)?;
                if template == "mounter" { e.mounter.clone() } else { e.docs_template.clone() }
            };
            // templates: the main env's as the default, then every env's
            let mut modules: Vec<(String, String)> = Vec::new();
            if let Some(t) = tpl(&g.main) {
                modules.push(("default".into(), t));
            }
            for e in &g.envs {
                if let Some(t) = tpl(e) {
                    modules.push((e.clone(), t));
                }
            }
            let local = self.write_local_modules(&modules)?;
            let src = link_file(prefix, &registry, &local, &modules, &comps, &files);
            // named for this process: another `start` in the workspace has its own, which its dev server builds from
            let path = dir.join(format!("{prefix}-{}-{}.js", self.stamp, std::process::id()));
            write_if_changed(&path, &src)?;
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if e.path() != path && stale_link_file(&n, prefix, std::process::id(), crate::install::process_alive) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
            entries.push(path.to_string_lossy().into_owned());
        }
        // the React the server's host dependencies resolve to: the default preview's project, else the env's package
        let host = plan.envs.get(&g.main).and_then(|e| if g.default { host_root(&e.dir) } else { Some(e.dir.clone()) });
        let react = host.as_deref().and_then(react_major);
        entries.push(self.write_runtime_entry(&dir, &preview_bundle, react)?);
        Ok(entries)
    }

    /// node_modules/@teambit/_local/preview-modules-<hash>.mjs: every env's template, by a variable name
    fn write_local_modules(&self, modules: &[(String, String)]) -> Result<PathBuf> {
        let dir = self.root.join("node_modules/@teambit/_local");
        std::fs::create_dir_all(&dir)?;
        write_if_changed(&dir.join("package.json"), "{\"name\":\"@teambit/_local\"}\n")?;
        write_if_changed(&dir.join("index.js"), "module.exports = {};\n")?;
        let mut src = String::new();
        for (key, tpl) in modules {
            src.push_str(&format!("export * as {} from {};\n", module_var(key), serde_json::to_string(tpl)?));
        }
        let file = dir.join(format!("preview-modules-{}.mjs", &crate::hash::sha1_hex(src.as_bytes())[..16]));
        write_if_changed(&file, &src)?;
        Ok(file)
    }

    /// the preview runtime: the prebuilt bundle @teambit/preview ships, run with the workspace's aspect config.
    /// A server on React before 19 (`react`: its host's major) runs a copy of the bundle that takes
    /// react/jsx-runtime from the host, like react and react-dom (`external_jsx_runtime`).
    fn write_runtime_entry(&self, dir: &Path, bundle: &Path, react: Option<u64>) -> Result<String> {
        let pick = |sub: &str, ext: &str| -> Option<PathBuf> {
            std::fs::read_dir(bundle.join(sub)).ok()?.flatten().map(|e| e.path()).find(|p| {
                let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                n.starts_with("main.") && n.ends_with(ext)
            })
        };
        let mut js = pick("js", ".cjs").or_else(|| pick("js", ".js")).ok_or_else(|| anyhow!("@teambit/preview has no prebuilt preview bundle"))?;
        if react.is_some_and(|m| m < 19) {
            let src = std::fs::read_to_string(&js).with_context(|| format!("reading {}", js.display()))?;
            if let Some(patched) = external_jsx_runtime(&src) {
                let copy = dir.join(format!("preview-runtime.{}.cjs", &crate::hash::sha1_hex(patched.as_bytes())[..16]));
                write_if_changed(&copy, &patched)?;
                js = copy;
            }
        }
        let ws = crate::workspace::Workspace::find(&self.root)?;
        let mut config = ws.config()?.and_then(|c| c.as_object().cloned()).unwrap_or_default();
        config.retain(|k, _| !k.starts_with('$'));
        config.insert("teambit.harmony/bit".into(), Value::String("teambit.workspace/workspace".into()));
        let mut src = format!("import {{ run }} from {};\n", serde_json::to_string(&js.to_string_lossy())?);
        if let Some(css) = pick("css", ".css") {
            src.push_str(&format!("import {};\n", serde_json::to_string(&css.to_string_lossy())?));
        }
        src.push_str(&format!("run({});\n", serde_json::to_string(&Value::Object(config))?));
        let path = dir.join(format!("preview.entry.{}.js", &crate::hash::sha1_hex(src.as_bytes())[..16]));
        write_if_changed(&path, &src)?;
        Ok(path.to_string_lossy().into_owned())
    }
}

/// Whether `name` is a `<prefix>-…` link file no running `start` builds from: this process's from before (another
/// stamp), one a process that has ended wrote (`<prefix>-<stamp>-<pid>.js`), or one from before link files carried
/// their pid (`<prefix>-<stamp>.js`). Another running `start`'s stays - deleting it broke that start's previews.
fn stale_link_file(name: &str, prefix: &str, me: u32, alive: impl Fn(u32) -> bool) -> bool {
    let Some(rest) = name.strip_prefix(prefix).and_then(|r| r.strip_prefix('-')).and_then(|r| r.strip_suffix(".js")) else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match rest.split_once('-') {
        Some((stamp, pid)) if digits(stamp) && digits(pid) => match pid.parse::<u32>() {
            Ok(pid) => pid == me || !alive(pid),
            Err(_) => true,
        },
        None if digits(rest) => true,
        _ => false,
    }
}

fn probe(node: &Path, script: &Path, root: &Path, jobs: Vec<(String, PathBuf)>) -> Vec<Value> {
    if jobs.is_empty() {
        return vec![];
    }
    let job: Vec<Value> = jobs.iter().map(|(id, dir)| json!({ "id": id, "dir": dir })).collect();
    let file = std::env::temp_dir().join(format!("bitx-preview-probe-{}-{}.json", std::process::id(), uuid::Uuid::new_v4().simple()));
    if std::fs::write(&file, serde_json::to_vec(&job).unwrap_or_default()).is_err() {
        return vec![];
    }
    let out = crate::env_host::node_command(node).arg(script).arg("probe").arg(root).arg(&file).current_dir(root).stderr(Stdio::null()).output();
    let _ = std::fs::remove_file(&file);
    out.map(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
}

/// Probe answers kept across starts (node_modules/.cache/bitx/preview-probes.json), each under what it was
/// answered from: this bitx's preview host, the install (what its graph file resolved), the env and its built env
/// file (the default preview: its package.json). An install that resolved other packages, an env rebuilt or another
/// bitx asks again.
struct ProbeCache {
    file: PathBuf,
    install: String,
    entries: serde_json::Map<String, Value>,
    /// the answers a previous bitx kept for this same install (a bitx upgrade changes the probe script's key, not
    /// what the envs answer, as a rule): used at once, asked again behind start - see [`Previews::add`]
    stale: serde_json::Map<String, Value>,
    changed: bool,
}

/// What the install resolved, as a cache key: its graph file's content, whatever order it was written in - an
/// install that plans again rewrites the file with the same packages, and the envs answer as they did (asking them
/// all again is most of a start's wait: seconds per env)
fn install_key(graph: &Path) -> String {
    fn canonical(v: &Value) -> String {
        match v {
            Value::Object(m) => {
                let mut kv: Vec<(&String, String)> = m.iter().map(|(k, v)| (k, canonical(v))).collect();
                kv.sort();
                format!("{{{}}}", kv.into_iter().map(|(k, v)| format!("{}:{v}", Value::String(k.clone()))).collect::<Vec<_>>().join(","))
            }
            Value::Array(a) => {
                let mut items: Vec<String> = a.iter().map(canonical).collect();
                items.sort();
                format!("[{}]", items.join(","))
            }
            v => v.to_string(),
        }
    }
    let Ok(bytes) = std::fs::read(graph) else { return String::new() };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) => crate::hash::sha1_hex(canonical(&v).as_bytes()),
        Err(_) => crate::hash::sha1_hex(&bytes),
    }
}

/// The workspace's probe lock (node_modules/.cache/bitx/preview-probes.lock), held while envs are asked and their
/// answers saved: a start waits for the install's background warm-up (`warm_probes`) asking the same envs - then
/// finds its answers - rather than asking them all again beside it. Waits up to `PROBE_LOCK_WAIT`, then goes on
/// without it (a lock that can't be taken never stops a start); a process that dies lets it go.
fn probe_lock(root: &Path) -> Option<std::fs::File> {
    const PROBE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(120);
    let path = root.join("node_modules/.cache/bitx/preview-probes.lock");
    let _ = std::fs::create_dir_all(path.parent()?);
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).ok()?;
    let t = std::time::Instant::now();
    let mut said = false;
    loop {
        match f.try_lock() {
            Ok(()) => return Some(f),
            Err(std::fs::TryLockError::WouldBlock) if t.elapsed() < PROBE_LOCK_WAIT => {
                if !said {
                    said = true;
                    crate::progress::log_file("preview: waiting for the envs' preview answers another bitx is asking");
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

impl ProbeCache {
    fn load(root: &Path) -> ProbeCache {
        let nm = root.join("node_modules");
        let script = crate::hash::sha1_hex(format!("{SCRIPT}
{}", env!("CARGO_PKG_VERSION")).as_bytes());
        let install = format!("{script}:{}", install_key(&nm.join(crate::install::GRAPH_FILE)));
        let file = nm.join(".cache/bitx/preview-probes.json");
        let saved = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let saved_install = saved.as_ref().and_then(|v| v["install"].as_str().map(String::from)).unwrap_or_default();
        let answers = || saved.as_ref().and_then(|v| v["entries"].as_object().cloned()).unwrap_or_default();
        let graph = |k: &str| k.split_once(':').map(|(_, g)| g.to_string());
        let (entries, stale) = if saved_install == install {
            (answers(), Default::default())
        } else if graph(&saved_install).is_some() && graph(&saved_install) == graph(&install) {
            // (another bitx's script, the same install)
            (Default::default(), answers())
        } else {
            Default::default()
        };
        ProbeCache { file, install, entries, stale, changed: false }
    }

    /// `env` in `dir`, as its built env file is now - else, for an env without one (written as a Bit aspect, or
    /// not built), as its package.json is: what it answers (most often why it has no preview) changes with that
    fn key(env: &str, dir: &Path) -> Option<String> {
        let dist = dir.join("dist");
        let built = std::fs::read_dir(&dist).ok().and_then(|rd| rd.flatten().map(|e| e.path()).find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".bit-env.js") || n.ends_with(".bit-env.cjs"))));
        let file = built.unwrap_or_else(|| dir.join("package.json"));
        Some(format!("{env}|{}|{}", dir.display(), stamp(&file)?))
    }

    fn get(&self, env: &str, dir: &Path) -> Option<Value> {
        self.entries.get(&Self::key(env, dir)?).cloned()
    }

    /// a previous bitx's answer for `env`, as it is now: only one that found a preview (a failure is asked again)
    fn get_stale(&self, env: &str, dir: &Path) -> Option<Value> {
        self.stale.get(&Self::key(env, dir)?).filter(|a| a["devEnvId"].is_string()).cloned()
    }

    /// an answer worth keeping: an env's preview, its having none, or a failure its install decides - a package it
    /// can't find stays missing until an install changes the install graph, which the cache key follows. A timeout or a crash may pass: asked
    /// again.
    fn put(&mut self, answer: &Value, dir: &Path) {
        let (Some(env), true) = (answer["id"].as_str(), answer["devEnvId"].is_string() || answer["error"] == "no preview" || answer["error"].as_str().is_some_and(settled_failure)) else { return };
        if let Some(k) = Self::key(env, dir) {
            self.insert(k, answer.clone());
        }
    }

    fn insert(&mut self, key: String, answer: Value) {
        self.entries.insert(key, answer);
        self.changed = true;
    }

    fn save(&self) {
        if !self.changed {
            return;
        }
        if let Some(d) = self.file.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(bytes) = serde_json::to_vec(&json!({ "install": self.install, "entries": self.entries })) {
            let _ = crate::platform::write_replacing(&self.file, &bytes);
        }
    }
}

/// A probe failure that asking again won't change while the install and the env stay the same: a package the env
/// requires isn't installed (an env written as a Bit aspect needs Bit's runtime), or it has no built env file (the
/// key follows the env's build). Not a missing file - a workspace dependency's `dist` not compiled yet (Node names
/// its path: `Cannot find module '/…/dist/index.js'`), which a compile fixes without touching the key.
fn settled_failure(err: &str) -> bool {
    if err.starts_with("Error: no *.bit-env.js") {
        return true;
    }
    let Some(rest) = err.strip_prefix("Error: Cannot find module '") else { return false };
    let module = rest.split('\'').next().unwrap_or_default();
    let bare = !module.is_empty() && !module.starts_with('.') && !module.starts_with('/') && !module.contains('\\') && !module.contains(':');
    // a package by name (`@teambit/builder`, `react`), not a file inside one (`pkg/dist/index.js`)
    let parts = module.split('/').count();
    bare && parts <= if module.starts_with('@') { 2 } else { 1 }
}

/// Whether a dev server that just exited went with bitx: bitx is shutting down (looked at again a moment later -
/// both got the Ctrl-C at once), or it died of SIGINT / exited 130 (a Ctrl-C bitx's handler hasn't seen yet)
fn interrupted(server: &Server) -> bool {
    let by_ctrl_c = {
        let mut st = server.state.lock().unwrap();
        st.child.as_mut().and_then(|c| c.try_wait().ok().flatten()).is_some_and(|status| {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                status.signal() == Some(libc::SIGINT) || status.code() == Some(130)
            }
            #[cfg(not(unix))]
            {
                status.code() == Some(130) || status.code() == Some(-1073741510)
            }
        })
    };
    if by_ctrl_c || crate::children::shutting_down() {
        return true;
    }
    std::thread::sleep(Duration::from_millis(250));
    crate::children::shutting_down()
}

/// Ask again the envs a start planned from a previous bitx's answers, and keep what they answer now for the next
/// start; one whose dev server changed is said - this start goes on with the plan it has (restart to apply).
fn recheck_answers(node: &Path, script: &Path, root: &Path, recheck: Vec<(String, PathBuf, Value)>) {
    let t = std::time::Instant::now();
    let fresh = probe(node, script, root, recheck.iter().map(|(e, d, _)| (e.clone(), d.clone())).collect());
    let lock = probe_lock(root);
    let mut cache = ProbeCache::load(root);
    let mut changed = Vec::new();
    for a in &fresh {
        let Some((env, dir, before)) = a["id"].as_str().and_then(|id| recheck.iter().find(|(e, _, _)| e == id)) else { continue };
        cache.put(a, dir);
        // (a change only when the new answer is settled: a probe that threw while start compiled isn't one)
        let settled = a["devEnvId"].is_string() || a["error"] == "no preview" || a["error"].as_str().is_some_and(settled_failure);
        if settled && a["devEnvId"] != before["devEnvId"] {
            changed.push(env.clone());
        }
    }
    cache.save();
    drop(lock);
    crate::progress::log_file(&format!("preview: asked {} env(s) again in the background in {} ms ({} changed)", fresh.len(), t.elapsed().as_millis(), changed.len()));
    if !changed.is_empty() {
        super::console::get().detail(&format!("{} no longer preview{} the way {} did before this bitx: restart start to apply", changed.join(" and "), if changed.len() == 1 { "s" } else { "" }, if changed.len() == 1 { "it" } else { "they" }));
    }
}

/// The name of `env`'s dev-server caches: the env id with what a directory name can't hold as `_`
fn cache_name(env: &str) -> String {
    env.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect()
}

/// Remove the persistent caches of the dev server for `env` (preview_host.js's `persistentCache`:
/// node_modules/.cache/bitx/{rspack,webpack}/<cache name>-<n>); whether there was one.
fn clear_build_cache(root: &Path, env: &str) -> bool {
    let prefix = format!("{}-", cache_name(env));
    let mut removed = false;
    for bundler in ["rspack", "webpack"] {
        for e in std::fs::read_dir(root.join("node_modules/.cache/bitx").join(bundler)).into_iter().flatten().flatten() {
            // (`<name>-<n>` only: another env's name can start with this one's)
            let n = e.file_name().to_string_lossy().into_owned();
            if n.strip_prefix(&prefix).is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit())) {
                removed |= std::fs::remove_dir_all(e.path()).is_ok();
            }
        }
    }
    removed
}

/// a file's size and modification time, as a cache key's part
fn stamp(p: &Path) -> Option<String> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some(format!("{}-{t}", m.len()))
}

/// What a probe answered about an env whose package is `dir`
fn env_info(dir: PathBuf, answer: &Value) -> EnvInfo {
    EnvInfo {
        dir,
        mounter: answer["mounter"].as_str().map(String::from),
        docs_template: answer["docsTemplate"].as_str().map(String::from),
        host_dependencies: answer["hostDependencies"].clone(),
    }
}

fn probe_default(node: &Path, script: &Path, root: &Path, pkg: &Path) -> Option<Value> {
    let file = std::env::temp_dir().join(format!("bitx-preview-probe-default-{}.json", std::process::id()));
    std::fs::write(&file, serde_json::to_vec(&json!([{ "id": "default", "dir": pkg, "isDefault": true }])).ok()?).ok()?;
    let out = crate::env_host::node_command(node).arg(script).arg("probe").arg(root).arg(&file).current_dir(root).stderr(Stdio::null()).output().ok()?;
    let _ = std::fs::remove_file(&file);
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| serde_json::from_str(l).ok())
}

/// The module a link file imports for a component's preview or docs file `rel`: its compiled file in the package's
/// `dist` (legacy's default: `node_modules/<pkg>/dist/<rel as .js>`). Where the env's compiler wrote no compiled
/// module - one that copies its sources as they are (a no-op compiler for Node's type stripping: `dist/a.tsx`), or a
/// component its env doesn't compile at all (a package built by its own script) - the source file itself, as
/// legacy's `--use-source` imports it: outside node_modules, where the dev server's loaders transpile TypeScript and
/// JSX (they leave node_modules alone, and a copied `.tsx` there was "Module parse failed"). A README as docs: without
/// its title (the docs page shows the component's), the copy written next to the compiled one, or in the package's
/// own dir when it has no dist (never into the component's sources).
fn preview_module(root: &Path, pkg: &str, root_dir: Option<&str>, rel: &str) -> PathBuf {
    let package = root.join("node_modules").join(pkg);
    let compiled = package.join("dist").join(dist_path(rel));
    let readme = rel == crate::previews::README_DOCS;
    if compiled.exists() {
        return if readme { crate::previews::readme_docs_file(&compiled) } else { compiled };
    }
    let source = root_dir.map(|d| root.join(d).join(rel)).filter(|s| s.exists());
    if readme {
        // (the package's own dir is bitx's when it's a directory; a link to the component's dir is its sources)
        let own = package.join(rel);
        if fs_is_dir_not_link(&package) && own.exists() {
            return crate::previews::readme_docs_file(&own);
        }
        return source.unwrap_or(compiled);
    }
    source.unwrap_or(compiled)
}

fn fs_is_dir_not_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// a source file's compiled path: modules become .js, the rest (mdx, css) keep their name
fn dist_path(rel: &str) -> String {
    for ext in [".tsx", ".ts", ".jsx", ".mjs", ".cjs"] {
        if let Some(stem) = rel.strip_suffix(ext) {
            if !rel.ends_with(".d.ts") {
                return format!("{stem}.js");
            }
        }
    }
    rel.to_string()
}

/// Bit's variable name for an env's template module (camelcase of the id)
fn module_var(key: &str) -> String {
    let flat = key.replacen('@', "", 1).replacen('.', "-", 1).replace('/', "-");
    let mut out = String::new();
    let mut up = false;
    for ch in flat.chars() {
        if ch.is_ascii_alphanumeric() {
            if up && !out.is_empty() {
                out.extend(ch.to_uppercase());
            } else {
                out.push(ch);
            }
            up = false;
        } else {
            up = true;
        }
    }
    format!("{out}MainModule")
}

fn write_if_changed(path: &Path, src: &str) -> Result<()> {
    if std::fs::read_to_string(path).ok().as_deref() != Some(src) {
        std::fs::write(path, src).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// A link file (Bit's generate-link): every component of the server with its files of this preview type, the
/// active one (the iframe's #id) imported on demand.
fn link_file(prefix: &str, link_modules: &Path, local: &Path, modules: &[(String, String)], comps: &[&Arc<Comp>], files: &dyn Fn(&Comp) -> Vec<String>) -> String {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
    let mut src = format!("import {{ linkModules }} from {};\n", q(&link_modules.to_string_lossy()));
    src.push_str(
        r#"
function __bitActiveComponentId() {
  try {
    const hash = window.location.hash;
    if (!hash) return null;
    const id = hash.slice(1).split("?")[0].trim().replace(/^\/+|\/+$/g, "");
    return id.split("@")[0] || null;
  } catch {
    return null;
  }
}
const __bitActiveId = __bitActiveComponentId();
const __bitShouldSurfaceFor = (componentId) => !!__bitActiveId && __bitActiveId === componentId;
async function __bitImport(componentId, load) {
  if (!__bitShouldSurfaceFor(componentId)) return { default: function Placeholder() { return null; } };
  try {
    return await load();
  } catch (err) {
    console.error(`[bitx] failed loading ${componentId}:`, err);
    return { default: function ErrorFallback() { return null; }, __loadError: err };
  }
}
"#,
    );
    let vars: Vec<String> = modules.iter().map(|(k, _)| module_var(k)).collect();
    src.push_str(&format!("import {{ {} }} from {};\n", vars.join(", "), q(&local.to_string_lossy())));
    src.push_str("async function initializeModules() {\n");
    // one entry per component name; names shared across scopes resolve by the active id
    let mut by_name: BTreeMap<String, Vec<(String, Vec<String>)>> = BTreeMap::new();
    for (i, c) in comps.iter().enumerate() {
        let id = format!("{}/{}", c.id.scope, c.id.name);
        let mut names = Vec::new();
        let list = files(c);
        for (j, f) in list.iter().enumerate() {
            let var = format!("file_{i}_{j}");
            src.push_str(&format!("  const {var} = await __bitImport({}, () => import({}));\n", q(&id), q(f)));
            names.push(var);
        }
        // no docs file: an empty one, so the docs page renders (and tells the UI it loaded: the overview then
        // shows the component's details below it) instead of waiting for docs that never come
        if list.is_empty() && prefix == "overview" {
            let var = format!("file_{i}_0");
            src.push_str(&format!("  const {var} = {{ default: function NoDocs() {{ return null; }} }};\n"));
            names.push(var);
        }
        by_name.entry(c.id.name.clone()).or_default().push((id, names));
    }
    src.push_str(&format!("  linkModules({}, {{\n    modulesMap: {{\n", q(prefix)));
    for ((k, _), v) in modules.iter().zip(&vars) {
        src.push_str(&format!("      {}: {v},\n", q(k)));
    }
    src.push_str("    },\n    isSplitComponentBundle: false,\n    componentMap: {\n");
    for (name, list) in &by_name {
        let arr = |files: &[String]| format!("[{}]", files.join(", "));
        let value = if list.len() == 1 {
            arr(&list[0].1)
        } else {
            let mut v = arr(&list.last().unwrap().1);
            for (id, files) in list.iter().rev().skip(1) {
                v = format!("__bitShouldSurfaceFor({}) ? {} : {v}", q(id), arr(files));
            }
            v
        };
        src.push_str(&format!("      {}: {value},\n", q(name)));
    }
    src.push_str("    },\n  });\n}\n(async function initializeModulesOnLoad() {\n  await initializeModules();\n})();\n");
    src
}

#[cfg(test)]
mod tests {
    #[test]
    fn another_running_starts_link_files_stay() {
        let alive = |pid: u32| pid == 200;
        // this process's from an earlier plan, an ended process's, a pid-less one from an older bitx: stale
        assert!(stale_link_file("compositions-1798407753296-100.js", "compositions", 100, alive));
        assert!(stale_link_file("compositions-1798407753296-300.js", "compositions", 100, alive));
        assert!(stale_link_file("overview-1798407753296.js", "overview", 100, alive));
        // another running start's, another prefix's, anything else: kept
        assert!(!stale_link_file("compositions-1798407753296-200.js", "compositions", 100, alive));
        assert!(!stale_link_file("overview-1798407753296-300.js", "compositions", 100, alive));
        assert!(!stale_link_file("compositions-x.js", "compositions", 100, alive));
        assert!(!stale_link_file("bitx-preview-modules.js", "compositions", 100, alive));
    }

    use super::*;

    /// A preview whose env's compiler wrote a compiled module is imported from dist; one copied as it is (a no-op
    /// compiler: `dist/src/a.preview.tsx`) or never compiled comes from its source, outside node_modules, where the
    /// dev server transpiles it. A README as docs without a dist copy: the package dir's (bitx's), its title left out
    /// in a copy there - never written into the component's sources.
    #[test]
    fn previews_the_env_left_untranspiled_come_from_their_source() {
        let root = std::env::temp_dir().join(format!("bitx-preview-module-{}", uuid::Uuid::new_v4().simple()));
        let write = |rel: &str, body: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        write("packages/money/src/money.preview.tsx", "export const A = () => <b />;");
        write("node_modules/@s/money/dist/src/money.preview.tsx", "export const A = () => <b />;");
        write("packages/menu/src/menu.preview.tsx", "");
        write("node_modules/@s/menu/dist/src/menu.preview.js", "");
        write("apps/web/README.md", "# web\n\nThe site.\n");
        write("node_modules/@s/web/README.md", "# web\n\nThe site.\n");
        let at = |pkg: &str, dir: &str, rel: &str| preview_module(&root, pkg, Some(dir), rel).strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        assert_eq!(at("@s/money", "packages/money", "src/money.preview.tsx"), "packages/money/src/money.preview.tsx");
        assert_eq!(at("@s/menu", "packages/menu", "src/menu.preview.tsx"), "node_modules/@s/menu/dist/src/menu.preview.js");
        assert_eq!(at("@s/web", "apps/web", "README.md"), "node_modules/@s/web/README.bitx-docs.md");
        assert_eq!(std::fs::read_to_string(root.join("node_modules/@s/web/README.bitx-docs.md")).unwrap(), "The site.\n");
        assert!(!root.join("apps/web/README.bitx-docs.md").exists());
        // a package that's a link to the component's dir: the source README as it is
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("apps/web"), root.join("node_modules/@s/site")).unwrap();
            assert_eq!(at("@s/site", "apps/web", "README.md"), "apps/web/README.md");
            assert!(!root.join("apps/web/README.bitx-docs.md").exists());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn names() {
        assert_eq!(dist_path("a/button.composition.tsx"), "a/button.composition.js");
        assert_eq!(dist_path("button.docs.mdx"), "button.docs.mdx");
        let legacy = crate::previews::Matcher::new(&[crate::previews::LEGACY_PATTERN.to_string()]);
        assert!(legacy.is_preview("button.composition.tsx") && legacy.is_preview("x/y.compositions.js") && !legacy.is_preview("button.composition.mdx"));
        assert_eq!(module_var("bitdev.react/react-env@bf88"), "bitdevReactReactEnvbf88MainModule");
        assert_eq!(module_var("default"), "defaultMainModule");
    }

    #[test]
    fn jsx_runtime_from_the_host() {
        // @teambit/preview@1.0.1259's inlined react/jsx-runtime (production), between two other modules
        let bundle = r#"a},2790(__unused_rspack_module,exports1){"use strict";var REACT_ELEMENT_TYPE=Symbol.for("react.transitional.element");function jsxProd(type,config,maybeKey){return{$$typeof:REACT_ELEMENT_TYPE,type:type}}exports1.Fragment=Symbol.for("react.fragment"),exports1.jsx=jsxProd,exports1.jsxs=jsxProd},1684(module,__unused_rspack_exports,__webpack_require__){"use strict";module.exports=__webpack_require__(2790)}"#;
        let patched = external_jsx_runtime(bundle).expect("the inlined jsx-runtime is found");
        assert_eq!(
            patched,
            r#"a},2790(__unused_rspack_module,exports1){"use strict";Object.assign(exports1,require("react/jsx-runtime"))},1684(module,__unused_rspack_exports,__webpack_require__){"use strict";module.exports=__webpack_require__(2790)}"#
        );
        // a bundle built with an older React (no transitional elements) is left as is
        assert_eq!(external_jsx_runtime(r#"var REACT_ELEMENT_TYPE=60103;exports.jsxs=q"#), None);
    }

    #[test]
    fn react_major_resolves_like_node() {
        let root = std::env::temp_dir().join(format!("bitx-react-major-{}", uuid::Uuid::new_v4().simple()));
        let react = |dir: &Path, version: &str| {
            std::fs::create_dir_all(dir.join("node_modules/react")).unwrap();
            std::fs::write(dir.join("node_modules/react/package.json"), format!("{{\"version\":\"{version}\"}}")).unwrap();
        };
        // a pnpm env package: its react is a sibling in the .pnpm entry, the workspace's one is further up
        let entry = root.join("node_modules/.pnpm/@my+env@1.0.0");
        let env = entry.join("node_modules/@my/env");
        std::fs::create_dir_all(&env).unwrap();
        react(&root, "19.2.7");
        assert_eq!(react_major(&env), Some(19));
        react(&entry, "18.3.1");
        assert_eq!(react_major(&env), Some(18));
        assert_eq!(react_major(Path::new("/nonexistent/bitx/env")), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An install that plans again rewrites its graph file - a new mtime, its maps and lists maybe in another
    /// order - with the same packages: the envs' preview answers are kept (asking them again was most of the next
    /// start's wait). An install that resolved other packages drops them.
    #[test]
    fn preview_answers_survive_an_install_that_resolved_the_same_packages() {
        let root = std::env::temp_dir().join(format!("bitx-probe-cache-{}", uuid::Uuid::new_v4().simple()));
        let nm = root.join("node_modules");
        let env = nm.join("@my/env");
        std::fs::create_dir_all(env.join("dist")).unwrap();
        std::fs::write(env.join("dist/my-env.bit-env.js"), "module.exports = {};").unwrap();
        let graph = nm.join(crate::install::GRAPH_FILE);
        std::fs::write(&graph, r#"{"nodes":{"a@1.0.0":["b@2.0.0","c@3.0.0"],"b@2.0.0":[]},"roots":{"a":"a@1.0.0"}}"#).unwrap();
        let mut cache = ProbeCache::load(&root);
        cache.put(&json!({ "id": "my.scope/env@1.0.0", "devEnvId": "my.scope/env" }), &env);
        cache.save();
        assert!(ProbeCache::load(&root).get("my.scope/env@1.0.0", &env).is_some());
        // rewritten: the same packages, in another order
        std::fs::write(&graph, r#"{"roots":{"a":"a@1.0.0"},"nodes":{"b@2.0.0":[],"a@1.0.0":["c@3.0.0","b@2.0.0"]}}"#).unwrap();
        assert!(ProbeCache::load(&root).get("my.scope/env@1.0.0", &env).is_some(), "the same resolution keeps the answers");
        // another package resolved
        std::fs::write(&graph, r#"{"roots":{"a":"a@1.1.0"},"nodes":{"b@2.0.0":[],"a@1.1.0":["c@3.0.0","b@2.0.0"]}}"#).unwrap();
        assert!(ProbeCache::load(&root).get("my.scope/env@1.0.0", &env).is_none(), "another resolution asks again");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A module an env can't find is kept (an install changes the key); a timeout isn't
    /// A bitx upgrade (another probe script) keeps the last answers that found a preview, as stale: planned from at
    /// once, asked again behind start. Another install doesn't.
    #[test]
    fn a_bitx_upgrade_plans_from_the_last_answers() {
        let root = std::env::temp_dir().join(format!("bitx-probe-stale-{}", uuid::Uuid::new_v4().simple()));
        let nm = root.join("node_modules");
        let env = nm.join("@my/env");
        let other = nm.join("@my/other");
        for d in [&env, &other] {
            std::fs::create_dir_all(d.join("dist")).unwrap();
            std::fs::write(d.join("dist/x.bit-env.js"), "module.exports = {};").unwrap();
        }
        let graph = nm.join(crate::install::GRAPH_FILE);
        std::fs::write(&graph, r#"{"nodes":{"a@1.0.0":[]},"roots":{"a":"a@1.0.0"}}"#).unwrap();
        let mut cache = ProbeCache::load(&root);
        cache.put(&json!({ "id": "my.scope/env@1.0.0", "devEnvId": "my.scope/env" }), &env);
        cache.put(&json!({ "id": "my.scope/other@1.0.0", "error": "Error: Cannot find module '@teambit/builder'" }), &other);
        cache.save();
        // as an older bitx wrote it: another script's key, the same install
        let file = nm.join(".cache/bitx/preview-probes.json");
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let install = saved["install"].as_str().unwrap().to_string();
        saved["install"] = json!(format!("0ld{}", &install[install.find(':').unwrap()..]));
        std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
        let c = ProbeCache::load(&root);
        assert!(c.get("my.scope/env@1.0.0", &env).is_none(), "not a current answer");
        assert!(c.get_stale("my.scope/env@1.0.0", &env).is_some(), "the last answer, to plan from");
        assert!(c.get_stale("my.scope/other@1.0.0", &other).is_none(), "a failure is asked again");
        // another install: nothing from before
        std::fs::write(&graph, r#"{"nodes":{"a@2.0.0":[]},"roots":{"a":"a@2.0.0"}}"#).unwrap();
        assert!(ProbeCache::load(&root).get_stale("my.scope/env@1.0.0", &env).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn keeps_failures_the_install_decides() {
        assert!(settled_failure("Error: Cannot find module '@teambit/builder'\nRequire stack: ..."));
        assert!(settled_failure("Error: Cannot find module 'react'"));
        // a workspace dependency not compiled yet: a compile fixes it, the key wouldn't follow - asked again
        assert!(!settled_failure("Error: Cannot find module '/ws/node_modules/@org/ui.button/dist/index.js'. Please verify that the package.json has a valid \"main\" entry"));
        assert!(!settled_failure("Error: Cannot find module '@org/ui.button/dist/index.js'"));
        assert!(!settled_failure("Error: Cannot find module 'C:\\ws\\dist\\index.js'"));
        assert!(!settled_failure("Error: Cannot find module './local'"));
        assert!(settled_failure("Error: no *.bit-env.js in dist"));
        assert!(!settled_failure("timed out after 60s"));
        assert!(!settled_failure("Error: ENOMEM"));
    }

    /// The probe lock is the workspace's: held by one (the install's background warm-up), taken by the next only
    /// once it's let go (a start, which then reads the answers the warm-up saved)
    #[test]
    fn probe_lock_waits_for_the_one_holding_it() {
        let root = std::env::temp_dir().join(format!("bitx-probe-lock-{}", uuid::Uuid::new_v4().simple()));
        let held = probe_lock(&root).expect("the lock");
        let (tx, rx) = std::sync::mpsc::channel();
        let r = root.clone();
        let waiter = std::thread::spawn(move || {
            let lock = probe_lock(&r);
            tx.send(()).unwrap();
            lock.is_some()
        });
        assert!(rx.recv_timeout(Duration::from_millis(400)).is_err(), "taken while held");
        drop(held);
        rx.recv_timeout(Duration::from_secs(5)).expect("taken once let go");
        assert!(waiter.join().unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The project a package was installed into: `<project>/node_modules/<package>` → `<project>`
fn host_root(pkg: &Path) -> Option<PathBuf> {
    let mut p = pkg;
    while let Some(parent) = p.parent() {
        if p.file_name().is_some_and(|n| n == "node_modules") {
            return Some(parent.to_path_buf());
        }
        p = parent;
    }
    None
}

/// The major version of the React that `dir`'s code resolves (`react` from `dir` up, the way Node does)
fn react_major(dir: &Path) -> Option<u64> {
    dir.ancestors().filter(|d| d.file_name().is_none_or(|n| n != "node_modules")).find_map(|d| {
        let pj: Value = serde_json::from_slice(&std::fs::read(d.join("node_modules/react/package.json")).ok()?).ok()?;
        pj["version"].as_str()?.split('.').next()?.parse().ok()
    })
}

/// The prebuilt preview runtime with react/jsx-runtime taken from the host. @teambit/preview's bundle inlines
/// React 19's jsx-runtime (only react and react-dom are its externals), so the elements its own components
/// create - the React aspect's render-context providers (HighlighterProvider), which wrap the compositions on
/// the docs page - are React 19 elements (`react.transitional.element`), which react-dom 17 and 18 refuse
/// ("Objects are not valid as a React child"). The inlined module becomes the host's jsx-runtime, which
/// resolves with the server's react. None: a bundle without React 19's inlined jsx-runtime.
fn external_jsx_runtime(src: &str) -> Option<String> {
    const START: &str = "\"use strict\";var REACT_ELEMENT_TYPE=Symbol.for(\"react.transitional.element\");";
    const END: &str = ".jsxs=jsxProd";
    let start = src.find(START)?;
    let end = start + src[start..].find(END)?;
    // the module's exports parameter: the identifier the jsxs export is set on
    let exports_at = src[..end].rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))? + 1;
    let exports = &src[exports_at..end];
    if exports.is_empty() {
        return None;
    }
    Some(format!("{}\"use strict\";Object.assign({exports},require(\"react/jsx-runtime\")){}", &src[..start], &src[end + END.len()..]))
}
