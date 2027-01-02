//! What an env contributes to a component's first Version: the env's type and icon, dev-file patterns,
//! schema, package.json changes, and the build tasks it plans. Legacy asks the running env; we copy it
//! from a component on the same env (the newest data the workspace has), or use Bit's core envs' values.
//! Preview settings come from the env too; compositions and docs data are computed from the component's
//! files by the version builder.

use std::path::Path;
use crate::platform::Canonical;

use serde_json::{json, Map, Value};

use crate::deps::core_aspects::{DEV_FILES_ASPECT, ENVS_ASPECT};
use crate::models::{ext_id, ComponentId, Version};
use crate::repo::Repository;

pub const SCHEMA_ASPECT: &str = "teambit.semantics/schema";
pub const PKG_ASPECT: &str = "teambit.pkg/pkg";
pub const BUILDER_ASPECT: &str = "teambit.pipelines/builder";
pub const PREVIEW_ASPECT: &str = "teambit.preview/preview";
pub const COMPOSITIONS_ASPECT: &str = "teambit.compositions/compositions";
pub const DOCS_ASPECT: &str = "teambit.docs/docs";

/// `(aspect, data)` in legacy's extension order, for a new component on `env` (`id` or `id@version`).
/// Sources, best first: a component on the same env version, the env itself (asked through the installed
/// Bit runtime, cached per env version; for a workspace env, per build, and before the sibling), a component on
/// another version of the env, Bit's core envs, and
/// when the env can't be asked, what legacy records whatever the env ([`env_unreachable`]).
pub fn for_new_component(
    root: &Path,
    repo: &Repository,
    components: &std::collections::HashMap<ComponentId, (String, String)>,
    own: &ComponentId,
    env: &str,
    main_file: &str,
) -> Vec<(&'static str, Value)> {
    let bare = env.split('@').next().unwrap_or(env);
    if let Some(readme) = readme_defaults(bare, main_file) {
        return readme;
    }
    // bitx's core envs: from their descriptor, with the schema aspect's data legacy records whatever the env (no pkg
    // props: no JavaScript package, as before they had descriptors)
    if let Some(d) = crate::core_envs::descriptor_of(bare) {
        let mut data = core_env_data(d);
        insert_in_order(&mut data, SCHEMA_ASPECT, schema_data(root));
        return data;
    }
    let (same, other) = from_sibling(repo, components, own, env, bare);
    // a workspace env's code can change without a new version (and a new env has none), so a sibling's data on the
    // same version may be another build's: the env's answer for its current build comes first, as legacy loads the env
    // as it is; a sibling only when the env can't be asked
    let workspace_env = components.contains_key(&ComponentId::parse_scoped(bare).0);
    let first = if workspace_env { from_runtime(root, env, main_file, Some(components)).or(same) } else { same.or_else(|| from_runtime(root, env, main_file, Some(components))) };
    let mut data = first
        .or(other)
        .or_else(|| core_defaults(bare))
        .or_else(|| from_env_host(root, env, main_file))
        .unwrap_or_else(|| env_unreachable(env));
    // legacy records the pkg aspect's data on every component (PkgMain's onComponentLoad: `{ packageJsonModification }`,
    // `{}` when nothing sets any): a source without it (a sibling an older bitx snapped, the env loaded natively by
    // an older env host) gets the env's props, when the env can be asked
    if !data.iter().any(|(n, _)| *n == PKG_ASPECT) {
        let workspace = components.contains_key(&ComponentId::parse_scoped(bare).0);
        if let Some(m) = env_package_json(root, env, workspace, main_file) {
            insert_in_order(&mut data, PKG_ASPECT, json!({ "packageJsonModification": m }));
        }
    }
    // the schema aspect's data, legacy's on every component whatever the env (SchemaMain.calcSchemaData)
    if !data.iter().any(|(n, _)| *n == SCHEMA_ASPECT) {
        insert_in_order(&mut data, SCHEMA_ASPECT, schema_data(root));
    }
    // the preview data of a component on an env loaded natively (legacy's calcPreviewData): the env's preview config
    // and what the env component's own Version says it supports
    if !data.iter().any(|(n, _)| *n == PREVIEW_ASPECT) {
        if let Some(p) = native_preview_data(root, repo, components, env, main_file) {
            insert_in_order(&mut data, PREVIEW_ASPECT, p);
        }
    }
    data
}

/// The schema aspect's data as legacy records it on load (SchemaMain.calcSchemaData: `{ disabled }`, its config's -
/// workspace.jsonc's `teambit.semantics/schema` over the default `false`).
pub fn schema_data(root: &Path) -> Value {
    let configured = crate::workspace::Workspace::find(root).ok().and_then(|ws| ws.config().ok().flatten()).and_then(|c| c[SCHEMA_ASPECT]["disabled"].as_bool());
    json!({ "disabled": configured.unwrap_or(false) })
}

/// legacy's calcPreviewData for a component on a non-core env, with the env loaded natively: `doesScaling` (true for an
/// env bundling its own template, else what the env component's Version records as `isScaling`), `onlyOverview` and
/// `useNameParam` (the env component's `supportsOnlyOverview` / `supportsUseNameParam`), then the env's preview config's
/// `strategyName` and `splitComponentBundle` (false when unset). None when either part isn't known here.
fn native_preview_data(root: &Path, repo: &Repository, components: &std::collections::HashMap<ComponentId, (String, String)>, env: &str, main_file: &str) -> Option<Value> {
    let bare = env.split('@').next().unwrap_or(env);
    if crate::deps::core_aspects::is_core_env(bare) {
        return None;
    }
    let _ = main_file;
    let config = env_host_answer_any(root, env)?.get("previewConfig").filter(|c| c.is_object()).cloned()?;
    let cid = ComponentId::parse_scoped(bare).0;
    let version = env.split_once('@').map(|(_, v)| v.to_string()).or_else(|| components.get(&cid).map(|(v, _)| v.clone())).filter(|v| !v.is_empty());
    // what the env component's Version records it supports; a Version without it (bitx records no preview data on a
    // component of a core env without a preview, the core empty env among them) - or a new workspace env, with no
    // Version yet - gets what legacy computes for any env component (calculateDataForEnvComponent: isScaling by its
    // preview config, true by default; the rest true)
    let recorded = match version {
        Some(version) => {
            let model = crate::models::ModelComponent::load(repo, &cid).ok()??;
            let env_version = Version::load(repo, &model.resolve(&version)?).ok()??;
            env_version.value["extensions"].as_array()?.iter().find(|e| ext_id(e).as_deref() == Some(PREVIEW_ASPECT)).map(|e| e["data"].clone()).filter(|d| d.get("supportsOnlyOverview").is_some())
        }
        None if components.contains_key(&cid) => None,
        None => return None,
    };
    let env_preview = recorded.unwrap_or_else(|| json!({ "isScaling": true, "supportsOnlyOverview": true, "supportsUseNameParam": true }));
    let strategy = config.get("strategyName").filter(|s| !s.is_null()).cloned();
    let does_scaling = strategy.as_ref().and_then(|s| s.as_str()) != Some("component") || env_preview["isScaling"] == true;
    let mut out = Map::new();
    out.insert("doesScaling".into(), does_scaling.into());
    out.insert("onlyOverview".into(), (env_preview["supportsOnlyOverview"] == true).into());
    out.insert("useNameParam".into(), (env_preview["supportsUseNameParam"] == true).into());
    if let Some(s) = strategy {
        out.insert("strategyName".into(), s);
    }
    out.insert("splitComponentBundle".into(), config.get("splitComponentBundle").filter(|v| !v.is_null()).cloned().unwrap_or(json!(false)));
    Some(Value::Object(out))
}

/// The env aspects in legacy's extension order (the order its onComponentLoad slot computes them in).
const ENV_ASPECT_ORDER: [&str; 8] = [ENVS_ASPECT, DEV_FILES_ASPECT, SCHEMA_ASPECT, PKG_ASPECT, PREVIEW_ASPECT, COMPOSITIONS_ASPECT, DOCS_ASPECT, BUILDER_ASPECT];

/// `(name, data)` added to an env-aspects list at its place in legacy's order.
fn insert_in_order(data: &mut Vec<(&'static str, Value)>, name: &'static str, value: Value) {
    let rank = |n: &str| ENV_ASPECT_ORDER.iter().position(|o| *o == n).unwrap_or(ENV_ASPECT_ORDER.len());
    let at = data.iter().position(|(n, _)| rank(n) > rank(name)).unwrap_or(data.len());
    data.insert(at, (name, value));
}

/// The env's package.json props (what legacy's mergePackageJsonProps starts from: the env's getPackageJsonProps),
/// best first: Bit's core envs' values, the env's cached answer (the batch probe), the env loaded natively in the
/// env host. None when the env can't be asked (not installed, an aspect-based env with no runtime to ask through).
pub fn env_package_json(root: &Path, env: &str, workspace: bool, main_file: &str) -> Option<Value> {
    let bare = env.split('@').next().unwrap_or(env);
    if let Some(d) = readme_defaults(bare, main_file).or_else(|| core_defaults(bare)) {
        return d.into_iter().find(|(n, _)| *n == PKG_ASPECT).map(|(_, d)| d["packageJsonModification"].clone());
    }
    // (the cache keyed as `workspace` says, else the other way: a caller may not know which the env is)
    if let Some(m) = env_pkg_modification(root, env, workspace).or_else(|| env_pkg_modification(root, env, !workspace)) {
        return Some(m);
    }
    let _ = main_file;
    env_host_answer_any(root, env)?.get("packageJson").filter(|m| m.is_object()).cloned()
}

/// What legacy's RemoveTypesTask reads of an env: whether it has package.json props at all (`getPackageJsonProps`,
/// a `package()` generator's), and their `types`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvPackageTypes {
    /// the env couldn't be asked (or answered `{}` from a cache that doesn't say which case it is)
    Unknown,
    /// the env has no package.json props (no `package()`, no `getPackageJsonProps`)
    NoProps,
    /// the env's props, with their `types` if they set one
    Props(Option<String>),
}

/// [`EnvPackageTypes`] of `env`: Bit's core envs' values, the env's cached props when they say something, else the
/// env loaded in the env host, which says whether the env defines package.json props at all.
pub fn env_package_types(root: &Path, env: &str, main_file: &str) -> EnvPackageTypes {
    let types = |m: &Value| m["types"].as_str().map(String::from);
    let bare = env.split('@').next().unwrap_or(env);
    if let Some(d) = readme_defaults(bare, main_file).or_else(|| core_defaults(bare)) {
        return d.into_iter().find(|(n, _)| *n == PKG_ASPECT).map(|(_, d)| EnvPackageTypes::Props(types(&d["packageJsonModification"]))).unwrap_or(EnvPackageTypes::Unknown);
    }
    // (cached props that set something come from props the env has; `{}` may be an env with none)
    if let Some(m) = env_pkg_modification(root, env, false).or_else(|| env_pkg_modification(root, env, true)).filter(|m| m.as_object().is_some_and(|o| !o.is_empty())) {
        return EnvPackageTypes::Props(types(&m));
    }
    match env_host_answer_any(root, env) {
        Some(a) if a["packageJsonDefined"] == Value::Bool(false) => EnvPackageTypes::NoProps,
        Some(a) if a["packageJsonDefined"] == Value::Bool(true) && a["packageJson"].is_object() => EnvPackageTypes::Props(types(&a["packageJson"])),
        _ => EnvPackageTypes::Unknown,
    }
}

/// The package.json props of a Version's env, for a Version that recorded none (an older bitx's, whose env data
/// came without them): what legacy recomputes when it loads the component (the pkg aspect's onCompAspectReCalc).
pub fn version_env_package_json(root: &Path, v: &Value) -> Option<Value> {
    let env = crate::models::env_of(v)?;
    env_package_json(root, &env, false, v["mainFile"].as_str().unwrap_or("index.ts"))
}

/// Whether a Version recorded its package.json changes (the pkg aspect's `packageJsonModification`).
pub fn records_package_json(v: &Value) -> bool {
    v["extensions"].as_array().into_iter().flatten().any(|e| ext_id(e).as_deref() == Some(PKG_ASPECT) && e["data"]["packageJsonModification"].is_object())
}

/// What legacy's dev-files slot records for an env Bit's runtime can't be asked about here, with the env loaded
/// natively in the env host (its class, or an aspect-based env's provider with the core envs standing in): the
/// tester's patterns (the env's `getTestsDevPatterns`, else the tester's defaults), the compositions' and the docs'
/// (the env's, then the aspect's own), and the env's own `getDevPatterns` - plus the compositions and docs aspects,
/// as [`env_unreachable`] records them. None when the env isn't installed and built, or doesn't load; answers are
/// kept for the process.
fn from_env_host(root: &Path, env: &str, main_file: &str) -> Option<Vec<(&'static str, Value)>> {
    let answer = env_host_answer(root, env, main_file)?;
    let list = |v: &Value| -> Option<Vec<Value>> { v.as_array().cloned() };
    let mut patterns = Map::new();
    patterns.insert("config".into(), json!([]));
    patterns.insert("teambit.defender/tester".into(), list(&answer["tests"]).map(Value::Array).unwrap_or_else(|| json!(TESTER_PATTERNS)));
    let with_own = |v: &Value, own: &[&str]| -> Value {
        let mut l = list(v).unwrap_or_default();
        l.extend(own.iter().map(|p| json!(p)));
        Value::Array(l)
    };
    patterns.insert(COMPOSITIONS_ASPECT.into(), with_own(&answer["compositions"], &COMPOSITION_PATTERNS));
    patterns.insert(DOCS_ASPECT.into(), with_own(&answer["docs"], &DOCS_PATTERNS));
    // getDevPatterns: a list keyed by the env, or patterns by name (`tests`, `compositions`, `docs` are those
    // aspects', legacy's registered names; any other is the env's)
    let mut add = |k: String, v: &Value| {
        let mut cur = patterns.get(&k).and_then(|c| c.as_array().cloned()).unwrap_or_default();
        cur.extend(v.as_array().cloned().unwrap_or_default());
        patterns.insert(k, Value::Array(cur));
    };
    match &answer["env"] {
        Value::Object(named) => {
            for (name, v) in named {
                let k = match name.as_str() {
                    "tests" => "teambit.defender/tester".to_string(),
                    "compositions" => COMPOSITIONS_ASPECT.to_string(),
                    "docs" => DOCS_ASPECT.to_string(),
                    _ => env.to_string(),
                };
                add(k, v);
            }
        }
        v => add(env.to_string(), &if v.is_array() { v.clone() } else { json!([]) }),
    }
    let mut out = Vec::new();
    // the env's descriptor (legacy's getEnvDescriptorFromEnvDef: type, id without the version, name, icon, description)
    if let Some(d) = answer.get("descriptor").and_then(|d| d.as_object()) {
        out.push((ENVS_ASPECT, descriptor_of(d, env)));
    }
    out.push((DEV_FILES_ASPECT, json!({ "devPatterns": Value::Object(patterns) })));
    // the env's package.json props (unknown for an aspect-based env: Bit's core envs it stands on aren't here)
    if let Some(m) = answer.get("packageJson").filter(|m| m.is_object()) {
        out.push((PKG_ASPECT, json!({ "packageJsonModification": m })));
    }
    out.extend([(COMPOSITIONS_ASPECT, json!({})), (DOCS_ASPECT, json!({}))]);
    Some(out)
}

/// An env's descriptor as the envs aspect records it, from the env host's `descriptor` (its keys in legacy's order).
fn descriptor_of(d: &Map<String, Value>, env: &str) -> Value {
    let mut m = Map::new();
    if let Some(t) = d.get("type") {
        m.insert("type".into(), t.clone());
    }
    m.insert("id".into(), json!(env.split('@').next().unwrap_or(env)));
    for k in ["name", "icon", "description"] {
        if let Some(v) = d.get(k).filter(|v| !v.is_null()) {
            m.insert(k.into(), v.clone());
        }
    }
    Value::Object(m)
}

