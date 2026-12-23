//! `bitx lint` / `bitx format` (legacy defender: LinterService, FormatterService): each component's env runs its own
//! linter (ESLint with the env's config) or formatter (Prettier) on the component's files, in the env host; core envs
//! with the React env's tools built from Bit's runtime. Envs the host can't load (not installed, not built) are
//! returned as unsupported, with why.

use std::collections::{BTreeMap, HashMap};
use crate::program::BIT;

use anyhow::Result;
use serde_json::{json, Value};

use crate::env_host::EnvHost;
use crate::models::ComponentId;
use crate::workspace::files::WorkspaceIgnore;
use crate::workspace::Workspace;

#[derive(Debug, Clone)]
pub enum Tool {
    Lint { fix: bool, fix_types: Option<Vec<String>> },
    Format { check: bool },
}

pub struct ComponentResult {
    pub id: String,
    pub env: String,
    /// lint: the env's formatter output (stylish by default)
    pub output: String,
    pub errors: usize,
    pub warnings: usize,
    pub fixable: usize,
    /// format: files that weren't formatted (fixed unless `check`)
    pub unformatted: Vec<String>,
    /// lint: the linter's result for the component as legacy's JSON has it (without the component object)
    pub legacy: Value,
    /// lint: the env version the component uses (empty: the workspace's copy of the env, or a core env)
    pub env_version: String,
    /// lint: whether the env's build pipeline lints (a teambit.defender/linter task), so a build - Ripple CI - fails
    /// the component on these errors; None: unknown. Legacy's `bit lint` lints either way
    pub build_lints: Option<bool>,
}

#[derive(Default)]
pub struct DefenderReport {
    pub results: Vec<ComponentResult>,
    /// (component, env, why the env couldn't run here)
    pub unsupported: Vec<(ComponentId, String, String)>,
    pub selected: usize,
    /// lint: each env's totals (`totalErrorCount`, `totalComponentsWithWarningCount`, …)
    pub env_totals: Vec<Value>,
    /// a tool that failed an env's whole batch (a file it can't parse): legacy's JSON `errors`, and their messages
    pub errors: Vec<Value>,
    pub error_messages: Vec<(String, String)>,
    /// lint: crates, Python projects and Java modules no linter ran for, and why (crate::lint_native)
    pub skipped: Vec<(ComponentId, String)>,
}

/// The components `bitx lint|format [pattern] [--changed]` covers: the pattern's, the new and modified ones, or all.
pub fn select(ws: &Workspace, pattern: Option<&str>, changed: bool) -> Result<Vec<ComponentId>> {
    let bitmap = ws.bitmap()?;
    // (the workspace-root component isn't a package to lint, type-check or read an API of; a package root is)
    let all: Vec<ComponentId> = bitmap.entries.iter().filter(|e| (e.root_dir() != "." || e.is_package_root()) && e.is_available_on_current_lane()).map(|e| e.id()).collect();
    if let Some(p) = pattern {
        let patterns: Vec<&str> = p.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        let found: Vec<ComponentId> = all
            .into_iter()
            .filter(|id| patterns.iter().any(|p| crate::models::matches_pattern(id, p) || id.to_string() == *p || id.name == *p))
            .collect();
        if found.is_empty() {
            anyhow::bail!("no workspace component matches \"{p}\"");
        }
        return Ok(found);
    }
    if changed {
        let st = crate::status::status(ws)?;
        return Ok(st.components.iter().filter(|c| c.is_new || c.is_modified()).map(|c| c.id.clone()).collect());
    }
    Ok(all)
}

/// An env's main module (its `*.bit-env.js`), from the installed package; Err: why it can't run here.
/// `@teambit/react` from Bit's runtime in ~/.bitx (installed once), for a workspace that doesn't have it
fn react_from_runtime() -> Option<std::path::PathBuf> {
    let nm = crate::ui::runtime::bit_core().map_err(|e| crate::progress::log(&format!("defender: {e:#}"))).ok()?;
    crate::compile::find_package_version(&nm, "@teambit/react", "")
}