/// The env host's answer for `env` ([`ask_env_host`]), kept for the process.
/// The env host's answer for `env` for any main file already asked, else for `index.ts` (what doesn't depend on the
/// main file: its package.json props, descriptor, preview config).
fn env_host_answer_any(root: &Path, env: &str) -> Option<Value> {
    let known = ENV_HOST_ASKED.lock().unwrap().as_ref().and_then(|a| a.iter().find(|((e, _), (_, v))| e == env && v.is_some()).map(|(_, (_, v))| v.clone()));
    match known {
        Some(a) => a,
        None => env_host_answer(root, env, "index.ts"),
    }
}

/// The env host's answers by (env, main file), each with the [`core_aspects_generation`] it was asked at: an answer
/// is kept for the process, a failure only until Bit's core aspects are linked again (an env importing them - as
/// bitdev's envs' testers import `@teambit/workspace` - fails to load before, and loads after).
type EnvHostAnswers = std::collections::HashMap<(String, String), (u64, Option<Value>)>;

static CORE_ASPECTS_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bumped each time Bit's core aspects are linked into a workspace's node_modules (an install, `link`, Bit's runtime
/// becoming ready): what failed to load before may load now.
pub fn core_aspects_linked() {
    CORE_ASPECTS_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

fn core_aspects_generation() -> u64 {
    CORE_ASPECTS_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}
static ENV_HOST_ASKED: std::sync::Mutex<Option<EnvHostAnswers>> = std::sync::Mutex::new(None);

fn env_host_answer(root: &Path, env: &str, main_file: &str) -> Option<Value> {
    let key = (env.to_string(), main_file.to_string());
    let cached = ENV_HOST_ASKED.lock().unwrap().get_or_insert_with(Default::default).get(&key).cloned();
    match cached {
        Some((_, Some(a))) => Some(a),
        // a failure, while nothing that could change it happened
        Some((generation, None)) if generation == core_aspects_generation() => None,
        _ => {
            let generation = core_aspects_generation();
            let a = ask_env_host(root, env, main_file);
            ENV_HOST_ASKED.lock().unwrap().get_or_insert_with(Default::default).insert(key, (generation, a.clone()));
            a
        }
    }
}

/// The env host's `dev-patterns` answer for `env`, when the env is installed and built (never compiled for this).
fn ask_env_host(root: &Path, env: &str, main_file: &str) -> Option<Value> {
    if crate::deps::core_aspects::is_core_env(env) {
        return None;
    }
    let (bare, ver) = env.split_once('@').unwrap_or((env, ""));
    let ws = crate::workspace::Workspace::find(root).ok()?;
    let bitmap = ws.bitmap().ok()?;
    let nm = root.join("node_modules");
    let in_workspace = bitmap.entries.iter().any(|e| e.id().to_string() == bare);
    let ver = if in_workspace { "" } else { ver };
    if let Err(why) = crate::defender::env_main(&nm, bare, ver) {
        // an aspect-based env runs inside Bit (the React env from Bit's runtime): what a snap records about it comes
        // only from there - Bit's runtime (bitx's own) is installed for it rather than
        // recording only what any env gets
        let react = nm.join("@teambit/react").exists() || crate::ui::runtime::installed_bit_core().is_some() || runtime_for_env_data(env).is_some();
        if !why.starts_with("an aspect-based env") || !react {
            return None;
        }
    }
    let mut job = crate::defender::env_job_base(&ws, &nm, &bitmap, bare, ver).ok()?;
    job["type"] = json!("dev-patterns");
    job["mainFile"] = json!(main_file);
    let ask = |job: Value| crate::env_host::EnvHost::new().call(job);
    let r = match ask(job.clone()) {
        Ok(r) => r,
        // the env imports Bit's core aspects (bitdev's envs' testers import `@teambit/workspace`), which an install on a
        // machine without Bit's runtime left unlinked: they're linked from Bit's runtime - installed for it, as for any
        // command running Bit's code - and the env asked again, in a fresh host
        Err(e) if missing_core_aspect(&format!("{e:#}")) && link_core_aspects_for(&nm, env) => ask(job).map_err(|e| crate::progress::log(&format!("env data: {env}'s dev patterns, with Bit's core aspects linked: {e:#}"))).ok()?,
        Err(e) => {
            crate::progress::log(&format!("env data: {env}'s dev patterns: {e:#}"));
            return None;
        }
    };
    r.is_object().then_some(r)
}

/// Whether an env's load failed on a Bit core aspect package it imports that isn't there (`@teambit/workspace`).
fn missing_core_aspect(error: &str) -> bool {
    (error.contains("ERR_MODULE_NOT_FOUND") || error.contains("MODULE_NOT_FOUND") || error.contains("Cannot find module") || error.contains("Cannot find package"))
        && ["Cannot find package '@teambit/", "Cannot find module '@teambit/"].iter().any(|m| error.contains(m))
}

/// Links Bit's core aspects into the workspace's node_modules `nm` from Bit's runtime (installed for it when it isn't on
/// the machine), as the install does when the runtime is there. Whether any were linked or already in place.
fn link_core_aspects_for(nm: &Path, env: &str) -> bool {
    crate::progress::log(&format!("env data: {env} imports Bit's core aspects, which aren't linked: linking them from Bit's runtime"));
    let Some(rt) = runtime_for_env_data(env) else { return false };
    match crate::install::link_missing_core_aspects(nm, &rt) {
        Ok(n) => {
            let _ = std::fs::remove_file(nm.join(crate::ui::runtime::CORE_ASPECTS_PENDING));
            crate::progress::log(&format!("env data: linked {n} of Bit's core aspects"));
            core_aspects_linked();
            true
        }
        Err(e) => {
            crate::progress::log(&format!("env data: linking Bit's core aspects: {e:#}"));
            false
        }
    }
}

/// What legacy records on every component whatever its env, for an env bitx can't ask (no Bit runtime to ask
/// it through, the probe failed, nothing cached) and no component on it to copy from: the dev patterns Bit's
/// aspects register (dev-files computeDevPatternsFromSlot) - the tester's default spec patterns (its config,
/// used when the env has no getTestsDevPatterns), the compositions aspect's compositionFilePattern and the docs
/// aspect's patterns - and the compositions and docs aspects, whose data the version builder reads from the
/// files. The env's own patterns, preview settings and build tasks are unknown, so they're left out. Never
/// cached: the env answering later wins.
fn env_unreachable(env: &str) -> Vec<(&'static str, Value)> {
    if first_time(&format!("fallback\n{env}")) {
        crate::progress::log(&format!("env data: {env} couldn't be asked and nothing is cached: recording only the aspects legacy records for any env (tester, compositions and docs dev patterns)"));
    }
    let mut patterns = Map::new();
    patterns.insert("config".into(), json!([]));
    patterns.insert("teambit.defender/tester".into(), json!(TESTER_PATTERNS));
    patterns.insert(COMPOSITIONS_ASPECT.into(), json!(COMPOSITION_PATTERNS));
    patterns.insert(DOCS_ASPECT.into(), json!(DOCS_PATTERNS));
    vec![(DEV_FILES_ASPECT, json!({ "devPatterns": Value::Object(patterns) })), (COMPOSITIONS_ASPECT, json!({})), (DOCS_ASPECT, json!({}))]
}

/// What a component on one of bitx's core envs records about its env, from the env's descriptor: the env itself
/// ([`core_envs_aspect_data`]), its test files as the tester's dev patterns, its fixtures and config as the env's own,
/// its docs page; no compositions (they're JavaScript previews).
pub fn core_env_data(d: &bitx_env::Descriptor) -> Vec<(&'static str, Value)> {
    let mut patterns = Map::new();
    patterns.insert("config".into(), json!([]));
    patterns.insert("teambit.defender/tester".into(), json!(d.test_patterns));
    patterns.insert(COMPOSITIONS_ASPECT.into(), json!([]));
    patterns.insert(DOCS_ASPECT.into(), json!(d.docs));
    patterns.insert(d.id.into(), json!(d.dev_patterns));
    vec![(ENVS_ASPECT, core_envs_aspect_data(d)), (DEV_FILES_ASPECT, json!({ "devPatterns": Value::Object(patterns) })), (COMPOSITIONS_ASPECT, json!({})), (DOCS_ASPECT, json!({}))]
}

/// The envs aspect's data for a component on a core env, as legacy records an env's descriptor (environments.main
/// getEnvDescriptorFromEnvDef: `{ type, id, name, icon, description }`, the id without a version): what Bit Cloud's
/// env badge, its component cards and its env filter show.
pub fn core_envs_aspect_data(d: &bitx_env::Descriptor) -> Value {
    json!({ "type": d.kind, "id": d.id, "name": d.name, "icon": d.icon, "description": d.description })
}

/// The tester's default spec patterns (tester.main.runtime defaultConfig).
const TESTER_PATTERNS: [&str; 2] = ["**/*.spec.+(js|ts|jsx|tsx)", "**/*.test.+(js|ts|jsx|tsx)"];
/// The compositions aspect's default compositionFilePattern.
const COMPOSITION_PATTERNS: [&str; 1] = ["**/*.composition?(s).*"];
/// The docs aspect's default patterns.
const DOCS_PATTERNS: [&str; 1] = ["**/*.docs.*"];

/// True the first time `key` is seen in this process: an env that can't be asked is tried (and reported) once
/// per command, not once per component on it.
fn first_time(key: &str) -> bool {
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
    SEEN.lock().unwrap().get_or_insert_with(Default::default).insert(key.to_string())
}

/// Bit's runtime (bitx's own, in ~/.bitx/runtime), installed when it isn't on the machine,
/// for what a snap records about `env` that only Bit's runtime can answer. Tried once per process: a failed install
/// is reported, and the env's data falls back as without a runtime.
fn runtime_for_env_data(env: &str) -> Option<std::path::PathBuf> {
    static RUNTIME: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            crate::progress::log(&format!("env data: {env} is asked through Bit's runtime"));
            crate::ui::runtime::bit_core().map_err(|e| crate::ui::console::get().line(&format!(" ⚠ Bit's runtime couldn't be installed, so env data is recorded without it: {e:#}"))).ok()
        })
        .clone()
}

/// The workspace's own Bit (`node_modules/@teambit/bit`, linked from Bit's runtime) when it can be loaded. One whose
/// install left it waiting for Bit's core aspects (Bit's runtime wasn't on the machine) gets them now when
/// `may_install` (a snap or tag: what it records about its envs comes from their answer through Bit, as with the
/// runtime there) - never for an install or a link.
fn workspace_bit(root: &Path, may_install: bool) -> Option<std::path::PathBuf> {
    // (links the runtime's layout left dangling: re-pointed first)
    crate::install::heal_runtime_links(root);
    let loadable = |bit: &Path| bit.join("dist").join("load-bit.js").exists();
    let nm = root.join("node_modules");
    if let Some(bit) = nm.join(crate::install::BIT_RUNTIME).canonical().ok().filter(|b| loadable(b)) {
        return Some(bit);
    }
    let pending = nm.join(crate::ui::runtime::CORE_ASPECTS_PENDING);
    if !may_install || !pending.exists() {
        return None;
    }
    let rt = runtime_for_env_data("the workspace's envs")?;
    // (the runtime links the workspaces waiting for it once per process: this one, now, if that already ran)
    if pending.exists() {
        match crate::install::link_missing_core_aspects(&nm, &rt) {
            Ok(_) => {
                let _ = std::fs::remove_file(&pending);
            }
            Err(e) => crate::progress::log(&format!("env data: linking Bit's core aspects: {e:#}")),
        }
    }
    nm.join(crate::install::BIT_RUNTIME).canonical().ok().filter(|b| loadable(b))
}

/// The Bit package to ask `env` through: the workspace's ([`workspace_bit`], installed for a snap when the workspace
/// waits for it), else Bit's runtime when it's installed already and the env's package is installed in the workspace
/// from a registry - not one of `workspace_ids` (`None`: unknown - an install or a link asking - so not asked), and
/// not missing. Not with `BITX_BIT_CLOUD=off`: loading the env, Bit's runtime asks bit.cloud for it.
fn bit_package(root: &Path, env: &str, workspace_ids: Option<&std::collections::HashMap<ComponentId, (String, String)>>) -> Option<std::path::PathBuf> {
    let loadable = |bit: &Path| bit.join("dist").join("load-bit.js").exists();
    let nm = root.join("node_modules");
    if let Some(bit) = workspace_bit(root, workspace_ids.is_some()) {
        return Some(bit);
    }
    let id = ComponentId::parse_scoped(env.split('@').next().unwrap_or(env)).0;
    if crate::cloud_gate::bit_cloud_off() || workspace_ids.is_none_or(|ids| ids.contains_key(&id)) || !nm.join(crate::deps::detect::component_package_name(&id)).join("package.json").exists() {
        return None;
    }
    let bit = crate::ui::runtime::installed_bit_core()?.join(crate::install::BIT_RUNTIME);
    loadable(&bit).then(|| {
        crate::progress::log(&format!("env data: the workspace has no loadable {}: asking {env} through bitx's runtime", crate::install::BIT_RUNTIME));
        bit
    })
}

fn env_cache(key: &str) -> std::path::PathBuf {
    // v3: with env components' self descriptors; v4: the workspace's paths in it relative (see `to_cache`)
    crate::platform::bitx_dir().join("env-data").join(format!("{}.v4.json", key.replace(['/', '@', '#'], "_")))
}

/// What an env records has the workspace's absolute paths in it (its config files, the binaries it runs, as
/// resolved in the workspace's node_modules), and legacy records the current workspace's. The cache is one per env
/// version, so they're stored as placeholders - the workspace root as given, and as resolved through links - and
/// put back for the workspace that reads them.
const WS_PLACEHOLDERS: [&str; 2] = ["<bitx:workspace-real>", "<bitx:workspace>"];

/// The workspace root's two forms (resolved, as given), as they appear inside JSON strings.
fn ws_forms(root: &Path) -> [String; 2] {
    let json = |p: &Path| {
        let s = serde_json::to_string(&p.to_string_lossy()).unwrap_or_default();
        s[1..s.len().saturating_sub(1)].to_string()
    };
    // (without Windows' `\\?\` prefix: Node's paths never have it)
    [json(&crate::platform::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())), json(root)]
}

/// `text` with each whole `from` path (followed by a separator or the string's end, not a sibling's longer name)
/// replaced by `to`.
fn replace_path(text: &str, from: &str, to: &str) -> String {
    if from.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(from) {
        let after = &rest[i + from.len()..];
        out.push_str(&rest[..i]);
        out.push_str(if after.starts_with(['/', '\\', '"']) { to } else { from });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// An env's answer as cached: the workspace root's paths as placeholders (the resolved form first: the given one
/// may be a prefix of it).
fn to_cache(root: &Path, data: &Value) -> String {
    let [real, given] = ws_forms(root);
    let text = replace_path(&data.to_string(), &real, WS_PLACEHOLDERS[0]);
    replace_path(&text, &given, WS_PLACEHOLDERS[1])
}

/// A cached answer for the workspace at `root`.
fn from_cache(root: &Path, text: &str) -> String {
    let [real, given] = ws_forms(root);
    text.replace(WS_PLACEHOLDERS[0], &real).replace(WS_PLACEHOLDERS[1], &given)
}

/// Envs whose probe failed in this process (cache key → why): not asked again by this command, never cached on
/// disk - the next command asks again (the failure may be the machine's: offline, an install pending).
static FAILED: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> = std::sync::Mutex::new(None);

fn failed(key: &str) -> Option<String> {
    FAILED.lock().unwrap().as_ref().and_then(|f| f.get(key).cloned())
}

/// Envs whose probe was stopped in this process (no answer for [`probe_idle_timeout`], or killed): neither probe
/// asks them again in this command - what stopped it would stop the next one too - and they count as failed.
static STOPPED: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);

fn stopped(key: &str) -> bool {
    STOPPED.lock().unwrap().as_ref().is_some_and(|s| s.contains(key))
}

fn mark_stopped(key: &str, why: String) {
    STOPPED.lock().unwrap().get_or_insert_with(Default::default).insert(key.to_string());
    FAILED.lock().unwrap().get_or_insert_with(Default::default).insert(key.to_string(), why);
}

/// The env's answer: cached on this machine, else stored on the env's own Version ([`stored`]). An error recorded by
/// an older bitx (which cached failures) isn't an answer: it's dropped, so the env is asked again.
fn cached(root: &Path, key: &str) -> Option<Value> {
    let path = env_cache(key);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return stored(root, key),
    };
    let Ok(data) = serde_json::from_str::<Value>(&from_cache(root, &text)) else { return stored(root, key) };
    if data.get("error").is_some() {
        let _ = std::fs::remove_file(&path);
        return stored(root, key);
    }
    Some(data)
}

/// The key in an env component's envs data (`teambit.envs/envs`) under which a snap stores the env's answer for the
/// components on it: what the env records on their snaps (`aspects`, `plannedTasks`, as the probe answers them, the
/// workspace's paths as placeholders) and the env build it was asked at (`build`, the hash in a workspace env's cache
/// key). A snap of a component on that env version then reads it instead of starting Bit's runtime to ask the env
/// (~30s on a machine whose cache is empty: every fresh CI runner). Legacy keeps extension data it doesn't know as it
/// is, and recomputes the envs data when it snaps the env itself.
pub const STORED_ENV_DATA: &str = "bitxEnvData";

/// The format of [`STORED_ENV_DATA`]: a reader skips any other.
const STORED_ENV_DATA_FORMAT: u64 = 1;

/// `(id, version, build)` of a cache key: `id@version` (an exported env), `id@version#build` (a workspace env).
fn split_key(key: &str) -> Option<(&str, &str, Option<&str>)> {
    let (rest, build) = match key.split_once('#') {
        Some((r, b)) => (r, Some(b)),
        None => (key, None),
    };
    let (id, version) = rest.rsplit_once('@')?;
    (!id.is_empty() && !version.is_empty()).then_some((id, version, build))
}

/// The answer stored on the env's Version at the key's version ([`STORED_ENV_DATA`]), read from the workspace's
/// scope: for a workspace env only when it was stored for the build the key names (the env's code as installed now).
/// Kept for the process; never written to the cache on disk, which holds what envs answered on this machine.
/// `BITX_STORED_ENV_DATA=off`: not read (the env is asked, as before).
fn stored(root: &Path, key: &str) -> Option<Value> {
    type Stored = std::collections::HashMap<(std::path::PathBuf, String), Option<Value>>;
    static STORED: std::sync::Mutex<Option<Stored>> = std::sync::Mutex::new(None);
    if std::env::var("BITX_STORED_ENV_DATA").is_ok_and(|v| v == "off" || v == "0") {
        return None;
    }
    let memo = (root.to_path_buf(), key.to_string());
    if let Some(known) = STORED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&memo).cloned()) {
        return known;
    }
    let found = read_stored(root, key);
    if found.is_some() {
        crate::progress::log(&format!("env data: {key} read from the env's version (not asked)"));
    }
    STORED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(memo, found.clone());
    found
}

fn read_stored(root: &Path, key: &str) -> Option<Value> {
    let (id, version, build) = split_key(key)?;
    let ws = crate::workspace::Workspace::find(root).ok()?;
    let repo = Repository::open(&ws.scope_path).ok()?;
    let cid = ComponentId::parse_scoped(id).0;
    let model = crate::models::ModelComponent::load(&repo, &cid).ok()??;
    // a workspace env is probed at its exported head on main (a lane snap of it isn't loadable outside the lane), but
    // its build may be the one .bitmap's version stored: that one too - the build is what must match
    let mut versions = vec![version.to_string()];
    if build.is_some() {
        if let Some(v) = ws.bitmap().ok().and_then(|b| b.entries.iter().find(|e| e.id() == cid).map(|e| e.version().to_string())).filter(|v| !v.is_empty() && v != version) {
            versions.push(v);
        }
    }
    versions.iter().find_map(|version| {
        let v = Version::load(&repo, &model.resolve(version)?).ok()??;
        let envs = v.value["extensions"].as_array()?.iter().find(|e| ext_id(e).as_deref() == Some(ENVS_ASPECT))?;
        stored_answer(root, &envs["data"][STORED_ENV_DATA], build)
    })
}

/// An answer from a [`STORED_ENV_DATA`] entry, for `build` (a workspace env's) when given.
fn stored_answer(root: &Path, entry: &Value, build: Option<&str>) -> Option<Value> {
    if entry["v"].as_u64() != Some(STORED_ENV_DATA_FORMAT) || !entry["aspects"].is_object() || !entry["plannedTasks"].as_array().is_some_and(|t| !t.is_empty()) {
        return None;
    }
    if build.is_some_and(|b| entry["build"].as_str() != Some(b)) {
        return None;
    }
    let data = json!({ "aspects": entry["aspects"], "plannedTasks": entry["plannedTasks"] });
    serde_json::from_str(&from_cache(root, &data.to_string())).ok()
}

/// What a snap of the workspace env `env` (its id) stores on its new Version ([`STORED_ENV_DATA`]): the env's answer
/// for its build as installed now, when it's known (it answered, here or on the Version it was snapped from), else
/// `parent`'s entry (the Version snapped from) when that was stored for the same build. None: nothing to store.
pub fn env_data_to_store(root: &Path, env: &str, parent: &Value) -> Option<Value> {
    let key = env_key(root, env, true)?;
    let build = split_key(&key)?.2?;
    match cached(root, &key).filter(|d| d["aspects"].is_object() && d["plannedTasks"].as_array().is_some_and(|t| !t.is_empty())) {
        Some(data) => {
            let text = to_cache(root, &json!({ "aspects": data["aspects"], "plannedTasks": data["plannedTasks"] }));
            let data: Value = serde_json::from_str(&text).ok()?;
            Some(json!({ "v": STORED_ENV_DATA_FORMAT, "build": build, "aspects": data["aspects"], "plannedTasks": data["plannedTasks"] }))
        }
        None => (parent["v"].as_u64() == Some(STORED_ENV_DATA_FORMAT) && parent["build"].as_str() == Some(build)).then(|| parent.clone()),
    }
}

/// The workspace's scope objects: a probe loads the envs' components from them, as the workspace would, instead of
/// fetching them from their remotes.
fn scope_objects(root: &Path) -> Option<std::path::PathBuf> {
    Some(crate::workspace::Workspace::find(root).ok()?.scope_path.join("objects")).filter(|p| p.is_dir())
}

/// A workspace env as Bit would load it: the version installed in node_modules (its compiled package), and that
/// build's content, so an edited env is asked again. Kept for the process for each (workspace, env) while none of the
/// files and directories it was computed from changed (their modification times, a stat each): a command asks for
/// it several times per component (the env's plan, package.json props, preview, descriptor, whether it's cached),
/// and a long-running one (`start`) sees the env rebuilt.
fn installed_env(root: &Path, env: &str) -> Option<(String, String)> {
    type Installed = std::collections::HashMap<(std::path::PathBuf, String), ((String, String), Stamp)>;
    static INSTALLED: std::sync::Mutex<Option<Installed>> = std::sync::Mutex::new(None);
    let id = env.split('@').next().unwrap_or(env);
    let key = (root.to_path_buf(), id.to_string());
    let known = INSTALLED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key).cloned());
    if let Some((out, stamp)) = known {
        if stamp.iter().all(|(p, t)| modified(p) == *t) {
            return Some(out);
        }
    }
    let pkg = crate::deps::detect::component_package_name(&crate::models::ComponentId::parse_scoped(id).0);
    let dir = root.join("node_modules").join(&pkg);
    let pj: Value = serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()?;
    let ver = pj["componentId"]["version"].as_str().or(pj["version"].as_str())?.to_string();
    // the env's build: changes when its code does - the env class, its preview config, an env it extends - not only
    // the entry file, which typically just re-exports the class (a timestamp would change on every copy)
    let nm = root.join("node_modules");
    let envs = workspace_env_packages(root);
    let mut stamp: Stamp = vec![(dir.join("package.json"), modified(&dir.join("package.json")))];
    let built = crate::hash::sha1_hex(build_fingerprint(&nm, &pkg, &envs, &mut Default::default(), &mut stamp).as_bytes())[..12].to_string();
    // asked at a version Bit can load: a local snap that isn't exported yet is unknown outside this workspace,
    // so the env is asked at its exported head. The key is what the probe loads - that version and the build - not
    // the installed version: each snap of the env writes a new local version into its package.json, and the answer
    // for the same build at the same exported head is the same
    let probe = exported_version(root, id, &ver).unwrap_or_else(|| ver.clone());
    let out = (format!("{id}@{probe}"), format!("{id}@{probe}#{built}"));
    INSTALLED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(key, (out.clone(), stamp));
    Some(out)
}

/// The files and directories an env's key was computed from, with their modification times then.
type Stamp = Vec<(std::path::PathBuf, Option<std::time::SystemTime>)>;

fn modified(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// The workspace's components that are envs, by package name: those whose installed build has an env file
/// (`*.bit-env.js`, `*.env.js`). An env's key follows only these among the packages it imports - the envs it extends -
/// never every workspace component it mentions. (Asked only when an env's key is computed, which [`installed_env`]
/// keeps.)
fn workspace_env_packages(root: &Path) -> std::collections::HashSet<String> {
    let nm = root.join("node_modules");
    crate::workspace::Workspace::find(root)
        .ok()
        .and_then(|ws| ws.bitmap().ok())
        .map(|b| b.entries.iter().map(|e| crate::deps::detect::component_package_name(&e.id())).filter(|p| crate::node_resolve::env_main_file(&nm.join(p)).is_some()).collect())
        .unwrap_or_default()
}

/// What a workspace env's build is, for its cache key: its compiled files (`dist/`, source maps left out; a plain-JS
/// env without one: its own files outside node_modules, package.json left out - a snap rewrites its version), each as
/// path and content hash, then the same for the workspace envs it extends (`envs`: among the packages its package.json
/// lists or its scripts require), each once. Cheap next to the probe it saves: an env's build is small.
fn build_fingerprint(nm: &Path, pkg: &str, envs: &std::collections::HashSet<String>, seen: &mut std::collections::HashSet<String>, stamp: &mut Stamp) -> String {
    if !seen.insert(pkg.to_string()) {
        return String::new();
    }
    let dir = nm.join(pkg);
    let Ok(pj_bytes) = std::fs::read(dir.join("package.json")) else { return String::new() };
    let mut out = format!("{pkg}\n");
    let built = if dir.join("dist").is_dir() { dir.join("dist") } else { dir.clone() };
    let mut files: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut stack = vec![built.clone()];
    while let Some(d) = stack.pop() {
        stamp.push((d.clone(), modified(&d)));
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            match e.file_type() {
                Ok(t) if t.is_dir() && name != "node_modules" => stack.push(p),
                Ok(t) if !t.is_dir() && !name.ends_with(".map") && !(d == dir && name == "package.json") => {
                    stamp.push((p.clone(), modified(&p)));
                    let rel = p.strip_prefix(&built).unwrap_or(&p).to_string_lossy().replace('\\', "/");
                    files.push((rel, p));
                }
                _ => {}
            }
        }
    }
    files.sort();
    let pj: Value = serde_json::from_slice(&pj_bytes).unwrap_or(Value::Null);
    // the envs it extends: workspace envs its package.json lists, or its scripts require (a new component's
    // package.json doesn't list its component dependencies yet)
    let others: Vec<&String> = envs.iter().filter(|e| e.as_str() != pkg).collect();
    let mut deps: Vec<String> = ["dependencies", "peerDependencies", "devDependencies"]
        .iter()
        .flat_map(|k| pj[*k].as_object().into_iter().flat_map(|m| m.keys().cloned()))
        .filter(|d| d != pkg && envs.contains(d))
        .collect();
    for (rel, p) in files {
        let bytes = std::fs::read(&p).unwrap_or_default();
        out.push_str(&format!("{rel} {}\n", crate::hash::sha1_hex(&bytes)));
        if !others.is_empty() && [".js", ".cjs", ".mjs"].iter().any(|x| rel.ends_with(x)) {
            let text = String::from_utf8_lossy(&bytes);
            deps.extend(others.iter().filter(|w| text.contains(&format!("\"{w}")) || text.contains(&format!("'{w}"))).map(|w| (*w).clone()));
        }
    }
    deps.sort();
    deps.dedup();
    for d in deps {
        out.push_str(&build_fingerprint(nm, &d, envs, seen, stamp));
    }
    out
}

/// The version to load a workspace env at when `ver` isn't exported (a local snap, or one a reset undid): its
/// head on the remote's main as the local scope knows it.
fn exported_version(root: &Path, id: &str, ver: &str) -> Option<String> {
    let ver = ver.strip_prefix("0.0.0-").unwrap_or(ver);
    if !crate::hash::is_hash(ver) {
        return None;
    }
    let ws = crate::workspace::Workspace::find(root).ok()?;
    let repo = crate::repo::Repository::open(&ws.scope_path).ok()?;
    let cid = crate::models::ComponentId::parse_scoped(id).0;
    let model = crate::models::ModelComponent::load(&repo, &cid).ok()??;
    let main = crate::heads::LaneId { scope: cid.scope.clone(), name: crate::heads::DEFAULT_LANE.into() };
    let head = crate::heads::RemoteRefs::new(&repo).get(&main, &cid).ok()??;
    // exported: the remote head or one of its ancestors (a local snap, or one undone by reset, is neither)
    let exported = crate::heads::VersionGraph::load(&repo, &cid).ok()?.ancestors(&head).ok()?;
    (!exported.iter().any(|h| h == ver)).then(|| model.display_version(&head))
}

/// The cache key for an env (`workspace`: a workspace component, probed as installed).
fn env_key(root: &Path, env: &str, workspace: bool) -> Option<String> {
    if workspace {
        installed_env(root, env).map(|(_, key)| key)
    } else {
        Some(env.to_string())
    }
}