/// Components per env-host job (lint and format), at most
const BATCH: usize = 40;
/// ... and at least, when an env's components are split over the hosts: a host lints a batch of 8 about as fast per
/// component as one of 40 (each batch's TypeScript program is over its own files), so smaller batches cost little
const MIN_BATCH: usize = 8;
/// An env host whose heap grew past this (bytes) is replaced by a fresh one before the next job
const HOST_HEAP_LIMIT: u64 = 3 << 30;
/// An env host moving on to another env is replaced by a fresh one when its heap is past this (bytes): the env it's
/// done with keeps its linter and TypeScript programs in it otherwise. A lighter host goes on (a fresh Node process
/// loading the linter again costs more than a heap this size)
const ENV_DONE_HEAP_LIMIT: u64 = 1 << 30;
/// Env hosts linting/formatting side by side by default, at most: each linter can hold a TypeScript program of a few GB
const MAX_HOSTS: usize = 8;

/// What an env needs from the env hosts: the job base its batches share (`envId`, `envMain`…), its components' cached
/// results, and its batches (indices into the jobs) - or why its env can't run here, for these components
struct EnvPlan {
    env_id: String,
    ver: String,
    base: Value,
    unsupported: Option<(Vec<ComponentId>, String)>,
    hits: Vec<Value>,
    /// component → its cache key (the components linted, not reused)
    keys: HashMap<String, String>,
    jobs: std::ops::Range<usize>,
}

/// One batch of an env's components for an env host (`env`: the plan's index)
struct Job {
    env: usize,
    ids: Vec<ComponentId>,
    components: Vec<Value>,
    /// the batch's files: the bigger batches start first
    files: usize,
}

/// A host request a job made: the host's answer, or (its components, why the host couldn't answer)
enum Answer {
    Done(Value),
    Failed(Vec<ComponentId>, String),
}

/// What a host's thread tells the main thread, as it happens: a job's answer (the job's index), a job done (and how
/// long it took)
enum Event {
    Answer(usize, Answer),
    Done(usize, std::time::Duration),
}

/// The jobs no host has taken yet, in the order they start ([`job_order`])
struct Queue {
    rest: Vec<usize>,
}

impl Queue {
    /// The next job for a host that last ran a job of `env`: the next one of the same env while there's one (its
    /// linter is loaded in that host), else the next one
    fn next(&mut self, jobs: &[Job], env: Option<usize>) -> Option<usize> {
        if self.rest.is_empty() {
            return None;
        }
        let at = env.and_then(|e| self.rest.iter().position(|&j| jobs[j].env == e)).unwrap_or(0);
        Some(self.rest.remove(at))
    }
}

/// How many env hosts run the jobs: `BITX_LINT_JOBS`, else half the cores up to [`MAX_HOSTS`] and one per
/// [`HOST_HEAP_LIMIT`] of the machine's memory (the jobs decide how many of them start)
fn host_limit() -> usize {
    let configured = std::env::var("BITX_LINT_JOBS").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|n| *n > 0);
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let by_memory = physical_memory().map_or(MAX_HOSTS, |m| (m / HOST_HEAP_LIMIT) as usize);
    configured.unwrap_or((cores / 2).min(by_memory).clamp(1, MAX_HOSTS))
}

/// The batch size for an env's `n` components with `hosts` env hosts: spread over the hosts (an env of 120 components
/// in 3 batches of 40 kept 3 hosts busy while the rest waited), between [`MIN_BATCH`] and [`BATCH`]
fn batch_size(n: usize, hosts: usize) -> usize {
    n.div_ceil(hosts.max(1)).clamp(MIN_BATCH, BATCH)
}

/// An env's components (`files`: each one's file count) in `count` batches of at most `max`, balanced by files: the
/// biggest component first, each into the batch with the fewest files that has room. Contiguous chunks kept
/// neighbouring components together: one large component's neighbours made its batch take 2 to 3 times as long as
/// the others while their hosts sat idle. Each batch keeps its components in their original order; the batches are in
/// the order of their first component, none empty.
fn balanced_batches(files: &[usize], count: usize, max: usize) -> Vec<Vec<usize>> {
    let max = max.max(files.len().div_ceil(count.max(1)));
    let mut batches: Vec<(usize, Vec<usize>)> = vec![(0, Vec::new()); count.min(files.len())];
    let mut by_size: Vec<usize> = (0..files.len()).collect();
    by_size.sort_by(|&a, &b| files[b].cmp(&files[a]).then(a.cmp(&b)));
    for i in by_size {
        let (total, batch) = batches.iter_mut().filter(|(_, b)| b.len() < max).min_by_key(|(t, b)| (*t, b.len())).expect("the batches hold every component");
        *total += files[i];
        batch.push(i);
    }
    let mut batches: Vec<Vec<usize>> = batches
        .into_iter()
        .map(|(_, mut b)| {
            b.sort_unstable();
            b
        })
        .collect();
    batches.sort_by_key(|b| b[0]);
    batches
}