/// Asks every env not asked yet what it records on a snap - one throwaway workspace with a probe per env and
/// Bit's runtime loaded once (env_data_batch.js) - and caches each answer. `envs`: (id@version, whether it's a
/// workspace component, a main file name). Returns the envs that couldn't be asked, with why: Bit's runtime
/// failed to load them (an env with no runtime to ask it through isn't one - its data falls back as before).
pub fn prewarm(root: &Path, envs: &[(String, bool, String)]) -> Vec<(String, String)> {
    let mut asked: Vec<(String, String)> = Vec::new();
    let nm = root.join("node_modules");
    let bit = nm.join("@teambit").join("bit").canonical().ok();
    let mut jobs: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (env, workspace, main) in envs {
        if crate::deps::core_aspects::is_core_env(env) || (!*workspace && !env.contains('@')) {
            continue;
        }
        let Some(key) = env_key(root, env, *workspace) else { continue };
        asked.push((env.clone(), key.clone()));
        if !seen.insert(key.clone()) || cached(root, &key).is_some() || failed(&key).is_some() {
            continue;
        }
        let probe = if *workspace { installed_env(root, env).map(|(p, _)| p).unwrap_or_else(|| env.clone()) } else { env.clone() };
        let mut job = json!({ "key": key, "env": probe, "mainFile": main.rsplit('/').next().unwrap_or(main) });
        if *workspace {
            // (installed as a link to the workspace's build: loaded from there whatever version it's probed at)
            let id = ComponentId::parse_scoped(env.split('@').next().unwrap_or(env)).0;
            job["package"] = json!(crate::deps::detect::component_package_name(&id));
        }
        jobs.push(job);
    }
    let failures = |asked: &[(String, String)]| -> Vec<(String, String)> {
        let mut seen = std::collections::HashSet::new();
        asked.iter().filter_map(|(env, key)| Some((env.clone(), failed(key)?))).filter(|(env, _)| seen.insert(env.clone())).collect()
    };
    // the install's background warm-up asking this workspace's envs now: its answers are waited for, not asked twice
    if !jobs.is_empty() && wait_for_warm_up(root) {
        jobs.retain(|j| j["key"].as_str().is_some_and(|k| cached(root, k).is_none()));
    }
    if jobs.is_empty() {
        return failures(&asked);
    }
    // (asked through the workspace's Bit: one waiting for Bit's runtime gets it now, as with the runtime there)
    let Some(bit) = bit.or_else(|| workspace_bit(root, true)) else { return Vec::new() };
    let Some(node) = crate::env_host::node_binary() else { return Vec::new() };
    let dir = crate::platform::bitx_dir();
    let script = dir.join("env-data-batch.cjs");
    if std::fs::create_dir_all(&dir).is_err() || std::fs::write(&script, concat!(include_str!("env_data_batch.js"), include_str!("deps_cache_guard.js"))).is_err() {
        return Vec::new();
    }
    let objects = scope_objects(root);
    // the workspace's components, for the probe to have them too (a workspace env loads as one)
    let ws_file = dir.join(format!("env-ws-{}.json", std::process::id()));
    let ws = crate::workspace::Workspace::find(root).ok();
    let entries: Map<String, Value> = ws.as_ref().and_then(|ws| ws.bitmap().ok()).map(|b| b.entries.iter().map(|e| (e.key.clone(), e.value.clone())).collect()).unwrap_or_default();
    // (and its variants: a workspace env is configured as one there)
    let variants = ws.as_ref().and_then(|ws| ws.config().ok().flatten()).map(|c| c["teambit.workspace/variants"].clone()).unwrap_or(Value::Null);
    if std::fs::write(&ws_file, json!({ "root": root, "entries": entries, "variants": variants }).to_string()).is_err() {
        return Vec::new();
    }
    let _ = std::fs::create_dir_all(env_cache("x").parent().unwrap());
    crate::progress::phase(format!("asking {} env{} for their build tasks (once per env version)", jobs.len(), if jobs.len() == 1 { "" } else { "s" }), 0);
    // the envs split among a few probe processes, each loading Bit's runtime and the probe workspace once and asking
    // its envs in turn (BITX_ENV_PROBES: how many). Measured on a 520-component workspace, 8 envs: a process's first
    // env costs ~15s (Node and Bit booting, the probe workspace, Bit's env machinery), each next one ~1s; one process
    // took 27s, two 25s, one per env ~50s (eight boots competing for the CPU)
    let processes = std::env::var("BITX_ENV_PROBES").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or(PROBE_PROCESSES).min(jobs.len());
    let mut groups: Vec<Vec<Value>> = vec![Vec::new(); processes];
    for (i, job) in jobs.into_iter().enumerate() {
        groups[i % processes].push(job);
    }
    std::thread::scope(|s| {
        for (n, group) in groups.into_iter().enumerate() {
            let (node, script, bit, nm, dir, objects, ws_file) = (&node, &script, &bit, &nm, &dir, &objects, &ws_file);
            s.spawn(move || {
                let jobs_file = dir.join(format!("env-jobs-{}-{n}.json", std::process::id()));
                // the probe workspace's path: per workspace and the envs it asks (their cache keys), so Bit's capsules for
                // it are reused, and never another probe's
                let keys: Vec<&str> = group.iter().filter_map(|j| j["key"].as_str()).collect();
                let (probe, lock) = claim_probe_dir(&dir.join("env-probes"), &crate::hash::sha1_hex(format!("{}\n{}", nm.display(), keys.join("\n")).as_bytes())[..12]);
                probe_envs(node, script, bit, nm, objects.as_deref(), ws_file, &jobs_file, &probe, group);
                let _ = std::fs::remove_file(lock);
            });
        }
    });
    let _ = std::fs::remove_file(&ws_file);
    failures(&asked)
}

/// Probe processes asking a snap's envs (each a Bit runtime, asking its share of the envs in turn).
const PROBE_PROCESSES: usize = 2;

/// Set in the process running [`warm_up`]: its own probes don't wait for its lock.
static WARMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How long a snap waits for the install's warm-up to answer before asking the envs itself.
const WARM_UP_WAIT: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The lock a workspace's warm-up holds while it asks the envs (`~/.bitx/env-probes/warm-<workspace>.lock`).
fn warm_up_lock(root: &Path) -> std::path::PathBuf {
    let real = crate::platform::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    crate::platform::bitx_dir().join("env-probes").join(format!("warm-{}.lock", &crate::hash::sha1_hex(real.to_string_lossy().as_bytes())[..12]))
}

/// Waits (up to [`WARM_UP_WAIT`]) while the install's warm-up of this workspace runs. Whether it waited at all.
fn wait_for_warm_up(root: &Path) -> bool {
    if WARMING.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    let path = warm_up_lock(root);
    let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(&path) else { return false };
    match f.try_lock() {
        Ok(()) | Err(std::fs::TryLockError::Error(_)) => false,
        Err(std::fs::TryLockError::WouldBlock) => {
            let t = std::time::Instant::now();
            crate::progress::phase("waiting for the install's warm-up asking the envs for their build tasks", 0);
            let _ = crate::diag::lock::flock_with(&f, &path, "the envs' warm-up", Some(WARM_UP_WAIT), false, || {});
            crate::progress::log(&format!("env data: waited {:?} for the install's warm-up", t.elapsed()));
            true
        }
    }
}

/// The envs the workspace's components were last snapped with that aren't known yet (not cached, not stored on the
/// env's version): (env, whether it's a workspace component, a main file), as [`prewarm`] takes them. Read from
/// `.bitmap` and the scope only - a warm-up runs beside other commands.
pub fn envs_to_warm(root: &Path) -> Vec<(String, bool, String)> {
    let Ok(ws) = crate::workspace::Workspace::find(root) else { return Vec::new() };
    let Ok(bitmap) = ws.bitmap() else { return Vec::new() };
    let Ok(repo) = Repository::open(&ws.scope_path) else { return Vec::new() };
    let in_ws: std::collections::HashSet<String> = bitmap.entries.iter().map(|e| e.id().to_string()).collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for e in &bitmap.entries {
        let id = e.id();
        if e.version().is_empty() {
            continue;
        }
        let Some(model) = crate::models::ModelComponent::load(&repo, &id).ok().flatten() else { continue };
        let Some(v) = model.resolve(e.version()).and_then(|h| Version::load(&repo, &h).ok().flatten()) else { continue };
        let Some(env) = crate::models::env_of(&v.value) else { continue };
        let bare = env.split('@').next().unwrap_or(&env).to_string();
        let workspace = in_ws.contains(&bare);
        // (a workspace env: asked as installed, whatever version its components recorded)
        let env = if workspace { bare } else { env };
        if crate::deps::core_aspects::is_core_env(&env) || !seen.insert(env.clone()) || is_cached(root, &env, workspace) {
            continue;
        }
        out.push((env, workspace, e.main_file().to_string()));
    }
    out
}

/// The install's background step (`__warm-env-data`): asks the workspace's envs not known yet, so the first snap
/// finds their answers cached instead of asking them (~30s and more on a fresh machine). Holds the workspace's
/// warm-up lock meanwhile - a snap waits for it rather than asking the same envs again; another warm-up of the same
/// workspace already running is left to it. Best effort: what fails is logged, and asked again by the snap.
pub fn warm_up(root: &Path) -> Result<usize, String> {
    WARMING.store(true, std::sync::atomic::Ordering::SeqCst);
    let path = warm_up_lock(root);
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(root));
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if f.try_lock().is_err() {
        return Err("another warm-up of this workspace is running".into());
    }
    crate::diag::lock::write_pid(&f);
    let envs = envs_to_warm(root);
    if envs.is_empty() {
        return Ok(0);
    }
    let t = std::time::Instant::now();
    let failures = prewarm(root, &envs);
    crate::progress::log(&format!("env data: warm-up asked {} env(s) in {:?}; {} failed{}", envs.len(), t.elapsed(), failures.len(), failures.iter().map(|(e, why)| format!("\n  {e}: {why}")).collect::<String>()));
    Ok(envs.len() - failures.len())
}

/// A probe workspace directory under `base` that only this probe uses: `<name>`, held by a lock file created
/// exclusively next to it (`<name>.lock`, removed by the caller after the probe), else - another bitx process probes
/// the same env of the same workspace now - `<name>-<pid>-<random>`. A lock or directory left by a probe that
/// died (over a day old) is cleared first. Returns (dir, lock).
fn claim_probe_dir(base: &Path, name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let _ = std::fs::create_dir_all(base);
    let old = |p: &Path| std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > std::time::Duration::from_secs(24 * 60 * 60));
    // (stale ones: a crashed probe's; remove_dir_all unlinks the links inside, never what they point at)
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| {
        for e in std::fs::read_dir(base).into_iter().flatten().flatten() {
            if old(&e.path()) {
                let _ = if e.path().is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
            }
        }
    });
    let lock = base.join(format!("{name}.lock"));
    let claim = |lock: &Path| std::fs::OpenOptions::new().write(true).create_new(true).open(lock).map(|mut f| {
        use std::io::Write;
        let _ = write!(f, "{}", std::process::id());
    });
    if claim(&lock).is_ok() || (old(&lock) && std::fs::remove_file(&lock).is_ok() && claim(&lock).is_ok()) {
        return (base.join(name), lock);
    }
    let own = format!("{name}-{}-{}", std::process::id(), &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let lock = base.join(format!("{own}.lock"));
    let _ = claim(&lock);
    (base.join(own), lock)
}

/// Asks `jobs`' envs in one process, caching each answer as it arrives. An env that crashes the process (or
/// answers with an error) is recorded as failed for this process only ([`FAILED`]: the snap reports it, a later
/// command asks again), and the envs after it are asked again.
#[allow(clippy::too_many_arguments)]
fn probe_envs(node: &Path, script: &Path, bit: &Path, nm: &Path, objects: Option<&Path>, ws_file: &Path, jobs_file: &Path, probe_dir: &Path, mut jobs: Vec<Value>) {
    let fail = |key: &str, why: String| {
        FAILED.lock().unwrap().get_or_insert_with(Default::default).insert(key.to_string(), why);
    };
    let root = nm.parent().unwrap_or(nm);
    // the answers come in a file the probe appends to: what it answered survives however it ends (stdout is what
    // Bit's and the envs' own code write to, and a pipe's tail can be lost on an early exit)
    let answers_file = jobs_file.with_extension("answers.jsonl");
    while !jobs.is_empty() {
        if std::fs::write(jobs_file, Value::Array(jobs.clone()).to_string()).is_err() {
            return;
        }
        let _ = std::fs::remove_file(&answers_file);
        let t = std::time::Instant::now();
        let mut cmd = crate::env_host::node_command(node);
        crate::node_env::engine_process(&mut cmd);
        cmd.arg(script).arg(bit).arg(nm).arg(jobs_file).arg(probe_dir).arg(objects.unwrap_or(Path::new(""))).arg(ws_file).arg(&answers_file);
        if probes_offline(root) {
            cmd.env("BITX_PROBE_OFFLINE", "1");
        }
        let out = run_probe(&mut cmd, &answers_file, probe_idle_timeout(root));
        let _ = std::fs::remove_file(jobs_file);
        crate::progress::log(&format!("env data: {} envs asked in {:?}", jobs.len(), t.elapsed()));
        let out = match out {
            Ok(ProbeEnd::Exited(out)) => out,
            // stopped (bitx's watchdog, or killed from outside): not started again for the envs it hadn't answered -
            // what stopped it (Bit's runtime waiting on a remote it can't reach, offline) would stop the next one too.
            // They're unavailable (`is_unavailable`): a snap goes on only where the parents recorded exactly that env
            Ok(ProbeEnd::Stopped { out, why }) => {
                let answers = std::fs::read_to_string(&answers_file).unwrap_or_default();
                let _ = std::fs::remove_file(&answers_file);
                let answered = record_answers(root, &answers, &out.stdout, &fail);
                log_probe_end(&cmd, &out);
                crate::progress::log(&format!("env data: the probe stopped ({why}): {} envs left unasked", jobs.iter().filter(|j| !answered.contains(j["key"].as_str().unwrap_or_default())).count()));
                for j in jobs.drain(..) {
                    if let Some(key) = j["key"].as_str().filter(|k| !answered.contains(*k)) {
                        mark_stopped(key, why.clone());
                    }
                    // (and the env as the single-env probe knows it)
                    if let Some(env) = j["env"].as_str().filter(|_| j.get("package").is_none() && !answered.contains(j["key"].as_str().unwrap_or_default())) {
                        STOPPED.lock().unwrap().get_or_insert_with(Default::default).insert(env.to_string());
                    }
                }
                return;
            }
            Err(e) => {
                crate::progress::log(&format!("env data: the probe didn't start ({e}): {}", command_line(&cmd)));
                for j in jobs.drain(..) {
                    if let Some(key) = j["key"].as_str() {
                        fail(key, format!("the probe didn't start: {e}"));
                    }
                }
                return;
            }
        };
        let answers = std::fs::read_to_string(&answers_file).unwrap_or_default();
        let _ = std::fs::remove_file(&answers_file);
        let answered = record_answers(root, &answers, &out.stdout, &fail);
        let errors = jobs.iter().filter_map(|j| j["key"].as_str()).any(|k| answered.contains(k) && failed(k).is_some());
        jobs.retain(|j| !answered.contains(j["key"].as_str().unwrap_or_default()));
        // what the next run needs when an env isn't answered: how the probe was started and how it ended
        if errors || !jobs.is_empty() || !out.status.success() {
            log_probe_end(&cmd, &out);
        }
        if let Some(crashed) = (!jobs.is_empty()).then(|| jobs.remove(0)) {
            let why = String::from_utf8_lossy(&out.stderr).lines().rev().find(|l| !l.trim().is_empty() && !l.trim_start().starts_with("at ")).unwrap_or("no answer").to_string();
            crate::progress::log(&format!("env data: {} stopped the probe: {why}", crashed["env"]));
            if let Some(key) = crashed["key"].as_str() {
                fail(key, why);
            }
        }
    }
}

/// The probe's answers (its answers file's lines, then its stdout's), each cached or recorded as failed. The keys
/// answered.
fn record_answers(root: &Path, answers: &str, stdout: &[u8], fail: &dyn Fn(&str, String)) -> std::collections::HashSet<String> {
    let mut answered = std::collections::HashSet::new();
    for line in answers.lines().chain(String::from_utf8_lossy(stdout).lines()) {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
        let Some(key) = v["key"].as_str() else { continue };
        if !answered.insert(key.to_string()) {
            continue;
        }
        crate::progress::log(&format!("env data: {key} answered at {} ms (probe ms: {}){}", v["ms"], v["t"], v["data"].get("error").map(|e| format!(" (error: {e})")).unwrap_or_default()));
        match v["data"]["error"].as_str() {
            Some(why) => fail(key, why.to_string()),
            None => {
                let _ = std::fs::write(env_cache(key), to_cache(root, &v["data"]));
            }
        }
    }
    answered
}

/// Whether the registries Bit installs from can't be reached now (asked once per command, only when an env is
/// probed): the probes then refuse to install a scope capsule (deps_cache_guard.js refuseScopeCapsulesOffline) - its
/// install would never end - and an env that would need one fails, as unavailable ([`is_unavailable`]): a snap
/// refuses unless its components' parents recorded exactly that env.
fn probes_offline(root: &Path) -> bool {
    static OFFLINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFFLINE.get_or_init(|| match crate::ui::runtime::registry_unreachable(root) {
        Some(why) => {
            crate::progress::log(&format!("env data: offline ({why}): scope capsules that aren't installed yet aren't installed"));
            true
        }
        None => false,
    })
}

/// In an env's failure (its probe's error): it would have had to install a scope capsule offline
/// (deps_cache_guard.js's refusal says so).
pub const OFFLINE_REFUSAL: &str = "would be loaded from a scope capsule not installed yet";

/// In an env's failure: its probe was stopped (the watchdog, or a SIGTERM/SIGKILL from outside).
pub const PROBE_STOPPED: &str = "the probe was stopped";

/// Whether an env's failure (as [`prewarm`] returns it) means it couldn't be asked at all here and now - offline, or
/// its probe stopped - rather than an answer from the env (an error it threw, a crash): what it records is unknown, so
/// a snap only goes on when the components' parents recorded exactly that env.
pub fn is_unavailable(why: &str) -> bool {
    why.contains(OFFLINE_REFUSAL) || why.contains(PROBE_STOPPED)
}

/// How a probe process ended.
enum ProbeEnd {
    /// it exited on its own - an env's crash included (SIGSEGV, SIGABRT on running out of memory): the envs it hadn't
    /// answered are asked again in a new process
    Exited(std::process::Output),
    /// it was stopped: by the watchdog (idle for too long), or by SIGTERM/SIGKILL from outside bitx
    Stopped { out: std::process::Output, why: String },
}

/// How long a probe may go idle - no answer, nothing on stderr, no CPU used - before it's stopped:
/// `BITX_ENV_PROBE_TIMEOUT` - minutes, or with a unit (`90s`, `3m`); `0` waits forever - else 15 minutes, or 3
/// offline (Bit's runtime installing an env's capsule without a network waits for ever without a word, at 0% CPU).
/// Where the probe's CPU can't be read (Windows, no `ps`), idle can't be told from busy: 30 minutes, 10 offline.
fn probe_idle_timeout(root: &Path) -> Option<std::time::Duration> {
    let min = |m: u64| std::time::Duration::from_secs(m * 60);
    let default = match (probes_offline(root), cpu_liveness()) {
        (true, true) => min(3),
        (true, false) => min(10),
        (false, true) => min(15),
        (false, false) => min(30),
    };
    parse_timeout(std::env::var("BITX_ENV_PROBE_TIMEOUT").ok().as_deref(), default)
}

/// A timeout setting: minutes, or with a unit (`90s`, `10m`); `0` (or less), or more than a `Duration` holds, is
/// none; unset or unreadable: `default`.
pub(crate) fn parse_timeout(v: Option<&str>, default: std::time::Duration) -> Option<std::time::Duration> {
    let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) else { return Some(default) };
    let (num, unit) = match v.strip_suffix('s') {
        Some(n) => (n, 1.0),
        None => (v.strip_suffix('m').unwrap_or(v), 60.0),
    };
    match num.trim().parse::<f64>() {
        Ok(n) if n <= 0.0 => None,
        Ok(n) if n.is_finite() => std::time::Duration::try_from_secs_f64(n * unit).ok(),
        _ => Some(default),
    }
}

/// CPU time the watchdog counts as progress: any (a probe booting Bit on a busy machine can go minutes without a word
/// at a sliver of a core; one waiting on the network uses none)
pub(crate) const CPU_PROGRESS_MS: u64 = 50;

/// Runs a probe with a watchdog: its output collected (as `Command::output`), and the probe stopped - with every
/// process it started (its process group; on Windows its process tree), so a child holding its pipes can't keep bitx
/// waiting - once it has answered nothing (its answers file unchanged), printed nothing on stderr and used no CPU for
/// `idle`. A probe ended by SIGTERM or SIGKILL from outside is [`ProbeEnd::Stopped`] too; one that crashed (any other
/// signal) has exited. While it runs, a Ctrl-C to bitx stops its whole group ([`crate::children::register_group`]).
fn run_probe(cmd: &mut std::process::Command, answers: &Path, idle: Option<std::time::Duration>) -> std::io::Result<ProbeEnd> {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicU64, Ordering};
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = crate::diag::proc::spawn(cmd)?;
    let tracked = crate::diag::proc::track(cmd, child.id());
    // (its own process group, out of the terminal's: bitx's signal handlers stop the group)
    crate::children::register_group(child.id());
    let started = std::time::Instant::now();
    // ms since `started` of the probe's last word on stderr
    let last_stderr = std::sync::Arc::new(AtomicU64::new(0));
    let mut stdout = child.stdout.take();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(o) = stdout.as_mut() {
            let _ = o.read_to_end(&mut buf);
        }
        buf
    });
    let mut stderr = child.stderr.take();
    let seen = last_stderr.clone();
    let err_thread = std::thread::spawn(move || {
        let mut all = Vec::new();
        let mut chunk = [0u8; 8192];
        while let Some(Ok(n)) = stderr.as_mut().map(|e| e.read(&mut chunk)) {
            if n == 0 {
                break;
            }
            seen.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
            all.extend_from_slice(&chunk[..n]);
            // (the tail is what's logged)
            if all.len() > 1 << 20 {
                all.drain(..all.len() - (1 << 19));
            }
        }
        all
    });
    let answers_len = || std::fs::metadata(answers).map(|m| m.len()).unwrap_or(0);
    let (mut last_len, mut last_answer) = (answers_len(), std::time::Instant::now());
    let (mut last_cpu, mut cpu_checked) = (group_cpu_ms(child.id()), std::time::Instant::now());
    let cpu_every = idle.map_or(std::time::Duration::from_secs(5), |i| (i / 3).min(std::time::Duration::from_secs(5)));
    let mut stopped: Option<String> = None;
    let status = loop {
        // the leader exited: its group's stragglers (a child holding the pipes) stopped while it's a zombie - not
        // reaped yet, its pid (and so the group's id) can't be another process's - then reaped
        #[cfg(unix)]
        if leader_exited(child.id()) {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            break child.wait()?;
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let len = answers_len();
        if len != last_len {
            (last_len, last_answer) = (len, std::time::Instant::now());
        }
        if cpu_checked.elapsed() >= cpu_every {
            cpu_checked = std::time::Instant::now();
            let cpu = group_cpu_ms(child.id());
            if cpu.is_some_and(|c| last_cpu.is_some_and(|l: u64| c >= l + CPU_PROGRESS_MS)) {
                last_answer = std::time::Instant::now();
            }
            last_cpu = cpu.or(last_cpu);
        }
        let quiet = last_answer.elapsed().min(started.elapsed().saturating_sub(std::time::Duration::from_millis(last_stderr.load(Ordering::Relaxed))));
        if let Some(idle) = idle.filter(|i| quiet >= *i) {
            stopped = Some(format!("{PROBE_STOPPED}: Bit's runtime sat idle for {}s, answering nothing - waiting on a remote it can't reach? BITX_ENV_PROBE_TIMEOUT sets the wait", idle.as_secs()));
            kill_probe(&mut child);
            break child.wait()?;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    crate::children::unregister_group(child.id());
    let out = std::process::Output { status, stdout: out_thread.join().unwrap_or_default(), stderr: err_thread.join().unwrap_or_default() };
    if stopped.is_some() {
        tracked.stopped();
    } else {
        tracked.finish_output(&out.status, &out.stderr);
    }
    // stopped from outside: SIGTERM or SIGKILL (a user, a CI step's timeout - and Linux's OOM killer). Any other signal
    // is a crash (SIGSEGV, SIGABRT): the envs it hadn't answered are asked again
    #[cfg(unix)]
    if stopped.is_none() {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = out.status.signal().filter(|s| *s == libc::SIGTERM || *s == libc::SIGKILL) {
            stopped = Some(format!("{PROBE_STOPPED} by signal {sig}"));
        }
    }
    Ok(match stopped {
        Some(why) => ProbeEnd::Stopped { out, why },
        None => ProbeEnd::Exited(out),
    })
}

/// Whether the child `pid` has exited, without reaping it (`waitid` with `WNOWAIT`): it stays a zombie, its pid
/// reserved, until `wait` reaps it.
#[cfg(unix)]
fn leader_exited(pid: u32) -> bool {
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) != 0 {
            return false;
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let exited = info.si_pid() != 0;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let exited = info.si_pid != 0;
        exited
    }
}

/// Whether the probes' CPU can be read here ([`group_cpu_ms`]): not on Windows, nor on a Unix with neither /proc nor
/// `ps`.
pub(crate) fn cpu_liveness() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| cfg!(unix) && ((cfg!(target_os = "linux") && Path::new("/proc/self/stat").exists()) || ps_group_cpu_ms(0).is_some()))
}

/// The CPU time (ms) the processes of process group `pgid` have used: from /proc on Linux, else as `ps` reports it.
/// None: not known (Windows, or neither source).
fn group_cpu_ms(pgid: u32) -> Option<u64> {
    if !cfg!(unix) {
        return None;
    }
    proc_group_cpu_ms(pgid).or_else(|| ps_group_cpu_ms(pgid))
}

/// [`group_cpu_ms`] from /proc/<pid>/stat (Linux: no `ps` needed, nothing forked). None: no /proc, or no process of
/// the group in it.
fn proc_group_cpu_ms(pgid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let ticks = if ticks > 0 { ticks as u64 } else { 100 };
        let mut total = 0u64;
        let mut found = false;
        for e in std::fs::read_dir("/proc").ok()?.flatten() {
            let name = e.file_name();
            if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { continue };
            if let Some((group, cpu_ticks)) = parse_proc_stat(&stat) {
                if group == pgid {
                    total += cpu_ticks * 1000 / ticks;
                    found = true;
                }
            }
        }
        found.then_some(total)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pgid;
        None
    }
}

/// A /proc/<pid>/stat line's process group and CPU ticks (utime + stime): the fields after the command's `)`, which
/// may itself hold spaces and parentheses.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_proc_stat(stat: &str) -> Option<(u32, u64)> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // state ppid pgrp session tty_nr tpgid flags minflt cminflt majflt cmajflt utime stime
    let group = f.get(2)?.parse().ok()?;
    let cpu = f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?;
    Some((group, cpu))
}

/// [`group_cpu_ms`] as `ps` reports it (`pgid` 0: whether `ps` answers at all).
fn ps_group_cpu_ms(pgid: u32) -> Option<u64> {
    let out = std::process::Command::new("ps").args(["-A", "-o", "pgid=,time="]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    if pgid == 0 {
        return Some(0);
    }
    let mut total = 0u64;
    let mut found = false;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = line.split_whitespace();
        let (Some(g), Some(t)) = (parts.next(), parts.next()) else { continue };
        if g.parse::<u32>().ok() != Some(pgid) {
            continue;
        }
        if let Some(ms) = parse_cpu_time(t) {
            total += ms;
            found = true;
        }
    }
    found.then_some(total)
}

/// The CPU time (ms) of process `pid` and each of its descendants, by pid: from /proc on Linux, else as `ps` reports
/// it. None: not known (Windows, or neither source, or `pid` isn't running).
pub(crate) fn tree_cpu_ms(pid: u32) -> Option<std::collections::HashMap<u32, u64>> {
    if !cfg!(unix) {
        return None;
    }
    proc_table().or_else(ps_table).and_then(|table| tree_of(pid, &table))
}

/// `pid` and its descendants' CPU, from a process table of (pid, ppid, CPU ms).
fn tree_of(pid: u32, table: &[(u32, u32, u64)]) -> Option<std::collections::HashMap<u32, u64>> {
    let mut tree: std::collections::HashMap<u32, u64> = table.iter().filter(|(p, ..)| *p == pid).map(|(p, _, c)| (*p, *c)).collect();
    if tree.is_empty() {
        return None;
    }
    // (parents may be listed after their children: grown until nothing joins)
    loop {
        let before = tree.len();
        for (p, parent, cpu) in table {
            if !tree.contains_key(p) && tree.contains_key(parent) {
                tree.insert(*p, *cpu);
            }
        }
        if tree.len() == before {
            return Some(tree);
        }
    }
}

/// Every process's (pid, ppid, CPU ms) from /proc (Linux). None elsewhere.
fn proc_table() -> Option<Vec<(u32, u32, u64)>> {
    #[cfg(target_os = "linux")]
    {
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let ticks = if ticks > 0 { ticks as u64 } else { 100 };
        let mut table = Vec::new();
        for e in std::fs::read_dir("/proc").ok()?.flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
            let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { continue };
            let Some((_, cpu)) = parse_proc_stat(&stat) else { continue };
            // (the field after the state: parse_proc_stat has checked there is one)
            let Some(ppid) = stat[stat.rfind(')').unwrap_or(0) + 1..].split_whitespace().nth(1).and_then(|p| p.parse().ok()) else { continue };
            table.push((pid, ppid, cpu * 1000 / ticks));
        }
        (!table.is_empty()).then_some(table)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Every process's (pid, ppid, CPU ms) as `ps` reports it.
fn ps_table() -> Option<Vec<(u32, u32, u64)>> {
    let out = std::process::Command::new("ps").args(["-A", "-o", "pid=,ppid=,time="]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(parse_ps_table(&String::from_utf8_lossy(&out.stdout)))
}

fn parse_ps_table(out: &str) -> Vec<(u32, u32, u64)> {
    out.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parse_cpu_time(parts.next()?)?))
        })
        .collect()
}

/// `ps`'s cumulative CPU time - `[[dd-]hh:]mm:ss[.ss]` (Linux: `hh:mm:ss`, macOS: `mm:ss.ss`) - in ms.
fn parse_cpu_time(t: &str) -> Option<u64> {
    let (days, rest) = match t.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, t),
    };
    let mut secs = 0f64;
    for (i, part) in rest.rsplit(':').enumerate() {
        let v: f64 = part.parse().ok()?;
        secs += v * [1.0, 60.0, 3600.0].get(i)?;
    }
    Some(days * 86_400_000 + (secs * 1000.0).round() as u64)
}

/// The probe and every process it started stopped: its process group on Unix, its process tree on Windows
/// (`taskkill /T`: a grandchild holding the pipes would keep the wait going).
fn kill_probe(child: &mut std::process::Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill").args(["/T", "/F", "/PID", &child.id().to_string()]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    }
    let _ = child.kill();
}

/// A command as it was started, for the log: its program and arguments, each quoted.
fn command_line(cmd: &std::process::Command) -> String {
    std::iter::once(cmd.get_program()).chain(cmd.get_args()).map(|a| format!("{:?}", a.to_string_lossy())).collect::<Vec<_>>().join(" ")
}

/// The log's record of a probe that left an env unanswered or answered with an error: the command line, the exit
/// status and the end of its stderr.
fn log_probe_end(cmd: &std::process::Command, out: &std::process::Output) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = stderr.lines().collect();
    let tail = lines[lines.len().saturating_sub(40)..].join("\n");
    let mut from = tail.len().saturating_sub(4000);
    while !tail.is_char_boundary(from) {
        from += 1;
    }
    let tail = if from > 0 { format!("…{}", &tail[from..]) } else { tail };
    crate::progress::log(&format!("env data: probe {} exited with {}; stdout {} bytes; stderr:\n{tail}", command_line(cmd), out.status, out.stdout.len()));
}

/// Whether what `env` records on a snap is known without asking it: a core env (built-in values), an env whose
/// answer is cached, or one that can't be asked anyway (a workspace env not installed: no cache key; one whose probe
/// failed in this process).
pub fn is_cached(root: &Path, env: &str, workspace: bool) -> bool {
    if crate::deps::core_aspects::is_core_env(env) || core_defaults(env.split('@').next().unwrap_or(env)).is_some() {
        return true;
    }
    env_key(root, env, workspace).is_none_or(|key| failed(&key).is_some() || cached(root, &key).is_some())
}

/// The build tasks the env plans for a snap (its build pipeline, then Bit's), from the warmed env cache.
pub fn planned_tasks(root: &Path, env: &str, workspace: bool) -> Option<Value> {
    if let Some(core) = core_defaults(env.split('@').next().unwrap_or(env)) {
        return core.into_iter().find(|(n, _)| *n == BUILDER_ASPECT).map(|(_, d)| d["plannedTasks"].clone());
    }
    let data = cached(root, &env_key(root, env, workspace)?)?;
    Some(data["plannedTasks"].clone()).filter(|t| t.as_array().is_some_and(|a| !a.is_empty()))
}

/// The env's package.json changes (`packageJsonModification`) as the env is now: Bit's core envs' values, or
/// the warmed env cache.
pub fn env_pkg_modification(root: &Path, env: &str, workspace: bool) -> Option<Value> {
    if let Some(core) = core_defaults(env.split('@').next().unwrap_or(env)) {
        return core.into_iter().find(|(n, _)| *n == PKG_ASPECT).map(|(_, d)| d["packageJsonModification"].clone());
    }
    let data = cached(root, &env_key(root, env, workspace)?)?;
    data["aspects"][PKG_ASPECT].get("packageJsonModification").filter(|m| m.is_object()).cloned()
}