/// The machine's memory in bytes (None: unknown, as on Windows)
fn physical_memory() -> Option<u64> {
    #[cfg(unix)]
    {
        // SAFETY: sysconf only reads system configuration values
        let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
        (pages > 0 && size > 0).then(|| pages as u64 * size as u64)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The order the jobs start in: the costliest envs first - an env's files times the ms per file it took the last
/// time (`costs`, `<env>@<version>` → ms; an env not timed yet: the timed envs' median, or all envs by their files
/// when none is) - and an env's biggest batches first. A small env started last waits for no one, a big one started
/// last keeps the run going after the other hosts are done.
fn job_order(plans: &[EnvPlan], jobs: &[Job], costs: &HashMap<String, f64>) -> Vec<usize> {
    let rate = |p: &EnvPlan| costs.get(&format!("{}@{}", p.env_id, p.ver)).copied().filter(|r| r.is_finite() && *r > 0.0);
    let mut known: Vec<f64> = plans.iter().filter(|p| !p.jobs.is_empty()).filter_map(rate).collect();
    known.sort_by(f64::total_cmp);
    let fallback = known.get(known.len() / 2).copied().unwrap_or(1.0);
    let cost: Vec<f64> = plans.iter().map(|p| p.jobs.clone().map(|j| jobs[j].files).sum::<usize>() as f64 * rate(p).unwrap_or(fallback)).collect();
    let mut order: Vec<usize> = (0..jobs.len()).collect();
    order.sort_by(|&a, &b| {
        let (ea, eb) = (jobs[a].env, jobs[b].env);
        cost[eb].total_cmp(&cost[ea]).then(ea.cmp(&eb)).then(jobs[b].files.cmp(&jobs[a].files))
    });
    order
}

/// The jobs in up to `hosts` env hosts side by side, each host taking the next job off a shared queue (`order`, a
/// host staying on its env's jobs while there are some); every job's answers in its slot, so where a job ran never
/// changes the report, each handed to `on_answer` as it comes (the lint cache keeps it then, not after the run).
/// A host is a Node process of its own: one job failing, or bringing its host down, leaves the others' answers as
/// they are. Also: how long each job took.
fn run_jobs(plans: &[EnvPlan], jobs: &[Job], order: Vec<usize>, tool: &Tool, hosts: usize, mut on_answer: impl FnMut(usize, &Answer)) -> (Vec<Vec<Answer>>, Vec<std::time::Duration>) {
    let hosts = hosts.min(jobs.len()).max(1);
    if !jobs.is_empty() {
        crate::progress::log(&format!("defender: {} batches of {} envs in {hosts} env hosts", jobs.len(), plans.iter().filter(|p| !p.jobs.is_empty()).count()));
    }
    let queue = std::sync::Mutex::new(Queue { rest: order });
    let mut answers: Vec<Vec<Answer>> = (0..jobs.len()).map(|_| Vec::new()).collect();
    let mut took = vec![std::time::Duration::ZERO; jobs.len()];
    let (tx, rx) = std::sync::mpsc::channel::<Event>();
    std::thread::scope(|sc| {
        for _ in 0..hosts {
            let (tx, queue) = (tx.clone(), &queue);
            sc.spawn(move || {
                let host = EnvHost::new();
                let (mut env, mut heap) = (None, 0);
                loop {
                    let Some(j) = queue.lock().unwrap().next(jobs, env) else {
                        break;
                    };
                    // a host moving on to another env: no job of its last env is left to start, so a host that
                    // env left heavy ends with that env's linter in it - the next env's job starts a fresh one
                    if let Some(done) = env.filter(|&e| e != jobs[j].env && heap > ENV_DONE_HEAP_LIMIT) {
                        crate::progress::log(&format!("defender: an env host done with {} ends ({} MB heap)", plans[done].env_id, heap >> 20));
                        host.restart();
                    }
                    env = Some(jobs[j].env);
                    let started = std::time::Instant::now();
                    heap = run_job(&host, &plans[jobs[j].env].base, tool, &jobs[j], &mut |a| {
                        let _ = tx.send(Event::Answer(j, a));
                    });
                    let _ = tx.send(Event::Done(j, started.elapsed()));
                }
            });
        }
        drop(tx);
        for event in rx {
            match event {
                Event::Answer(j, a) => {
                    on_answer(j, &a);
                    answers[j].push(a);
                }
                Event::Done(j, d) => {
                    crate::progress::log(&format!("defender: batch {j} of {} ({} components, {} files) took {} ms", plans[jobs[j].env].env_id, jobs[j].ids.len(), jobs[j].files, d.as_millis()));
                    took[j] = d;
                }
            }
        }
    });
    (answers, took)
}

/// One job in `host`, its answers handed to `answer` in order - a batch that brings the host down (out of memory) is
/// retried in halves, down to single components. The host's heap after it, in bytes (0: the host was replaced)
fn run_job(host: &EnvHost, base: &Value, tool: &Tool, job: &Job, answer: &mut dyn FnMut(Answer)) -> u64 {
    let mut heap = 0;
    let mut queue = vec![0..job.ids.len()];
    while let Some(range) = queue.pop() {
        let mut request = base.clone();
        request["components"] = json!(job.components[range.clone()]);
        match tool {
            Tool::Lint { fix, fix_types } => {
                request["type"] = "lint".into();
                request["fix"] = (*fix).into();
                request["fixTypes"] = json!(fix_types);
            }
            Tool::Format { check } => {
                request["type"] = "format".into();
                request["check"] = (*check).into();
            }
        }
        match host.call(request) {
            Ok(r) => {
                // linters keep TypeScript programs cached: a host grown past the limit is replaced before the next job
                // and so is one an env failed in: Node keeps a module that failed to load (an ES module half-linked),
                // and the next env requiring it would fail on that instead of on its own ("not yet fully loaded")
                let failed = r["errors"].as_array().is_some_and(|e| !e.is_empty());
                heap = r["heapUsed"].as_u64().unwrap_or(0);
                if failed || heap > HOST_HEAP_LIMIT {
                    host.restart();
                    heap = 0;
                }
                answer(Answer::Done(r));
            }
            Err(e) => {
                heap = 0;
                let why = format!("{e:#}").lines().next().unwrap_or_default().to_string();
                if why == "the env host exited" && range.len() > 1 {
                    let mid = range.start + range.len() / 2;
                    queue.push(mid..range.end);
                    queue.push(range.start..mid);
                    continue;
                }
                answer(Answer::Failed(job.ids[range].to_vec(), why));
            }
        }
    }
    heap
}

/// Core envs whose linter and formatter are ReactEnv's (react itself, and node/aspect/env merged with it)
const CORE_REACT_FAMILY: &[&str] = &["teambit.react/react", "teambit.harmony/node", "teambit.harmony/aspect", "teambit.envs/env"];

/// The env whose linter and formatter a component's env lints and formats with, as legacy resolves it: the env itself,
/// but for core envs: the MDX env and the readme env are merged with the React env (`envs.merge(new MdxEnv(…),
/// react.reactEnv)`, mdx.main.runtime.ts; readme merges the MDX env) and define no linter or formatter of their own,
/// so theirs are ReactEnv's; the core env ids Bit 2.2.164 lists but doesn't ship (react-native, html,
/// bit-custom-aspect) never load, and legacy's `calculateEnv` falls back to the default env, teambit.harmony/node.
/// None: the empty env, which has no linter or formatter (legacy's LinterService/FormatterService report nothing).
fn core_env_tools(env_id: &str) -> Option<&str> {
    match env_id {
        "teambit.harmony/empty-env" => None,
        "teambit.mdx/mdx" | "teambit.mdx/readme" => Some("teambit.react/react"),
        "teambit.react/react-native" | "teambit.html/html" | "teambit.harmony/bit-custom-aspect" => Some("teambit.harmony/node"),
        _ => Some(env_id),
    }
}

pub(crate) fn env_main(nm: &std::path::Path, env_id: &str, ver: &str) -> std::result::Result<std::path::PathBuf, String> {
    if crate::env_policy::is_core_env(env_id) {
        return Err("a core env (it ships inside Bit)".into());
    }
    let pkg = crate::deps::detect::component_package_name(&ComponentId::parse_scoped(env_id).0);
    // the version the components use, never another one installed: its config (prettier's printWidth, lint rules)
    // can differ, and the results would silently be another env's
    let dir = crate::compile::find_package_version(nm, &pkg, ver);
    let at = if ver.is_empty() { String::new() } else { format!("@{ver}") };
    // an env class file (`*.env.js`) next to an aspect's main runtime is an aspect-based env: the class is built by
    // the aspect's provider on a core env, it doesn't stand alone like a *.bit-env.js
    let aspect_based = dir.as_deref().is_some_and(|d| {
        std::fs::read_dir(d.join("dist")).into_iter().flatten().flatten().any(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.ends_with(".main.runtime.js") || n.ends_with(".extension.js")
        })
    });
    let main = dir.as_deref().and_then(crate::compile::env_main_file);
    if aspect_based && !main.as_ref().is_some_and(|m| m.to_string_lossy().contains(".bit-env.")) {
        return Err("an aspect-based env (no *.bit-env.js): it runs inside Bit".into());
    }
    main.ok_or_else(|| match &dir {
        // a package without a *.bit-env.js built: a workspace env not compiled, or an aspect-style env (it extends a
        // core env inside Bit's framework)
        Some(d) if d.join("dist").is_dir() => "an aspect-based env (no *.bit-env.js): it runs inside Bit".to_string(),
        Some(_) => crate::cmds!("the env isn't built yet ({BIT} compile)").to_string(),
        None => format!("{env_id}{at} isn't installed ({BIT} install)"),
    })
}

pub fn run(ws: &Workspace, tool: &Tool, ids: &[ComponentId]) -> Result<DefenderReport> {
    let mut report = DefenderReport { selected: ids.len(), ..Default::default() };
    let bitmap = ws.bitmap()?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let nm = ws.root.join("node_modules");
    // env → [(component, dir)]
    let mut by_env: BTreeMap<(String, String), Vec<(ComponentId, String)>> = BTreeMap::new();
    for (id, dir, env) in crate::compile::component_envs(ws)? {
        if !ids.contains(&id) {
            continue;
        }
        // (a crate, a Python project, a Java module: its language's own linter lints it, below - not a JavaScript env)
        if matches!(tool, Tool::Lint { .. }) && crate::core_envs::for_dir(&ws.root, &ws.root.join(&dir)).is_some() {
            continue;
        }
        let env = env.unwrap_or_else(|| ("teambit.harmony/node".into(), String::new()));
        by_env.entry(env).or_default().push((id, dir));
    }
    // lint results kept per component (crate::task_cache): the env host lints the components whose inputs changed
    let mut cache = match tool {
        Tool::Lint { fix: false, .. } => crate::task_cache::LintCache::new(ws),
        _ => None,
    };
    // first what each env needs (its env, the cached results, its batches), then the batches in env hosts side by
    // side, then their answers merged in the envs' order - the report reads as if the batches ran one after another
    let mut plans: Vec<EnvPlan> = Vec::new();
    let mut jobs: Vec<Job> = Vec::new();
    let hosts = host_limit();
    for ((env_id, ver), comps) in by_env {
        let Some(tools_env) = core_env_tools(&env_id) else {
            continue;
        };
        let base = match env_job_base(ws, &nm, &bitmap, tools_env, &ver) {
            Ok(mut b) => {
                b["envId"] = json!(env_id);
                b
            }
            Err(why) => {
                plans.push(EnvPlan { env_id, ver, base: Value::Null, unsupported: Some((comps.into_iter().map(|(id, _)| id).collect(), why)), hits: Vec::new(), keys: HashMap::new(), jobs: 0..0 });
                continue;
            }
        };
        let mut keys: HashMap<String, String> = HashMap::new();
        let mut hits_kept = Vec::new();
        let comps = match cache.as_mut() {
            Some(cache) => {
                let env_key = json!({ "env": base, "version": ver });
                let (mut hits, mut missed) = (Vec::new(), Vec::new());
                for (id, dir) in comps {
                    let key = cache.key(ws, &id.to_string(), &env_key);
                    match cache.get(&id.to_string(), &key) {
                        Some(rec) => hits.push(rec),
                        None => {
                            keys.insert(id.to_string(), key);
                            missed.push((id, dir));
                        }
                    }
                }
                if !hits.is_empty() {
                    crate::progress::log(&format!("lint {env_id}: {} of {} components' results reused", hits.len(), hits.len() + missed.len()));
                }
                hits_kept = hits;
                missed
            }
            None => comps,
        };
        // in batches: a type-aware linter loads a TypeScript program over every file it gets, and an env's whole set
        // of components at once can outgrow Node's heap (legacy runs out of memory on bit-cloud)
        let first_job = jobs.len();
        let mut listed = Vec::with_capacity(comps.len());
        for (id, root_dir) in comps {
            let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&format!("{root_dir}/"))).cloned().collect();
            let files = crate::workspace::files::component_files(&ignore, &root_dir, &nested)?;
            listed.push((id, root_dir, files));
        }
        let sizes: Vec<usize> = listed.iter().map(|(_, _, f)| f.len()).collect();
        let mut listed: Vec<Option<_>> = listed.into_iter().map(Some).collect();
        // as many batches as chunks of batch_size would make, balanced by files, each up to BATCH components
        for batch in balanced_batches(&sizes, sizes.len().div_ceil(batch_size(sizes.len(), hosts)), BATCH) {
            let mut job = Job { env: plans.len(), ids: Vec::new(), components: Vec::new(), files: 0 };
            for i in batch {
                let (id, root_dir, files) = listed[i].take().expect("a component in one batch");
                job.files += files.len();
                job.components.push(json!({
                    "id": id.to_string(),
                    "dir": root_dir,
                    "files": files.iter().map(|f| json!({ "path": f.abs, "relative": f.relative_path })).collect::<Vec<_>>(),
                }));
                job.ids.push(id);
            }
            jobs.push(job);
        }
        plans.push(EnvPlan { env_id, ver, base, unsupported: None, hits: hits_kept, keys, jobs: first_job..jobs.len() });
    }
    // (the links each host's start heals, healed before the hosts start together: one would start while another heals)
    if !jobs.is_empty() {
        crate::install::heal_runtime_links(&ws.root);
    }
    let order = job_order(&plans, &jobs, &cache.as_ref().map(|c| c.env_costs()).unwrap_or_default());
    // each answer's results kept for the next run as it comes: a run stopped halfway keeps what it linted
    let (answers, took) = run_jobs(&plans, &jobs, order, tool, hosts, |j, answer| {
        if let (Some(cache), Answer::Done(r)) = (cache.as_ref(), answer) {
            keep(cache, &plans[jobs[j].env], r);
        }
    });
    if let Some(cache) = cache.as_ref() {
        cache.save_env_costs(measured_costs(&plans, &jobs, &took));
    }
    // merged in the envs' order, each env's cached results first, then its batches' in turn
    for plan in &plans {
        let (env_id, ver) = (&plan.env_id, &plan.ver);
        if let Some((ids, why)) = &plan.unsupported {
            for id in ids {
                report.unsupported.push((id.clone(), env_id.clone(), why.clone()));
            }
            continue;
        }
        if let Some(first) = plan.hits.first() {
            let total_keys: Vec<String> = first["keys"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
            report.env_totals.push(Value::Object(crate::task_cache::lint_totals(plan.hits.iter().map(|h| &h["row"]["legacy"]), &total_keys)));
            for h in &plan.hits {
                report.results.push(component_result(&h["row"], env_id, ver, h["buildLints"].as_bool()));
            }
        }
        for answer in plan.jobs.clone().flat_map(|j| &answers[j]) {
            let r = match answer {
                Answer::Done(r) => r,
                Answer::Failed(ids, why) => {
                    for id in ids {
                        report.unsupported.push((id.clone(), env_id.clone(), why.clone()));
                    }
                    continue;
                }
            };
            for (e, m) in r["errors"].as_array().into_iter().flatten().zip(r["messages"].as_array().into_iter().flatten()) {
                report.errors.push(e.clone());
                report.error_messages.push((env_id.clone(), m.as_str().unwrap_or_default().to_string()));
            }
            if r["totals"].is_object() {
                report.env_totals.push(r["totals"].clone());
            }
            for x in r["results"].as_array().into_iter().flatten() {
                report.results.push(component_result(x, env_id, ver, r["buildLints"].as_bool()));
            }
        }
    }
    report.results.sort_by(|a, b| a.id.cmp(&b.id));
    // crates, Python projects, Java modules: their languages' own linters
    if let Tool::Lint { fix, .. } = tool {
        let native = crate::lint_native::lint(ws, ids, *fix);
        report.results.extend(native.results);
        report.skipped = native.skipped;
    }
    Ok(report)
}