/// What an env component records about itself (`self`: its descriptor and services, envs'
/// getEnvSelfDescriptor), from the warmed env cache.
/// The env's descriptor as a snap records it in the envs aspect's data (legacy getEnvDescriptorFromEnvDef: the type
/// the env's `__getDescriptor` gives, its id without a version, name, icon): Bit's core envs' values or the env's cached
/// answer. Only the descriptor's fields - an env component's own `self` is [`env_self`].
pub fn env_descriptor(root: &Path, env: &str, workspace: bool) -> Option<Value> {
    let bare = env.split('@').next().unwrap_or(env);
    let data = match core_defaults(bare) {
        Some(core) => core.into_iter().find(|(n, _)| *n == ENVS_ASPECT).map(|(_, d)| d)?,
        None => match env_key(root, env, workspace).and_then(|k| cached(root, &k)) {
            Some(c) => c["aspects"][ENVS_ASPECT].clone(),
            // not cached (no Bit runtime to ask it through): the env loaded natively
            None => descriptor_of(env_host_answer_any(root, env)?.get("descriptor")?.as_object()?, env),
        },
    };
    let mut out = Map::new();
    for k in ["type", "id", "name", "icon", "description"] {
        if let Some(v) = data.get(k).filter(|v| !v.is_null()) {
            out.insert(k.into(), v.clone());
        }
    }
    (out.contains_key("type") && out.contains_key("id")).then_some(Value::Object(out))
}

/// The preview settings a component on `env` records (legacy's calcPreviewData), from the warmed env cache.
pub fn env_preview(root: &Path, env: &str, workspace: bool) -> Option<Value> {
    if crate::deps::core_aspects::is_core_env(env.split('@').next().unwrap_or(env)) {
        return None;
    }
    let data = cached(root, &env_key(root, env, workspace)?)?;
    data["aspects"][PREVIEW_ASPECT].is_object().then(|| preview_settings(&data["aspects"][PREVIEW_ASPECT]))
}

pub fn env_self(root: &Path, env: &str, workspace: bool) -> Option<Value> {
    let data = cached(root, &env_key(root, env, workspace)?)?;
    data.get("self").filter(|s| s.is_object()).cloned()
}

/// The env's package.json changes (`packageJsonModification`) for a component on `env` that has no
/// stored version yet: Bit's core envs' values or the env itself (cached).
pub fn pkg_modification(root: &Path, env: &str, main_file: &str) -> Option<Value> {
    let bare = env.split('@').next().unwrap_or(env);
    let data = readme_defaults(bare, main_file).or_else(|| core_defaults(bare)).or_else(|| from_runtime(root, env, main_file, None));
    data.and_then(|d| d.into_iter().find(|(n, _)| *n == PKG_ASPECT).map(|(_, d)| d["packageJsonModification"].clone()))
        .or_else(|| env_package_json(root, env, false, main_file))
}

/// Asks the env (env_data.js in the installed runtime, see [`bit_package`]) what it records on a snap. `None`
/// for core envs, unversioned envs outside the workspace, no runtime to ask through, or a probe that failed (tried
/// once per command; a failure isn't cached, so a later command asks again).
fn from_runtime(root: &Path, env: &str, main_file: &str, workspace_ids: Option<&std::collections::HashMap<ComponentId, (String, String)>>) -> Option<Vec<(&'static str, Value)>> {
    // a workspace env (a new one has no version yet) is asked as the workspace installed it: the batch probe, keyed by
    // its build, loads it from its link - the single-env probe below loads an env by id@version, which a new env
    // doesn't have and a local snap's isn't loadable at (Bit falls back to its default env there)
    let bare = env.split('@').next().unwrap_or(env);
    let workspace = workspace_ids.is_some_and(|ids| ids.contains_key(&ComponentId::parse_scoped(bare).0));
    if crate::deps::core_aspects::is_core_env(env) || (!workspace && !env.contains('@')) {
        return None;
    }
    if workspace {
        let key = env_key(root, env, true)?;
        // one probe at a time: the snap builds its new components in parallel, and every component on a new env would
        // otherwise start its own Bit runtime for the same env; the ones waiting find its answer cached
        static ASKING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = ASKING.lock().unwrap_or_else(|e| e.into_inner());
        if cached(root, &key).is_none() && failed(&key).is_none() {
            let _ = prewarm(root, &[(env.to_string(), true, main_file.to_string())]);
        }
        let data = cached(root, &key).filter(|d| d["aspects"].is_object())?;
        return Some(runtime_aspects(&data));
    }
    // v2: with preview settings
    let cache = crate::platform::bitx_dir().join("env-data").join(format!("{}.v2.json", env.replace(['/', '@'], "_")));
    // the batch probe's answer for the env (prewarm, the snap's first step) when it has one: it loads the env as the
    // workspace does, where the single-env probe below can fail to (the env then looks unloadable, and its data falls
    // back to Bit's default env's although Bit loads it)
    let batch = env_key(root, env, false).and_then(|key| cached(root, &key)).filter(|d| d["aspects"].is_object());
    let data: Value = match batch.or_else(|| std::fs::read(&cache).ok().and_then(|b| serde_json::from_slice(&b).ok())) {
        Some(d) => d,
        None => {
            // (an env whose probe was stopped in this process - no answer for the watchdog's wait, offline - isn't
            // asked again: it would stop this one the same way)
            if !first_time(&format!("probe\n{}\n{env}", root.display())) || stopped(env) {
                return None;
            }
            let nm = root.join("node_modules");
            let bit = bit_package(root, env, workspace_ids)?;
            let script = crate::platform::bitx_dir().join("env-data.cjs");
            std::fs::create_dir_all(script.parent()?).ok()?;
            std::fs::write(&script, concat!(include_str!("env_data.js"), include_str!("deps_cache_guard.js"))).ok()?;
            crate::progress::phase(format!("asking {env} what it records on a snap (once per env version)"), 0);
            let mut cmd = crate::env_host::node_command(crate::env_host::node_binary()?);
            crate::node_env::engine_process(&mut cmd);
            cmd.arg(&script).arg(&bit).arg(&nm).arg(env).arg(main_file.rsplit('/').next().unwrap_or(main_file));
            if let Some(objects) = scope_objects(root) {
                cmd.arg(objects);
            }
            if probes_offline(root) {
                cmd.env("BITX_PROBE_OFFLINE", "1");
            }
            // (it answers on stdout only: the watchdog hears from it on stderr)
            let out = match run_probe(&mut cmd, Path::new(""), probe_idle_timeout(root)) {
                Ok(ProbeEnd::Exited(out)) => out,
                Ok(ProbeEnd::Stopped { out, why }) => {
                    crate::progress::log(&format!("env data: asking {env}: the probe stopped ({why})"));
                    log_probe_end(&cmd, &out);
                    mark_stopped(env, why);
                    return None;
                }
                Err(e) => {
                    crate::progress::log(&format!("env data: asking {env}: the probe didn't start ({e}): {}", command_line(&cmd)));
                    return None;
                }
            };
            let Some(d) = out.status.success().then(|| serde_json::from_slice::<Value>(&out.stdout).ok()).flatten() else {
                let why = String::from_utf8_lossy(&out.stderr).lines().find(|l| !l.trim().is_empty()).unwrap_or("no answer").to_string();
                crate::progress::log(&format!("env data: asking {env} failed: {why}"));
                log_probe_end(&cmd, &out);
                return None;
            };
            std::fs::create_dir_all(cache.parent()?).ok()?;
            let _ = std::fs::write(&cache, &out.stdout);
            d
        }
    };
    Some(runtime_aspects(&data))
}

/// The env aspects in an answer of Bit's runtime (the batch or the single-env probe), in legacy's order.
fn runtime_aspects(data: &Value) -> Vec<(&'static str, Value)> {
    let a = &data["aspects"];
    let mut out = Vec::new();
    if a[ENVS_ASPECT].is_object() {
        out.push((ENVS_ASPECT, a[ENVS_ASPECT].clone()));
    }
    if a[DEV_FILES_ASPECT]["devPatterns"].is_object() {
        out.push((DEV_FILES_ASPECT, json!({ "devPatterns": a[DEV_FILES_ASPECT]["devPatterns"] })));
    }
    if a[SCHEMA_ASPECT].is_object() {
        out.push((SCHEMA_ASPECT, a[SCHEMA_ASPECT].clone()));
    }
    if let Some(m) = a[PKG_ASPECT].get("packageJsonModification") {
        out.push((PKG_ASPECT, json!({ "packageJsonModification": m })));
    }
    if a[PREVIEW_ASPECT].is_object() {
        out.push((PREVIEW_ASPECT, preview_settings(&a[PREVIEW_ASPECT])));
    }
    out.push((COMPOSITIONS_ASPECT, json!({})));
    out.push((DOCS_ASPECT, json!({})));
    if data["plannedTasks"].as_array().is_some_and(|t| !t.is_empty()) {
        out.push((BUILDER_ASPECT, json!({ "plannedTasks": data["plannedTasks"] })));
    }
    out
}

type EnvData = Vec<(&'static str, Value)>;

/// Per env: the first two workspace components on its same version and the first two on another, in id
/// order, with their env data. Snapping a batch asks this for every new component: computed once.
type Siblings = (Vec<(ComponentId, EnvData)>, Vec<(ComponentId, EnvData)>);
static SIBLINGS: std::sync::Mutex<Option<std::collections::HashMap<(std::path::PathBuf, String, usize), std::sync::Arc<Siblings>>>> = std::sync::Mutex::new(None);

/// The env data of other workspace components on the env: (one on the same env version, one on another).
fn from_sibling(
    repo: &Repository,
    components: &std::collections::HashMap<ComponentId, (String, String)>,
    own: &ComponentId,
    env: &str,
    bare: &str,
) -> (Option<EnvData>, Option<EnvData>) {
    let key = (repo.path.clone(), env.to_string(), components.len());
    let cached = SIBLINGS.lock().unwrap().get_or_insert_with(Default::default).get(&key).cloned();
    let siblings = match cached {
        Some(s) => s,
        None => {
            let s = std::sync::Arc::new(siblings(repo, components, env, bare));
            SIBLINGS.lock().unwrap().get_or_insert_with(Default::default).insert(key, s.clone());
            s
        }
    };
    let pick = |list: &[(ComponentId, EnvData)]| list.iter().find(|(id, _)| id != own).map(|(_, d)| d.clone());
    match pick(&siblings.0) {
        Some(same) => (Some(same), None),
        None => (None, pick(&siblings.1)),
    }
}

fn siblings(repo: &Repository, components: &std::collections::HashMap<ComponentId, (String, String)>, env: &str, bare: &str) -> Siblings {
    let (mut same, mut other) = (Vec::new(), Vec::new());
    let mut ids: Vec<&ComponentId> = components.keys().collect();
    ids.sort();
    for id in ids {
        if same.len() >= 2 && other.len() >= 2 {
            break;
        }
        let (version, _) = &components[id];
        if version.is_empty() {
            continue;
        }
        let Ok(Some(model)) = crate::models::ModelComponent::load(repo, id) else { continue };
        let Some(hash) = model.resolve(version) else { continue };
        let Ok(Some(v)) = Version::load(repo, &hash) else { continue };
        // a version an older Bit made (schema "1.0.0") records what that Bit did, not what the env records now
        if v.value["schema"].as_str().is_some_and(|s| s != crate::models::CURRENT_VERSION_SCHEMA) {
            continue;
        }
        let exts = v.value["extensions"].as_array().cloned().unwrap_or_default();
        let Some(envs) = exts.iter().find(|e| ext_id(e).as_deref() == Some(ENVS_ASPECT)) else { continue };
        // env components carry their own env data (`self`), not their users'
        if envs["data"]["id"] != bare || envs["data"].get("self").is_some() {
            continue;
        }
        let same_version = !env.contains('@') || exts.iter().any(|e| e["extensionId"].is_object() && v_id(e).as_deref() == Some(env));
        let list = if same_version { &mut same } else { &mut other };
        if list.len() < 2 {
            list.push(((*id).clone(), extract(&v)));
        }
    }
    (same, other)
}

fn v_id(e: &Value) -> Option<String> {
    let id = &e["extensionId"];
    Some(format!("{}/{}@{}", id["scope"].as_str()?, id["name"].as_str()?, id["version"].as_str()?))
}

fn extract(v: &Version) -> Vec<(&'static str, Value)> {
    let exts = v.value["extensions"].as_array().cloned().unwrap_or_default();
    let data = |name: &str| exts.iter().find(|e| ext_id(e).as_deref() == Some(name)).map(|e| e["data"].clone());
    let mut out = Vec::new();
    if let Some(Value::Object(mut d)) = data(ENVS_ASPECT) {
        for k in ["self", "resolvedEnvJsonc", "services"] {
            d.shift_remove(k);
        }
        out.push((ENVS_ASPECT, Value::Object(d)));
    }
    if let Some(d) = data(DEV_FILES_ASPECT) {
        out.push((DEV_FILES_ASPECT, json!({ "devPatterns": d["devPatterns"] })));
    }
    if let Some(d) = data(SCHEMA_ASPECT) {
        out.push((SCHEMA_ASPECT, d));
    }
    // the env's part only: the sibling's own `packageJson` config is in what it recorded, not the new component's
    if let Some(m) = recorded_env_package_json(&v.value) {
        out.push((PKG_ASPECT, json!({ "packageJsonModification": m })));
    }
    if let Some(d) = data(PREVIEW_ASPECT) {
        out.push((PREVIEW_ASPECT, preview_settings(&d)));
    }
    out.push((COMPOSITIONS_ASPECT, json!({})));
    out.push((DOCS_ASPECT, json!({})));
    if let Some(d) = data(BUILDER_ASPECT) {
        out.push((BUILDER_ASPECT, d)); // snap turns executed pipelines into plannedTasks
    }
    out
}

/// The env's part of a Version's recorded package.json changes: what it recorded without its own `packageJson` config.
fn recorded_env_package_json(v: &Value) -> Option<Value> {
    let pkg = v["extensions"].as_array()?.iter().find(|e| ext_id(e).as_deref() == Some(PKG_ASPECT))?;
    Some(env_package_json_props(pkg["data"].get("packageJsonModification")?, &pkg["config"]["packageJson"]))
}

/// Leaves only the env's part in a Version's recorded package.json changes: a Version copied from it merges its
/// own `packageJson` config over that (snap's stage 4), not over its parent's.
pub fn keep_env_package_json(v: &mut Value) {
    let Some(m) = recorded_env_package_json(v) else { return };
    if let Some(pkg) = v["extensions"].as_array_mut().and_then(|a| a.iter_mut().find(|e| ext_id(e).as_deref() == Some(PKG_ASPECT))) {
        pkg["data"]["packageJsonModification"] = m;
    }
}

/// The keys of the package.json a component's `packageJson` config can't set (legacy mergePackageJsonProps' specialKeys).
const PACKAGE_JSON_SPECIAL_KEYS: [&str; 4] = ["extensions", "dependencies", "devDependencies", "peerDependencies"];

/// The pkg aspect's `packageJsonModification` as legacy computes it on load (PkgMain.mergePackageJsonProps): the
/// env's props, then the component's own `packageJson` config over them (`files` concatenated), without the keys a
/// component can't override. (Props registered by other configured aspects come between the two in legacy; no core
/// aspect registers any.)
pub fn merge_package_json_props(env_props: &Value, own: &Value) -> Value {
    let mut merged = env_props.as_object().cloned().unwrap_or_default();
    if let Some(own) = own.as_object() {
        let mut files: Vec<Value> = merged.get("files").and_then(|f| f.as_array()).cloned().unwrap_or_default();
        files.extend(own.get("files").and_then(|f| f.as_array()).cloned().unwrap_or_default());
        // like a spread: a key the env set keeps its place with the component's value, a new one goes last
        for (k, val) in own {
            merged.insert(k.clone(), val.clone());
        }
        if !files.is_empty() {
            merged.insert("files".into(), Value::Array(files));
        }
    }
    for k in PACKAGE_JSON_SPECIAL_KEYS {
        merged.shift_remove(k);
    }
    Value::Object(merged)
}

/// The env's part of a recorded `packageJsonModification` ([`merge_package_json_props`] of the env's props and
/// `own`, the `packageJson` config it was recorded with): without what that config set. Exact unless the config
/// replaced a key the env sets too (that key's env value is gone with it).
pub fn env_package_json_props(recorded: &Value, own: &Value) -> Value {
    let mut out = recorded.as_object().cloned().unwrap_or_default();
    for (k, val) in own.as_object().into_iter().flatten() {
        // `files` were concatenated: the config's are the tail
        let env_files = (k == "files")
            .then(|| out.get("files")?.as_array()?.strip_suffix(val.as_array().map_or(&[][..], Vec::as_slice)))
            .flatten()
            .filter(|f| !f.is_empty())
            .map(<[Value]>::to_vec);
        match env_files {
            Some(f) => out.insert(k.clone(), Value::Array(f)),
            None => out.shift_remove(k),
        };
    }
    Value::Object(out)
}

/// The env's preview settings as a snap records them (legacy's preview data on a component; build-time
/// keys like `isScaling` come from bundling, not the env).
fn preview_settings(d: &Value) -> Value {
    let mut m = Map::new();
    for k in ["doesScaling", "onlyOverview", "useNameParam", "strategyName", "splitComponentBundle", "supportsUseSource"] {
        if let Some(v) = d.get(k) {
            m.insert(k.into(), v.clone());
        }
    }
    Value::Object(m)
}

/// Bit's core envs, as legacy 2.2.x records them for a component on that env.
fn core_defaults(env: &str) -> Option<Vec<(&'static str, Value)>> {
    const ICONS: &str = "https://static.bit.dev/extensions-icons";
    let ts = |artifact: &str| json!({ "taskId": "teambit.compilation/compiler", "taskName": "TSCompiler", "taskDescription": format!("compile components for artifact {artifact}") });
    let babel = json!({ "taskId": "teambit.compilation/compiler", "taskName": "BabelCompiler", "taskDescription": "compile components for artifact dist" });
    // split_bundle: whether the env's getPreviewConfig splits the component bundle
    let (kind, icon, compile, exports, split_bundle): (&str, &str, Vec<Value>, Option<Value>, bool) = match env {
        "teambit.harmony/node" => ("node", "nodejs.svg", vec![ts("dist")], None, false),
        "teambit.react/react" => ("react", "react.svg", vec![ts("dist")], None, true),
        "teambit.harmony/aspect" => (
            "aspect",
            "default.svg",
            vec![babel, ts("declaration")],
            Some(json!({ "node": { "require": "./dist/{main}.js", "import": "./dist/esm.mjs" }, "default": "./dist/{main}.js" })),
            false,
        ),
        "teambit.envs/env" => ("env", "default.svg", vec![babel, ts("declaration")], None, false),
        // splits like React: the mdx env is merged over React's (MdxMain: envs.merge(new MdxEnv(..), react.reactEnv))
        "teambit.mdx/mdx" => (
            "mdx",
            "mdx-icon-small.svg",
            vec![json!({ "taskId": "teambit.compilation/compiler", "taskName": "MDXCompiler", "taskDescription": "compile components" })],
            None,
            true,
        ),
        _ => return None,
    };
    let mut env_tasks = compile;
    env_tasks.push(json!({ "taskId": "teambit.defender/tester", "taskName": "JestTest", "taskDescription": "testing components using Jest" }));
    let tasks = planned_with_core(env_tasks);
    let mut patterns = Map::new();
    patterns.insert("config".into(), json!([]));
    patterns.insert("teambit.defender/tester".into(), json!(TESTER_PATTERNS));
    patterns.insert(COMPOSITIONS_ASPECT.into(), json!(COMPOSITION_PATTERNS));
    patterns.insert(DOCS_ASPECT.into(), json!(DOCS_PATTERNS));
    patterns.insert(env.into(), json!([]));
    let mut pkg = json!({ "main": "dist/{main}.js", "types": "{main}.ts" });
    if let Some(e) = exports {
        pkg["exports"] = e;
    }
    Some(vec![
        (ENVS_ASPECT, json!({ "type": kind, "id": env, "icon": format!("{ICONS}/{icon}") })),
        (DEV_FILES_ASPECT, json!({ "devPatterns": Value::Object(patterns) })),
        (SCHEMA_ASPECT, json!({ "disabled": false })),
        (PKG_ASPECT, json!({ "packageJsonModification": pkg })),
        (PREVIEW_ASPECT, json!({ "doesScaling": true, "onlyOverview": true, "useNameParam": true, "strategyName": "component", "splitComponentBundle": split_bundle })),
        (COMPOSITIONS_ASPECT, json!({})),
        (DOCS_ASPECT, json!({})),
        (BUILDER_ASPECT, json!({ "plannedTasks": tasks })),
    ])
}

/// An env.jsonc's `patterns` over the dev-pattern groups, as legacy's computeDevPatterns merges them: each name is
/// the aspect that registered it (`tests` the tester's, `compositions`, `docs`), any other name the env's (`env`);
/// the patterns of the names of one aspect, together, replace that aspect's group (Object.assign over the slot's).
pub fn apply_env_jsonc_patterns(groups: &mut Vec<(String, Vec<String>)>, named: &Map<String, Value>, env: &str) {
    let mut from_env: Vec<(String, Vec<String>)> = Vec::new();
    for (name, pats) in named {
        let key = match name.as_str() {
            "tests" => "teambit.defender/tester",
            "compositions" => COMPOSITIONS_ASPECT,
            "docs" => DOCS_ASPECT,
            _ => env,
        };
        let list = pats.as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from));
        match from_env.iter_mut().find(|(k, _)| k == key) {
            Some((_, l)) => l.extend(list),
            None => from_env.push((key.to_string(), list.collect())),
        }
    }
    let bare = |k: &str| k.split('@').next().unwrap_or(k).to_string();
    // env.jsonc patterns stand for the env's own (legacy asks getDevPatterns only without them): none of its names the
    // env's, no group of the env
    if !from_env.iter().any(|(k, _)| bare(k) == bare(env)) {
        groups.retain(|(k, _)| bare(k) != bare(env));
    }
    for (key, pats) in from_env {
        match groups.iter_mut().find(|(k, _)| bare(k) == bare(&key)) {
            Some(g) => {
                // (the env's own group keyed by the env as loaded now)
                if key.contains('@') {
                    g.0 = key;
                }
                g.1 = pats;
            }
            None => groups.push((key, pats)),
        }
    }
}

/// The dev patterns a core env records for a component (`main_file`: the readme env's docs file), by group as the
/// dev-files data keys them; None for any other env.
pub fn core_dev_patterns(env: &str, main_file: &str) -> Option<Vec<(String, Vec<String>)>> {
    let bare = env.split('@').next().unwrap_or(env);
    let data = readme_defaults(bare, main_file).or_else(|| core_defaults(bare))?;
    let (_, d) = data.into_iter().find(|(n, _)| *n == DEV_FILES_ASPECT)?;
    let groups = d["devPatterns"].as_object()?.iter().map(|(k, v)| (k.clone(), v.as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect()));
    Some(groups.collect())
}

/// The core readme env (readme.env.ts), merged with the MDX env (`envs.merge(new ReadmeEnv(docs), mdx.mdxEnv)`): the
/// MDX env's data, but its own type, and dev patterns of its own - the component's main file is its docs file and
/// its dev file (`getDevPatterns`: the main file, `index.*` without one), and a `*.docs.*` file isn't
/// (`getDocsDevPatterns`: the main file and the docs aspect's patterns negated, before the docs aspect's own).
/// None for any other env.
fn readme_defaults(env: &str, main_file: &str) -> Option<Vec<(&'static str, Value)>> {
    if env != "teambit.mdx/readme" {
        return None;
    }
    let main = if main_file.is_empty() { "index.*".to_string() } else { main_file.to_string() };
    let mut docs = vec![main.clone()];
    docs.extend(DOCS_PATTERNS.iter().map(|p| format!("!{p}")));
    docs.extend(DOCS_PATTERNS.iter().map(|p| p.to_string()));
    let mut data = core_defaults("teambit.mdx/mdx")?;
    for (name, d) in data.iter_mut() {
        if *name == ENVS_ASPECT {
            d["type"] = json!("readme");
            d["id"] = json!(env);
        } else if *name == DEV_FILES_ASPECT {
            let mut patterns = Map::new();
            for (k, v) in d["devPatterns"].as_object().into_iter().flatten() {
                match k.as_str() {
                    "teambit.mdx/mdx" => patterns.insert(env.into(), json!([main])),
                    DOCS_ASPECT => patterns.insert(k.clone(), json!(docs)),
                    _ => patterns.insert(k.clone(), v.clone()),
                };
            }
            *d = json!({ "devPatterns": Value::Object(patterns) });
        }
    }
    Some(data)
}

const CORE_FIRST: (&str, &str, &str) = ("teambit.harmony/aspect", "CoreExporter", "export all core aspects via the main aspects");
/// The tasks Bit adds after the env's own (compile, test, lint…), in order.
const CORE_TAIL: &[(&str, &str, &str)] = &[
    ("teambit.ui-foundation/ui", "BundleUI", "Pre-bundling the Bit UI"),
    ("teambit.harmony/application", "build_application", "Building the application"),
    ("teambit.semantics/schema", "ExtractSchema", "extract api schema for a set of components"),
    ("teambit.pkg/pkg", "PreparePackages", "Preparing the packages for publishing"),
    ("teambit.preview/preview", "GenerateEnvTemplate", "Generating the preview template of the env"),
    ("teambit.preview/preview", "GeneratePreview", "Bundling components for preview"),
    ("teambit.preview/preview", "PreBundlePreview", "Pre-bundling the preview of the UI runtime"),
    ("teambit.typescript/typescript", "RemoveTypesProp", "remove the types prop from package.json"),
    ("teambit.harmony/application", "deploy_application", "Deploying the application"),
    ("teambit.pkg/pkg", "PackComponents", "Packing components into a .tgz file"),
    ("teambit.pkg/pkg", "PublishComponents", "Publishing components to the package registry"),
];

/// The builder's planned tasks for a snap: `CoreExporter`, the env's tasks, then Bit's core tasks.
pub fn planned_with_core(env_tasks: Vec<Value>) -> Vec<Value> {
    let task = |(id, name, desc): (&str, &str, &str)| json!({ "taskId": id, "taskName": name, "taskDescription": desc });
    let mut out = vec![task(CORE_FIRST)];
    out.extend(env_tasks);
    out.extend(CORE_TAIL.iter().map(|t| task(*t)));
    out
}

/// Planned tasks from what a build executed (a built version keeps `pipeline`, not the plan): its env
/// tasks, with Bit's core tasks around them (some core tasks only run in certain pipelines).
pub fn planned_from_pipeline(pipeline: &[Value]) -> Vec<Value> {
    let is_core = |t: &Value| {
        let (id, name) = (t["taskId"].as_str().unwrap_or(""), t["taskName"].as_str().unwrap_or(""));
        std::iter::once(&CORE_FIRST).chain(CORE_TAIL).any(|(i, n, _)| *i == id && *n == name)
    };
    let env: Vec<Value> = pipeline
        .iter()
        .filter(|t| !is_core(t))
        .map(|t| json!({ "taskId": t["taskId"], "taskName": t["taskName"], "taskDescription": t["taskDescription"] }))
        .collect();
    planned_with_core(env)
}

#[cfg(test)]
mod cache_path_tests {
    use super::*;

    #[test]
    fn cache_keys_split_into_id_version_and_build() {
        assert_eq!(split_key("acme.envs/react@1.2.3"), Some(("acme.envs/react", "1.2.3", None)));
        assert_eq!(split_key("acme.envs/react@0.0.4#3446e8034837"), Some(("acme.envs/react", "0.0.4", Some("3446e8034837"))));
        assert_eq!(split_key("acme.envs/react"), None);
        assert_eq!(split_key("@1.0.0"), None);
    }