/// A host's lint answer kept for the next run - when the linter's totals are its components' sums (the cached
/// components' totals are computed from their results) and no file failed the batch.
fn keep(cache: &crate::task_cache::LintCache, plan: &EnvPlan, r: &Value) {
    if r["errors"].as_array().is_some_and(|e| !e.is_empty()) {
        return;
    }
    let rows: Vec<&Value> = r["results"].as_array().into_iter().flatten().collect();
    let total_keys: Vec<String> = r["totals"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    if Value::Object(crate::task_cache::lint_totals(rows.iter().map(|x| &x["legacy"]), &total_keys)) != r["totals"] {
        return;
    }
    for x in rows {
        if let Some(key) = x["id"].as_str().and_then(|id| plan.keys.get(id)) {
            cache.put(x["id"].as_str().unwrap_or_default(), key, &json!({ "row": x, "keys": total_keys, "buildLints": r["buildLints"] }));
        }
    }
}

/// What each env that ran took per file this run, in ms (`<env>@<version>` → ms): its jobs' time over their files.
fn measured_costs(plans: &[EnvPlan], jobs: &[Job], took: &[std::time::Duration]) -> HashMap<String, f64> {
    plans
        .iter()
        .filter_map(|p| {
            let files: usize = p.jobs.clone().map(|j| jobs[j].files).sum();
            let ms: f64 = p.jobs.clone().map(|j| took[j].as_secs_f64() * 1000.0).sum();
            (files > 0 && ms > 0.0).then(|| (format!("{}@{}", p.env_id, p.ver), ms / files as f64))
        })
        .collect()
}

/// A component's result as the env host reports it.
fn component_result(x: &Value, env_id: &str, ver: &str, build_lints: Option<bool>) -> ComponentResult {
    let n = |k: &str| x[k].as_u64().unwrap_or(0) as usize;
    ComponentResult {
        id: x["id"].as_str().unwrap_or_default().to_string(),
        env: env_id.to_string(),
        output: x["output"].as_str().unwrap_or_default().to_string(),
        errors: n("errors"),
        warnings: n("warnings"),
        fixable: n("fixable"),
        unformatted: x["files"].as_array().into_iter().flatten().filter(|f| f["hasIssues"] == true).filter_map(|f| f["path"].as_str().map(String::from)).collect(),
        legacy: x["legacy"].clone(),
        env_version: ver.to_string(),
        build_lints,
    }
}

/// What the env host needs to load an env (`envId`, `envMain`, `rootDir`, and `coreReactDir`/`aspectEnvDir` for core
/// envs and aspect-based ones): the env at the version the components use, from the workspace's install. Err: why the
/// host can't load it.
pub(crate) fn env_job_base(ws: &Workspace, nm: &std::path::Path, bitmap: &crate::workspace::bitmap::BitMap, env_id: &str, ver: &str) -> std::result::Result<Value, String> {
    let env_id = env_id.to_string();
    let ver = ver.to_string();
    // the core envs whose linter and formatter are the React env's: built from Bit's runtime (@teambit/react)
    let core_react = if CORE_REACT_FAMILY.contains(&env_id.as_str()) {
        match crate::compile::find_package_version(&nm, "@teambit/react", "").or_else(react_from_runtime) {
            Some(d) => Some(d),
            None => {
                return Err(crate::cmds!("a core env: Bit's runtime (@teambit/react) isn't installed ({BIT} install)").into());
            }
        }
    } else {
        None
    };
    if core_react.is_none() && crate::env_policy::is_core_env(&env_id) {
        return Err("a core env (it ships inside Bit)".into());
    }
    // an env that is a workspace component runs from its dist: compiled first when it isn't yet (legacy loads it
    // from the workspace either way)
    let in_workspace = bitmap.entries.iter().any(|e| e.id().to_string() == env_id);
    // a workspace env is the workspace's copy (linked into node_modules), whatever version the components last
    // snapped with - like legacy, which loads it from the workspace
    let ver = if in_workspace { String::new() } else { ver };
    let main = if core_react.is_some() { Ok(std::path::PathBuf::new()) } else { env_main(&nm, &env_id, &ver) };
    let main = main.or_else(|why| {
        if !in_workspace {
            return Err(why);
        }
        crate::compile::compile(ws, std::slice::from_ref(&env_id), false).map_err(|e| format!("compiling the env: {e:#}"))?;
        env_main(&nm, &env_id, &ver)
    });
    // an aspect-based env (no *.bit-env.js: an aspect registering an env built on a core env): its provider runs in
    // the host with the core envs standing in
    let mut aspect_env: Option<std::path::PathBuf> = None;
    let mut core_react = core_react;
    let main = match main {
        Ok(m) => m,
        Err(why) if why.starts_with("an aspect-based env") => {
            let pkg = crate::deps::detect::component_package_name(&ComponentId::parse_scoped(&env_id).0);
            match (crate::compile::find_package_version(&nm, &pkg, &ver), crate::compile::find_package_version(&nm, "@teambit/react", "").or_else(react_from_runtime)) {
                (Some(dir), Some(react)) => {
                    aspect_env = Some(dir);
                    core_react = Some(react);
                    std::path::PathBuf::new()
                }
                (_, None) => {
                    return Err(crate::cmds!("an aspect-based env: Bit's runtime (@teambit/react) isn't installed ({BIT} install)").into());
                }
                (None, _) => {
                    return Err(why);
                }
            }
        }
        Err(why) => {
            return Err(why);
        }
    };
    let mut job = json!({ "envId": env_id, "envMain": main, "rootDir": ws.root });
    if let Some(d) = &core_react {
        job["coreReactDir"] = json!(d);
    }
    if let Some(d) = &aspect_env {
        job["aspectEnvDir"] = json!(d);
    }
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// one host: batches of 40, as before hosts ran side by side; more hosts: an env's components spread over them,
    /// in batches of 8 to 40
    #[test]
    fn batches_spread_an_envs_components_over_the_hosts() {
        assert_eq!(batch_size(130, 1), 40);
        assert_eq!(batch_size(130, 4), 33);
        assert_eq!(batch_size(130, 8), 17);
        assert_eq!(batch_size(20, 8), 8);
        assert_eq!(batch_size(3, 8), 8);
        assert_eq!(batch_size(1000, 8), 40);
    }

    /// as many batches as contiguous chunks would make, balanced by files: a large component gets a batch of its own
    /// instead of carrying its neighbours; each batch in the components' order, the batches by their first component
    #[test]
    fn batches_are_balanced_by_files() {
        // 12 components, one large: chunks of 6 would put it with 5 neighbours (85 files and 30)
        let files = [60, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5];
        assert_eq!(balanced_batches(&files, 2, 40), vec![vec![0], (1..12).collect::<Vec<_>>()]);
        // at most `max` in a batch, even when the files would put more there
        assert_eq!(balanced_batches(&files, 2, 8), vec![vec![0, 9, 10, 11], (1..9).collect::<Vec<_>>()]);
        // equal sizes: spread evenly, in order
        assert_eq!(balanced_batches(&[1; 6], 3, 40), vec![vec![0, 3], vec![1, 4], vec![2, 5]]);
        assert!(balanced_batches(&[], 0, 40).is_empty());
    }

    fn plan(env_id: &str, jobs: std::ops::Range<usize>) -> EnvPlan {
        EnvPlan { env_id: env_id.into(), ver: "1.0.0".into(), base: Value::Null, unsupported: None, hits: Vec::new(), keys: HashMap::new(), jobs }
    }

    fn job(env: usize, files: usize) -> Job {
        Job { env, ids: Vec::new(), components: Vec::new(), files }
    }

    /// the costliest env's batches first, biggest batch first: by files when no env was timed, by files times each
    /// env's ms per file when some were (an env not timed costs the timed ones' median per file)
    #[test]
    fn the_costliest_envs_start_first() {
        let plans = [plan("a", 0..1), plan("b", 1..3), plan("c", 3..4)];
        let jobs = [job(0, 30), job(1, 10), job(1, 15), job(2, 20)];
        assert_eq!(job_order(&plans, &jobs, &HashMap::new()), vec![0, 2, 1, 3]);
        let costs = HashMap::from([("a@1.0.0".to_string(), 1.0), ("b@1.0.0".to_string(), 10.0)]);
        // b: 25 files × 10 ms; c: 20 × the median of 1 and 10 (10); a: 30 × 1
        assert_eq!(job_order(&plans, &jobs, &costs), vec![2, 1, 3, 0]);
    }

    /// a host stays on its env's jobs while there are some, then takes the next job in order
    #[test]
    fn a_host_stays_on_its_env_while_it_has_jobs() {
        let jobs = [job(0, 1), job(1, 1), job(0, 1), job(2, 1)];
        let mut q = Queue { rest: vec![0, 1, 2, 3] };
        assert_eq!(q.next(&jobs, None), Some(0));
        assert_eq!(q.next(&jobs, Some(0)), Some(2));
        assert_eq!(q.next(&jobs, Some(0)), Some(1));
        assert_eq!(q.next(&jobs, Some(1)), Some(3));
        assert_eq!(q.next(&jobs, Some(2)), None);
    }
}