    /// A stored answer is read for the build it was stored for (any, for an exported env's key), in its format only,
    /// with a plan; its placeholders become the reading workspace's paths.
    #[test]
    fn a_stored_answer_is_read_only_for_its_build_and_format() {
        let root = std::env::temp_dir().join(format!("bitx-env-stored-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let entry = json!({
            "v": STORED_ENV_DATA_FORMAT,
            "build": "abc",
            "aspects": { PKG_ASPECT: { "packageJsonModification": { "types": "<bitx:workspace>/types.d.ts" } } },
            "plannedTasks": [{ "taskId": "acme.envs/react", "taskName": "Compile", "taskDescription": "" }],
        });
        let a = stored_answer(&root, &entry, Some("abc")).unwrap();
        assert_eq!(a["plannedTasks"][0]["taskName"], "Compile");
        let [_, given] = ws_forms(&root);
        assert_eq!(a["aspects"][PKG_ASPECT]["packageJsonModification"]["types"].as_str().unwrap(), format!("{}/types.d.ts", given.replace("\\\\", "\\")));
        assert!(stored_answer(&root, &entry, None).is_some(), "an exported env's version is the build");
        assert!(stored_answer(&root, &entry, Some("other")).is_none(), "another build of a workspace env");
        let mut other_format = entry.clone();
        other_format["v"] = json!(2);
        assert!(stored_answer(&root, &other_format, Some("abc")).is_none());
        let mut no_plan = entry.clone();
        no_plan["plannedTasks"] = json!([]);
        assert!(stored_answer(&root, &no_plan, Some("abc")).is_none());
        assert!(stored_answer(&root, &Value::Null, None).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One env's answer serves any copy of the workspace: its root's paths are stored as placeholders and come back
    /// as the reading workspace's; a sibling directory whose name starts with the root's isn't the workspace.
    #[test]
    fn cached_paths_are_the_reading_workspaces() {
        let base = std::env::temp_dir().join(format!("bitx-env-cache-{}", std::process::id()));
        let (first, second) = (base.join("ws"), base.join("ws-copy"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let real = std::fs::canonicalize(&first).unwrap();
        let path = |root: &Path, rest: &str| format!("{}{rest}", root.display());
        let data = json!({ "self": { "config": format!("{{\"binDir\": \"{}\"}}", path(&real, "/node_modules/.pnpm/x/dist")), "other": path(&real, "-other/a"), "root": path(&real, "") } });
        let text = to_cache(&first, &data);
        assert!(!text.contains(&format!("{}/", real.display())), "{text}");
        let back: Value = serde_json::from_str(&from_cache(&second, &text)).unwrap();
        let real2 = std::fs::canonicalize(&second).unwrap();
        assert_eq!(back["self"]["config"], format!("{{\"binDir\": \"{}\"}}", path(&real2, "/node_modules/.pnpm/x/dist")));
        assert_eq!(back["self"]["root"], path(&real2, ""));
        // (not the workspace: kept as it was)
        assert_eq!(back["self"]["other"], path(&real, "-other/a"));
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a component on a core env records the env's badge as legacy records an env's descriptor: type, id (no
    /// version), name, icon and description - for each language
    #[test]
    fn core_env_data_records_each_languages_badge() {
        for (lang, kind, name, icon) in [("python", "python", "Python", "python.svg"), ("java", "java", "Java", "java.svg"), ("rust", "rust", "Rust", "rust-lang.svg")] {
            let d = crate::core_envs::descriptor_of(&format!("cocycles.envs/{lang}@1.0.0")).unwrap();
            let data = core_env_data(d);
            let envs = &data.iter().find(|(n, _)| *n == ENVS_ASPECT).unwrap().1;
            let keys: Vec<&str> = envs.as_object().unwrap().keys().map(String::as_str).collect();
            assert_eq!(keys, ["type", "id", "name", "icon", "description"], "{lang}");
            assert_eq!(envs["type"], kind);
            assert_eq!(envs["id"], format!("cocycles.envs/{lang}"));
            assert_eq!(envs["name"], name);
            assert_eq!(envs["icon"], format!("https://static.bit.dev/extensions-icons/{icon}"));
            assert!(envs["description"].as_str().is_some_and(|s| !s.is_empty()), "{lang}");
        }
    }

    /// the env's own group of env.jsonc patterns is keyed by the env as loaded (its id with its version): a new group
    /// takes that key, and a group the parent keyed by another version of the env (or none) is rekeyed
    #[test]
    fn env_jsonc_patterns_are_keyed_by_the_env_with_its_version() {
        let named: Map<String, Value> = serde_json::from_value(json!({ "tests": ["**/*.spec.*"], "fixtures": ["**/*.fixture.*"] })).unwrap();
        let mut groups = vec![("config".to_string(), vec![]), ("teambit.defender/tester".to_string(), vec!["x".to_string()])];
        apply_env_jsonc_patterns(&mut groups, &named, "acme.envs/my-env@abc");
        assert_eq!(groups[1], ("teambit.defender/tester".to_string(), vec!["**/*.spec.*".to_string()]));
        assert_eq!(groups[2], ("acme.envs/my-env@abc".to_string(), vec!["**/*.fixture.*".to_string()]));
        let mut stale = vec![("acme.envs/my-env".to_string(), vec!["old".to_string()])];
        apply_env_jsonc_patterns(&mut stale, &named, "acme.envs/my-env@def");
        assert_eq!(stale.iter().find(|(k, _)| k.starts_with("acme.envs/my-env")).unwrap().0, "acme.envs/my-env@def");
        assert_eq!(stale.iter().filter(|(k, _)| k.starts_with("acme.envs/my-env")).count(), 1);
        // env.jsonc patterns naming nothing of the env's own: legacy doesn't ask its getDevPatterns, no group of it
        let tests_only: Map<String, Value> = serde_json::from_value(json!({ "tests": ["**/*.spec.*"] })).unwrap();
        let mut with_env = vec![("teambit.defender/tester".to_string(), vec![]), ("acme.envs/my-env@abc".to_string(), vec![])];
        apply_env_jsonc_patterns(&mut with_env, &tests_only, "acme.envs/my-env@abc");
        assert_eq!(with_env, vec![("teambit.defender/tester".to_string(), vec!["**/*.spec.*".to_string()])]);
    }
    #[test]
    fn core_env_defaults_follow_legacy() {
        let node = core_defaults("teambit.harmony/node").unwrap();
        let names: Vec<&str> = node.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, [ENVS_ASPECT, DEV_FILES_ASPECT, SCHEMA_ASPECT, PKG_ASPECT, PREVIEW_ASPECT, COMPOSITIONS_ASPECT, DOCS_ASPECT, BUILDER_ASPECT]);
        assert_eq!(node[0].1["type"], "node");
        assert_eq!(node[7].1["plannedTasks"].as_array().unwrap().len(), 14);
        let aspect = core_defaults("teambit.harmony/aspect").unwrap();
        assert_eq!(aspect[7].1["plannedTasks"].as_array().unwrap().len(), 15);
        assert!(aspect[3].1["packageJsonModification"]["exports"].is_object());
        assert!(core_defaults("acme.envs/custom").is_none());
        // a built version: the env's tasks that ran, plus the core tasks
        let ran = vec![
            json!({ "taskId": "teambit.compilation/compiler", "taskName": "TypescriptCompile", "taskDescription": "ts", "errors": [] }),
            json!({ "taskId": "teambit.semantics/schema", "taskName": "ExtractSchema", "taskDescription": "extract api schema for a set of components" }),
            json!({ "taskId": "teambit.defender/linter", "taskName": "EslintLint", "taskDescription": "lint" }),
        ];
        let names: Vec<String> = planned_from_pipeline(&ran).iter().map(|t| t["taskName"].as_str().unwrap().to_string()).collect();
        assert_eq!(&names[..4], ["CoreExporter", "TypescriptCompile", "EslintLint", "BundleUI"]);
        assert_eq!(names.len(), 14);
    }

    #[test]
    fn core_env_preview_follows_each_envs_preview_config() {
        let split = |env: &str| core_defaults(env).unwrap().into_iter().find(|(n, _)| *n == PREVIEW_ASPECT).unwrap().1["splitComponentBundle"].clone();
        // React's getPreviewConfig splits the bundle, and mdx is merged over React's env
        assert_eq!(split("teambit.react/react"), json!(true));
        assert_eq!(split("teambit.mdx/mdx"), json!(true));
        for env in ["teambit.harmony/node", "teambit.harmony/aspect", "teambit.envs/env"] {
            assert_eq!(split(env), json!(false), "{env}");
        }
    }

    #[test]
    fn package_json_props_merge_like_legacy() {
        let env = json!({ "type": "module", "main": "dist/{main}.js", "types": "{main}.ts", "files": ["dist"] });
        let own = json!({ "description": "mine", "main": "lib/{main}.js", "files": ["extra"], "dependencies": { "x": "1" } });
        let merged = merge_package_json_props(&env, &own);
        // a spread: the env's keys keep their place, the component's new ones go last; files concatenated; the
        // dependency fields never come from the config
        assert_eq!(serde_json::to_string(&merged).unwrap(), r#"{"type":"module","main":"lib/{main}.js","types":"{main}.ts","files":["dist","extra"],"description":"mine"}"#);
        assert_eq!(merge_package_json_props(&env, &Value::Null), env);
    }

    #[test]
    fn the_env_part_of_recorded_package_json_changes() {
        let env = json!({ "type": "module", "main": "dist/{main}.js", "types": "{main}.ts", "files": ["dist"] });
        let own = json!({ "description": "only for this component", "files": ["extra"] });
        let recorded = merge_package_json_props(&env, &own);
        assert_eq!(env_package_json_props(&recorded, &own), env);
        // another component's config then merges over the env's part alone
        let other = json!({ "keywords": ["k"] });
        let theirs = merge_package_json_props(&env_package_json_props(&recorded, &own), &other);
        assert!(theirs.get("description").is_none());
        assert_eq!(theirs["keywords"], json!(["k"]));
        // nothing recorded with a config: as recorded
        assert_eq!(env_package_json_props(&env, &Value::Null), env);
    }

    #[test]
    fn a_copied_version_merges_its_own_config_over_the_env_part_only() {
        let parent_config = json!({ "files": ["parent-extra"], "description": "parent's" });
        let env = json!({ "main": "dist/{main}.js", "files": ["dist"] });
        let mut v = json!({ "extensions": [
            { "name": PKG_ASPECT, "config": { "packageJson": parent_config.clone() },
              "data": { "packageJsonModification": merge_package_json_props(&env, &parent_config) } }
        ] });
        keep_env_package_json(&mut v);
        let kept = &v["extensions"][0]["data"]["packageJsonModification"];
        assert_eq!(kept, &env);
        // the copy's own config (files not a tail of the env's) merges over the env's part, keeping the env's files
        let own = json!({ "files": ["mine"] });
        assert_eq!(merge_package_json_props(kept, &own), json!({ "main": "dist/{main}.js", "files": ["dist", "mine"] }));
    }

    #[test]
    fn a_siblings_env_data_leaves_its_own_package_json_config_out() {
        let sibling = Version {
            hash: String::new(),
            value: json!({ "extensions": [
                { "name": PKG_ASPECT, "config": { "packageJson": { "description": "ONLY-FOR-THE-SIBLING" } },
                  "data": { "packageJsonModification": { "type": "module", "main": "dist/{main}.js", "description": "ONLY-FOR-THE-SIBLING" } } }
            ] }),
        };
        let pkg = extract(&sibling).into_iter().find(|(n, _)| *n == PKG_ASPECT).unwrap().1;
        assert_eq!(pkg["packageJsonModification"], json!({ "type": "module", "main": "dist/{main}.js" }));
    }

    #[test]
    fn an_unreachable_env_gets_the_env_independent_aspects() {
        let data = env_unreachable("acme.envs/custom@0.0.1");
        let names: Vec<&str> = data.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, [DEV_FILES_ASPECT, COMPOSITIONS_ASPECT, DOCS_ASPECT]);
        let patterns = &data[0].1["devPatterns"];
        assert_eq!(patterns[COMPOSITIONS_ASPECT], json!(["**/*.composition?(s).*"]));
        assert_eq!(patterns[DOCS_ASPECT], json!(["**/*.docs.*"]));
        assert_eq!(patterns["teambit.defender/tester"], json!(["**/*.spec.+(js|ts|jsx|tsx)", "**/*.test.+(js|ts|jsx|tsx)"]));
        // the env's own patterns are unknown: no guess under its id
        assert!(patterns.get("acme.envs/custom@0.0.1").is_none());
    }
}

#[cfg(all(test, unix))]
mod probe_watchdog_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn answers_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("bitx-probe-watchdog-{}-{name}.jsonl", std::process::id()))
    }

    /// A probe that never answers (Bit's runtime waiting on a remote it can't reach) is stopped after the idle
    /// timeout, not waited for: a `Stopped` end, its envs then fall back.
    #[test]
    fn a_probe_that_never_answers_is_stopped() {
        let answers = answers_path("silent");
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 600"]);
        let t = Instant::now();
        let end = run_probe(&mut cmd, &answers, Some(Duration::from_secs(1))).unwrap();
        assert!(t.elapsed() < Duration::from_secs(20), "waited {:?}", t.elapsed());
        assert!(matches!(end, ProbeEnd::Stopped { ref why, .. } if why.contains("sat idle")));
    }

    /// A child the probe started that keeps its stdout open (a package manager it spawned) doesn't keep bitx
    /// waiting either: the probe's whole process group is stopped.
    #[test]
    fn a_grandchild_holding_the_pipes_is_stopped_too() {
        let answers = answers_path("grandchild");
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 600 & sleep 600"]);
        let t = Instant::now();
        let end = run_probe(&mut cmd, &answers, Some(Duration::from_secs(1))).unwrap();
        assert!(t.elapsed() < Duration::from_secs(20), "waited {:?}", t.elapsed());
        assert!(matches!(end, ProbeEnd::Stopped { .. }));
    }

    /// A probe that exits on its own while a child it started still holds its pipes: the child is stopped (the group,
    /// while the probe isn't reaped yet), the exit collected - not a wait for the child.
    #[test]
    fn a_probe_that_exits_leaving_a_child_on_its_pipes_ends() {
        let answers = answers_path("leaves-child");
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 600 & echo bye"]);
        let t = Instant::now();
        let end = run_probe(&mut cmd, &answers, None).unwrap();
        assert!(t.elapsed() < Duration::from_secs(20), "waited {:?}", t.elapsed());
        match end {
            ProbeEnd::Exited(out) => assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "bye"),
            ProbeEnd::Stopped { why, .. } => panic!("stopped: {why}"),
        }
    }

    /// A probe killed from outside bitx ends the wait as stopped (its envs aren't asked again by a new probe).
    #[test]
    fn a_probe_killed_from_outside_is_stopped() {
        let answers = answers_path("killed");
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "kill -9 $$"]);
        let end = run_probe(&mut cmd, &answers, None).unwrap();
        assert!(matches!(end, ProbeEnd::Stopped { ref why, .. } if why.contains("signal 9")));
    }

    /// A probe that crashed - SIGABRT (V8 out of memory), SIGSEGV - has exited, not been stopped: the envs it
    /// hadn't answered are asked again in a new process, as before the watchdog.
    #[test]
    fn a_crashed_probe_has_exited() {
        for sig in ["ABRT", "SEGV", "BUS"] {
            let answers = answers_path(&format!("crash-{sig}"));
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", &format!("kill -{sig} $$")]);
            let end = run_probe(&mut cmd, &answers, None).unwrap();
            assert!(matches!(end, ProbeEnd::Exited(_)), "SIG{sig} counted as stopped");
        }
    }

    /// SIGTERM from outside (a CI step's timeout) is a stop: what stopped it would stop a new probe too.
    #[test]
    fn a_probe_terminated_from_outside_is_stopped() {
        let answers = answers_path("terminated");
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "kill -TERM $$"]);
        let end = run_probe(&mut cmd, &answers, None).unwrap();
        assert!(matches!(end, ProbeEnd::Stopped { ref why, .. } if why.contains(PROBE_STOPPED) && is_unavailable(why)));
    }

    /// A probe using a sliver of CPU (well under a core, as a slow boot on a loaded machine) is alive.
    #[test]
    fn a_little_cpu_is_progress() {
        if !cpu_liveness() {
            return;
        }
        let answers = answers_path("sliver");
        // (~0.1s of CPU per second, nothing on stderr, no answers)
        let mut cmd = std::process::Command::new("bash");
        // (bash's own loop: CPU spent in short-lived children is gone from `ps` once they exit)
        cmd.args(["-c", "end=$((SECONDS+9)); while [ $SECONDS -lt $end ]; do i=0; while [ $i -lt 40000 ]; do i=$((i+1)); done; sleep 0.4; done"]);
        let end = run_probe(&mut cmd, &answers, Some(Duration::from_secs(4))).unwrap();
        assert!(matches!(end, ProbeEnd::Exited(_)), "a probe using a little CPU was stopped");
    }

    #[test]
    fn proc_stat_lines_read_with_odd_command_names() {
        let line = "4242 (node (probe) x) S 1 4200 4200 0 -1 4194560 100 0 0 0 250 37 0 0 20 0 11 0 1 2 3";
        assert_eq!(parse_proc_stat(line), Some((4200, 287)));
        assert_eq!(parse_proc_stat("garbage"), None);
    }

    /// A probe that keeps answering isn't stopped however long it runs in all, and one that exits is an exit, its
    /// output collected.
    #[test]
    fn a_probe_that_answers_runs_to_its_end() {
        let answers = answers_path("answers");
        let _ = std::fs::remove_file(&answers);
        let mut cmd = std::process::Command::new("sh");
        let a = answers.display();
        // (answers every 0.4s against a 2s watchdog, 3.2s in all: wide enough for a loaded machine)
        cmd.args(["-c", &format!("for i in 1 2 3 4 5 6 7 8; do sleep 0.4; echo '{{}}' >> '{a}'; done; echo done")]);
        let end = run_probe(&mut cmd, &answers, Some(Duration::from_secs(2))).unwrap();
        let _ = std::fs::remove_file(&answers);
        match end {
            ProbeEnd::Exited(out) => {
                assert!(out.status.success());
                assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "done");
            }
            ProbeEnd::Stopped { why, .. } => panic!("stopped: {why}"),
        }
    }

    /// A probe that keeps working (CPU) without a word isn't stopped: a slow boot on a busy machine.
    #[test]
    fn a_busy_probe_is_waited_for() {
        let answers = answers_path("busy");
        // (bash's own clock: a loop forking `date` would spend its CPU in processes gone before `ps` sees them)
        let mut cmd = std::process::Command::new("bash");
        cmd.args(["-c", "while [ $SECONDS -lt 12 ]; do :; done"]);
        let end = run_probe(&mut cmd, &answers, Some(Duration::from_secs(8))).unwrap();
        assert!(matches!(end, ProbeEnd::Exited(_)));
    }

    #[test]
    fn cpu_times_read_both_ps_formats() {
        assert_eq!(parse_cpu_time("0:01.60"), Some(1600));
        assert_eq!(parse_cpu_time("276:31.26"), Some(276 * 60_000 + 31_260));
        assert_eq!(parse_cpu_time("01:02:03"), Some(3_723_000));
        assert_eq!(parse_cpu_time("1-00:00:01"), Some(86_401_000));
        assert_eq!(parse_cpu_time("x"), None);
    }

    /// A process tree from `ps`: the root and its descendants (parents listed after their children too), nobody else.
    #[test]
    fn a_process_tree_from_the_table() {
        let table = parse_ps_table("  1     0   1:00.00\n 40    30   0:02.00\n 30    10   0:01.00\n 10     1   0:00.50\n 99     1   9:00.00\nbad line\n");
        assert_eq!(table.len(), 5);
        let tree = tree_of(10, &table).unwrap();
        assert_eq!(tree, std::collections::HashMap::from([(10, 500), (30, 1000), (40, 2000)]));
        assert_eq!(tree_of(12345, &table), None);
    }

    #[test]
    fn timeouts_read_minutes_or_units() {
        let d = Duration::from_secs(180);
        assert_eq!(parse_timeout(None, d), Some(d));
        assert_eq!(parse_timeout(Some("2"), d), Some(Duration::from_secs(120)));
        assert_eq!(parse_timeout(Some("90s"), d), Some(Duration::from_secs(90)));
        assert_eq!(parse_timeout(Some("0"), d), None);
        assert_eq!(parse_timeout(Some("soon"), d), Some(d));
        // (a number too big for a `Duration` - minutes or seconds - means no limit, not a panic)
        assert_eq!(parse_timeout(Some("1e18"), d), None);
        assert_eq!(parse_timeout(Some("99999999999999999999"), d), None);
        assert_eq!(parse_timeout(Some("1e300s"), d), None);
        assert_eq!(parse_timeout(Some("1e308"), d), None);
        assert_eq!(parse_timeout(Some("inf"), d), Some(d));
    }
}
