//! `bitx templates` and `bitx create` (legacy's generator): component templates come from the envs listed in
//! workspace.jsonc (`teambit.generator/generator.envs`, each env's `generators()`), else from the templates
//! Bit's core aspects register (React, Node, Aspect, MDX - run from bitx's generators runtime in ~/.bitx).
//! The templates are the envs' own code, so a small Node host (generator_host.js) lists and renders them;
//! bitx writes the files, tracks the component and sets its env as legacy does.

use crate::program::BIT;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};

use crate::models::ComponentId;
use crate::workspace::Workspace;

const HOST: &str = include_str!("generator_host.js");
/// legacy's workspace.jsonc template (@teambit/config), what starters build a new workspace's config from
const WORKSPACE_TEMPLATE: &str = include_str!("../templates/workspace-template.legacy.jsonc");
const ENVS_ASPECT: &str = "teambit.envs/envs";

#[derive(Debug, Clone)]
pub struct TemplateInfo {
    /// the aspect (or env) that registers it: `teambit.react/react`
    pub aspect_id: String,
    /// the group's title when the env names it
    pub title: Option<String>,
    pub name: String,
    pub description: String,
    pub hidden: bool,
    /// the env the components it creates get
    pub env: Option<String>,
    /// the template's own `installMissingDependencies` (legacy's templates --json has it when the template sets it)
    pub install_missing_dependencies: Option<bool>,
}

#[derive(Default)]
pub struct CreateOptions {
    pub namespace: Option<String>,
    pub scope: Option<String>,
    /// the aspect (env) of the template, when names repeat
    pub aspect: Option<String>,
    pub path: Option<String>,
    /// the env to set, over the template's and the variants'
    pub env: Option<String>,
    pub force: bool,
}

pub struct Created {
    pub id: String,
    pub dir: String,
    pub files: usize,
    pub env: Option<String>,
    /// `template`, `--env flag`, `workspace variants` or `<default>`
    pub env_set_by: &'static str,
    pub package: String,
}

pub struct CreateReport {
    pub created: Vec<Created>,
    /// packages the template asks to install
    pub dependencies: Vec<String>,
    /// a single-package repo made a workspace for its new component: the manifest that now lists `packages/*`
    pub workspace_declared: Option<String>,
}

/// The envs workspace.jsonc configures for the generator (`teambit.generator/generator.envs`), as written.
pub fn configured_envs(config: Option<&Value>) -> Vec<String> {
    config
        .map(|c| {
            c["teambit.generator/generator"]["envs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| e.as_str().map(|s| s.trim().to_string()))
                .filter(|e| !e.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// `id@version` → (id, version); no version: "".
fn split_env(env: &str) -> (String, String) {
    match env.rsplit_once('@').filter(|(i, _)| !i.is_empty()) {
        Some((i, v)) => (i.to_string(), v.to_string()),
        None => (env.to_string(), String::new()),
    }
}

/// A generator env's main file in node_modules: its version, else another installed one (templates only).
fn generator_env_main(ws: &Workspace, env: &str) -> std::result::Result<PathBuf, String> {
    let nm = ws.root.join("node_modules");
    let (id, ver) = split_env(env);
    crate::defender::env_main(&nm, &id, &ver)
        .or_else(|why| crate::defender::env_main(&nm, &id, "").map_err(|_| why))
}

/// The configured generator envs that aren't in node_modules yet (not core envs, nor the workspace's own
/// components): what `bitx install` installs, as legacy's addConfiguredGeneratorEnvsToWorkspacePolicy does.
pub fn missing_envs(ws: &Workspace) -> Vec<String> {
    let config = ws.config().ok().flatten();
    let own: Vec<ComponentId> = ws
        .bitmap()
        .map(|b| b.entries.iter().map(|e| e.id()).collect())
        .unwrap_or_default();
    configured_envs(config.as_ref())
        .into_iter()
        .filter(|env| {
            let (id, _) = split_env(env);
            !crate::env_policy::is_core_env(&id)
                && !own
                    .iter()
                    .any(|o| o.to_string() == id || format!("{}/{}", o.scope, o.name) == id)
                && !ws
                    .root
                    .join("node_modules")
                    .join(crate::deps::detect::component_package_name(
                        &ComponentId::parse_scoped(&id).0,
                    ))
                    .exists()
        })
        .collect()
}

/// where the templates come from: the envs configured for the generator, else the core aspects'. An env that can't be
/// loaded is left out with legacy's warning (its aspect loader's best effort: the other envs' templates, else the
/// core ones, are listed), never the whole command failing.
fn sources(ws: &Workspace) -> Result<Vec<Value>> {
    let cfg = ws.config()?;
    let mut out = Vec::new();
    for env in configured_envs(cfg.as_ref()) {
        // (a core env's templates are the core aspects' own, below)
        if crate::env_policy::is_core_env(&split_env(&env).0) {
            continue;
        }
        match generator_env_main(ws, &env) {
            Ok(main) => out.push(json!({ "kind": "env", "envId": env, "envMain": main })),
            // (legacy UNABLE_TO_LOAD_EXTENSION, printed once)
            Err(why) => eprintln!("error: Bit received an error loading \"{env}\", due to the error \"{why}\", please use the '--log=error' flag for the full error."),
        }
    }
    Ok(out)
}

/// Bit's core aspects an env's code imports (`@teambit/workspace`, from its tester) resolve from Bit's runtime, as
/// legacy loads envs inside Bit: an env that can't load without them and no runtime installed yet installs it (once,
/// into ~/.bitx) and the job runs again.
fn run_host(job: Value) -> Result<Value> {
    match run_host_once(job.clone(), crate::ui::runtime::installed_bit_core()) {
        Err(e)
            if crate::ui::runtime::installed_bit_core().is_none()
                && missing_core_aspect(&format!("{e:#}")) =>
        {
            let nm = crate::ui::runtime::bit_core()?;
            run_host_once(job, Some(nm))
        }
        r => r,
    }
}

/// An error loading a module saying one of Bit's core aspects (`@teambit/<name>`, no dot in it) isn't there
fn missing_core_aspect(err: &str) -> bool {
    [
        "Cannot find package '@teambit/",
        "Cannot find module '@teambit/",
    ]
    .iter()
    .any(|p| {
        err.match_indices(p).any(|(i, _)| {
            err[i + p.len()..]
                .split(['\'', '/'])
                .next()
                .is_some_and(|n| !n.is_empty() && !n.contains('.'))
        })
    })
}

fn run_host_once(mut job: Value, bit_runtime: Option<PathBuf>) -> Result<Value> {
    job["workspaceTemplate"] = WORKSPACE_TEMPLATE.into();
    if let Some(nm) = &bit_runtime {
        // requireFrom(dir) resolves from <dir>/package.json: the runtime project's root
        job["bitRuntime"] = json!(nm.parent().unwrap_or(nm));
    }
    let node = crate::env_host::node_binary().ok_or_else(|| {
        anyhow!("node wasn't found: templates are the envs' JavaScript and need Node.js")
    })?;
    let script = std::env::temp_dir().join(format!("bitx-generator-{}.cjs", std::process::id()));
    std::fs::write(&script, HOST)?;
    let mut cmd = crate::env_host::node_command(node);
    if let Some(nm) = &bit_runtime {
        cmd.env("BITX_BIT_RUNTIME_NM", nm);
    }
    let mut child = cmd
        .arg(&script)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("starting the generator host")?;
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(job.to_string().as_bytes())?;
    }
    let out = child.wait_with_output()?;
    let _ = std::fs::remove_file(&script);
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| {
        anyhow!(
            "the generator host failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
    })?;
    if let Some(e) = v["error"].as_str() {
        bail!("{e}");
    }
    Ok(v)
}

fn infos(v: &Value) -> Vec<TemplateInfo> {
    v["templates"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| TemplateInfo {
            aspect_id: t["aspectId"].as_str().unwrap_or_default().to_string(),
            title: t["titlePrefix"].as_str().map(String::from),
            name: t["name"].as_str().unwrap_or_default().to_string(),
            description: t["description"].as_str().unwrap_or_default().to_string(),
            hidden: t["hidden"].as_bool().unwrap_or(false),
            env: t["env"]
                .as_str()
                .map(String::from)
                .or_else(|| t["envId"].as_str().map(String::from)),
            install_missing_dependencies: t["installMissingDependencies"].as_bool(),
        })
        .collect()
}

/// The component templates of the workspace (legacy listTemplates): the configured envs', else the core
/// aspects'; `aspect` keeps one aspect's. Outside a workspace: the workspace starters (`bitx new`).
/// The core envs' templates (Python, Rust, Java), built into bitx: grouped under their env.
fn core_templates(aspect: Option<&str>) -> Vec<TemplateInfo> {
    crate::core_templates::TEMPLATES
        .iter()
        .map(|t| {
            let env = crate::core_envs::env_id(t.toolchain);
            let title = match t.toolchain {
                crate::toolchain::Toolchain::Python => "Python",
                crate::toolchain::Toolchain::Cargo => "Rust",
                crate::toolchain::Toolchain::Java => "Java",
                crate::toolchain::Toolchain::Go => "Go",
            };
            TemplateInfo {
                aspect_id: env.clone(),
                title: Some(title.into()),
                name: t.name.into(),
                description: t.description.into(),
                hidden: false,
                env: Some(env),
                install_missing_dependencies: None,
            }
        })
        .filter(|t| aspect.is_none_or(|a| t.aspect_id == a))
        .collect()
}

pub fn templates(ws: Option<&Workspace>, aspect: Option<&str>) -> Result<Vec<TemplateInfo>> {
    // the JavaScript envs' templates (Bit's runtime generators), then the core envs' (bitx's own: listed even when
    // the runtime can't be had)
    let js = js_templates(ws, aspect);
    // (component templates: in a workspace only - outside one, `templates` lists the starters, as legacy's)
    let core = if ws.is_some() {
        core_templates(aspect)
    } else {
        Vec::new()
    };
    match js {
        Ok(mut list) => {
            list.extend(core);
            Ok(list)
        }
        // (the core envs' templates still listed - said why the JavaScript ones aren't)
        Err(e) if !core.is_empty() => {
            eprintln!(
                " ⚠ the JavaScript envs' templates aren't listed: {}",
                format!("{e:#}").lines().next().unwrap_or_default()
            );
            Ok(core)
        }
        Err(e) => Err(e),
    }
}

fn js_templates(ws: Option<&Workspace>, aspect: Option<&str>) -> Result<Vec<TemplateInfo>> {
    let runtime = crate::ui::runtime::generators()?;
    let Some(ws) = ws else {
        // (legacy lists every starter here, `--aspect` or not: outside a workspace it has no host to load an env's)
        let v = run_host(
            json!({ "mode": "list", "runtime": runtime, "sources": [{ "kind": "core-starters" }] }),
        )?;
        return Ok(infos(&v));
    };
    let from_envs = sources(ws)?;
    if !from_envs.is_empty() {
        let found = infos(&run_host(
            json!({ "mode": "list", "runtime": runtime, "sources": from_envs }),
        )?);
        let found: Vec<TemplateInfo> = found
            .into_iter()
            .filter(|t| aspect.is_none_or(|a| aspect_matches(&t.aspect_id, a)))
            .collect();
        if !found.is_empty() {
            return Ok(found);
        }
    }
    let core = infos(&run_host(
        json!({ "mode": "list", "runtime": runtime, "sources": [{ "kind": "core" }] }),
    )?);
    Ok(core
        .into_iter()
        .filter(|t| aspect.is_none_or(|a| aspect_matches(&t.aspect_id, a)))
        .collect())
}

/// legacy findTemplateByAspectIdAndName: a template's aspect (an env's id, listed without its version) is the one asked
/// for with or without a version
fn aspect_matches(aspect_id: &str, asked: &str) -> bool {
    aspect_id == asked || split_env(aspect_id).0 == split_env(asked).0
}

/// `my-org.my-scope/hooks/use-session` → (scope, name); a first segment with a dot is a scope
fn split_scope(name: &str) -> (Option<String>, String) {
    match name.split_once('/') {
        Some((first, rest)) if first.contains('.') => (Some(first.to_string()), rest.to_string()),
        _ => (None, name.to_string()),
    }
}

/// legacy getNewComponentPath: `--path` (as is for one component, the component name inside it when it
/// exists or for several), else workspace.jsonc's defaultDirectory
fn component_path(
    ws: &Workspace,
    id: &ComponentId,
    path: Option<&str>,
    count: usize,
) -> Result<String> {
    if let Some(p) = path {
        let p = p.trim_end_matches('/');
        let full = format!("{p}/{}", id.name);
        return Ok(if count == 1 && !ws.root.join(p).exists() {
            p.to_string()
        } else {
            full
        });
    }
    let template = ws
        .config()?
        .and_then(|c| {
            c["teambit.workspace/workspace"]["defaultDirectory"]
                .as_str()
                .map(String::from)
        })
        .unwrap_or_else(|| "{scope}/{name}".into());
    Ok(crate::import::component_dir(&template, id))
}

/// legacy resolveEnvIdWithPotentialVersionForConfig: a core env or one in the workspace without a version;
/// else its version - given, configured in workspace.jsonc, or the latest on its remote
fn env_for_config(ws: &Workspace, env: &str, remote: &crate::remote::Remote) -> Result<String> {
    let bare = env.split('@').next().unwrap_or(env).to_string();
    if crate::deps::core_aspects::is_core_aspect_id(&bare)
        || crate::env_policy::is_core_env(&bare)
        || in_workspace(ws, &bare)?
    {
        return Ok(bare);
    }
    if env.contains('@') {
        return Ok(env.to_string());
    }
    if let Some(cfg) = ws.config()? {
        if let Some(key) = cfg
            .as_object()
            .into_iter()
            .flat_map(|o| o.keys())
            .find(|k| k.split('@').next() == Some(bare.as_str()) && k.contains('@'))
        {
            return Ok(key.clone());
        }
    }
    let (id, _) = ComponentId::parse(&bare);
    // the version installed at the root (a generator env `bitx install` installed: the latest when it ran)
    let pkg = ws
        .root
        .join("node_modules")
        .join(crate::deps::detect::component_package_name(
            &ComponentId::parse_scoped(&bare).0,
        ))
        .join("package.json");
    if let Some(v) = std::fs::read(&pkg)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|pj| {
            pj["componentId"]["version"]
                .as_str()
                .or(pj["version"].as_str())
                .map(String::from)
        })
    {
        return Ok(format!("{bare}@{v}"));
    }
    let repo = crate::repo::Repository::open(&ws.scope_path)?;
    let opts = json!({ "type": "component", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": false, "includeVersionHistory": false, "ignoreMissingHead": true });
    let fetched = remote
        .fetch(&id.scope, &[id.to_string()], opts)
        .with_context(|| format!("getting the env {bare}"))?;
    crate::import::write_objects(&repo, &fetched)?;
    let model = crate::models::ModelComponent::load(&repo, &id)?
        .ok_or_else(|| anyhow!("unable to find {bare} in the workspace or in the remote"))?;
    let version = model
        .latest_tag()
        .map(|(t, _)| t)
        .or_else(|| model.head())
        .ok_or_else(|| anyhow!("{bare} has no versions"))?;
    Ok(format!("{bare}@{version}"))
}

fn in_workspace(ws: &Workspace, id: &str) -> Result<bool> {
    Ok(ws
        .bitmap()?
        .entries
        .iter()
        .any(|e| e.id().to_string() == id || format!("{}/{}", e.default_scope(), e.name()) == id))
}

/// `bitx create <template> <names…>`: each component from the template, tracked with its env
/// Makes a single-package repo a workspace listing `packages/*`, the way its package manager declares one: pnpm's
/// pnpm-workspace.yaml (a pnpm repo: its lockfile or `packageManager`), else package.json `workspaces` (npm, Yarn,
/// Bun). The root package.json keeps everything else. Returns the file written.
fn declare_packages_workspace(root: &std::path::Path) -> Result<String> {
    let pj_path = root.join("package.json");
    let src = std::fs::read_to_string(&pj_path).unwrap_or_default();
    let mut pj: Value = serde_json::from_str(&src).unwrap_or_else(|_| serde_json::json!({}));
    let pnpm = root.join("pnpm-lock.yaml").is_file()
        || pj["packageManager"]
            .as_str()
            .is_some_and(|p| p.starts_with("pnpm@"));
    if pnpm {
        let path = root.join("pnpm-workspace.yaml");
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let body = if existing.trim().is_empty() {
            "packages:\n  - 'packages/*'\n".to_string()
        } else if existing.lines().any(|l| l.trim_end() == "packages:") {
            existing.replacen("packages:\n", "packages:\n  - 'packages/*'\n", 1)
        } else {
            format!("packages:\n  - 'packages/*'\n{existing}")
        };
        std::fs::write(&path, body)?;
        return Ok("pnpm-workspace.yaml".into());
    }
    let indent = src
        .lines()
        .nth(1)
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .filter(|n| *n > 0)
        .unwrap_or(2);
    pj["workspaces"] = serde_json::json!(["packages/*"]);
    std::fs::write(
        &pj_path,
        format!("{}\n", crate::json::stringify_indent(&pj, indent)?),
    )?;
    Ok("package.json".into())
}

pub fn create(
    ws: &Workspace,
    template: &str,
    names: &[String],
    opts: &CreateOptions,
) -> Result<CreateReport> {
    if names.is_empty() {
        bail!("name the component(s) to create");
    }
    if let Some(scope) = opts.scope.as_deref() {
        crate::models::ensure_valid_scope_name(scope)?;
    }
    // a core env's template (Python, Rust, Java): written by bitx itself, no runtime - after the workspace envs' own
    // templates (an env's template of the same name is the one asked for), before the core aspects'
    let built_in = crate::core_templates::find(template).filter(|t| {
        opts.aspect
            .as_deref()
            .is_none_or(|a| a == crate::core_envs::env_id(t.toolchain))
    });
    let from_envs = sources(ws)?;
    if let Some(t) = built_in.filter(|_| from_envs.is_empty()) {
        return create_core(ws, t, names, opts);
    }
    let remote = crate::remote::Remote::new();
    let runtime = match crate::ui::runtime::generators() {
        Ok(r) => r,
        Err(_) if built_in.is_some() => return create_core(ws, built_in.unwrap(), names, opts),
        Err(e) => return Err(e),
    };
    // the template: from the configured envs first, else the core aspects (legacy getComponentTemplate)
    let mut source = json!({ "kind": "core" });
    let mut info = None;
    if !from_envs.is_empty() {
        let found = infos(&run_host(
            json!({ "mode": "list", "runtime": runtime, "sources": from_envs }),
        )?);
        if let Some(t) = found.into_iter().find(|t| {
            t.name == template
                && opts
                    .aspect
                    .as_deref()
                    .is_none_or(|a| aspect_matches(&t.aspect_id, a))
        }) {
            let src = from_envs
                .iter()
                .find(|s| {
                    s["envId"]
                        .as_str()
                        .is_some_and(|e| e.split('@').next() == Some(t.aspect_id.as_str()))
                })
                .cloned();
            source = src.unwrap_or(source);
            info = Some(t);
        }
    }
    if info.is_none() {
        if let Some(t) = built_in {
            return create_core(ws, t, names, opts);
        }
        let core = infos(&run_host(
            json!({ "mode": "list", "runtime": runtime, "sources": [{ "kind": "core" }] }),
        )?);
        info = core.into_iter().find(|t| {
            t.name == template
                && opts
                    .aspect
                    .as_deref()
                    .is_none_or(|a| aspect_matches(&t.aspect_id, a))
        });
    }
    let info = info.ok_or_else(|| {
        anyhow!(
            "template \"{template}\" was not found{}. {BIT} templates lists them",
            opts.aspect
                .as_deref()
                .map(|a| format!(" in {a}"))
                .unwrap_or_default()
        )
    })?;

    // the ids and where they go
    let default_scope = ws.default_scope()?;
    let mut planned: Vec<(ComponentId, String)> = Vec::new();
    let mut workspace_declared: Option<String> = None;
    for raw in names {
        let (scope, name) = split_scope(raw);
        let scope = scope
            .or_else(|| opts.scope.clone())
            .or_else(|| default_scope.clone())
            .ok_or_else(|| anyhow!("failed finding defaultScope: pass --scope"))?;
        let name = match &opts.namespace {
            Some(ns) => format!("{}/{name}", ns.trim_matches('/')),
            None => name,
        };
        if name == template {
            bail!("unable to create a component with the same name as the template \"{template}\", please use a different name");
        }
        let id = ComponentId { scope, name };
        // manifest mode: where the manifests' workspace globs pick it up
        let manifest_dir = if ws.is_manifest_mode() && opts.path.is_none() {
            crate::workspace::manifest::new_component_dir(
                &ws.root,
                ws.config()?.as_ref(),
                id.name.rsplit('/').next().unwrap_or(&id.name),
            )
        } else {
            None
        };
        // a manifest repo whose manifests list no package folder (a single-package repo: an app, a library): the new
        // component goes under packages/, which the repo's own manifest is made to list - its package manager installs
        // it as it does any workspace package, and the root package stays a component
        let manifest_dir = manifest_dir.or_else(|| {
            (ws.is_manifest_mode() && opts.path.is_none()).then(|| {
                format!(
                    "packages/{}",
                    id.name.rsplit('/').next().unwrap_or(&id.name)
                )
            })
        });
        if ws.is_manifest_mode()
            && opts.path.is_none()
            && workspace_declared.is_none()
            && crate::workspace::manifest::new_component_dir(&ws.root, ws.config()?.as_ref(), "x")
                .is_none()
        {
            workspace_declared = Some(declare_packages_workspace(&ws.root)?);
        }
        let dir = match manifest_dir {
            Some(d) => d,
            None => component_path(ws, &id, opts.path.as_deref(), names.len())?,
        };
        if !opts.force && ws.root.join(&dir).exists() {
            bail!("unable to create a component at \"{dir}\", this path already exists, please use \"--path\" to create the component in a different path");
        }
        planned.push((id, dir));
    }

    // the env the template sets (legacy getEnvIdFromTemplateWithId)
    let template_env = match (&info.env, source["kind"].as_str()) {
        (Some(e), _) if source["kind"] == "core" || !e.is_empty() => {
            Some(env_for_config(ws, e, &remote)?)
        }
        (None, Some("env")) => source["envId"].as_str().map(String::from),
        _ => None,
    };
    let job = json!({
        "mode": "generate",
        "runtime": runtime,
        "source": source,
        "template": template,
        "aspect": info.aspect_id,
        "envId": template_env,
        "components": planned.iter().map(|(id, _)| json!({ "scope": id.scope, "name": id.name })).collect::<Vec<_>>(),
    });
    let generated = run_host(job)?;
    let tpl = &generated["template"];

    let cfg = ws.config()?.unwrap_or(Value::Null);
    let mut created = Vec::new();
    let mut written: Vec<PathBuf> = Vec::new();
    let result = (|| -> Result<()> {
        for ((id, dir), out) in planned
            .iter()
            .zip(generated["components"].as_array().into_iter().flatten())
        {
            let base = ws.root.join(dir);
            written.push(base.clone());
            let files = out["files"].as_array().cloned().unwrap_or_default();
            for f in &files {
                let rel = f["relativePath"].as_str().unwrap_or_default();
                let path = base.join(rel);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, f["content"].as_str().unwrap_or_default())?;
            }
            let main = files
                .iter()
                .find(|f| f["isMain"].as_bool() == Some(true))
                .and_then(|f| f["relativePath"].as_str())
                .map(String::from);

            let added = crate::add::add(
                ws,
                &crate::add::AddOptions {
                    paths: vec![dir.clone()],
                    cwd: ws.root.clone(),
                    id: Some(id.name.clone()),
                    main,
                    scope: Some(id.scope.clone()),
                    ..Default::default()
                },
            )?;
            let root_dir = added
                .first()
                .map(|a| a.root_dir.clone())
                .unwrap_or_else(|| dir.clone());
            // manifest mode: components are packages, so it gets its own package.json (its package name, main
            // file, its name when the directory doesn't say it) - install writes its dependencies
            if ws.is_manifest_mode() && !base.join("package.json").exists() {
                let mut pj = Map::new();
                pj.insert(
                    "name".into(),
                    crate::deps::detect::component_package_name(id).into(),
                );
                if let Some(m) = added.first().map(|a| a.main_file.clone()) {
                    pj.insert("main".into(), m.into());
                }
                // the package name stands for the id; `bit.name` only when it can't (an ambiguous owner-less scope)
                let pkg = crate::deps::detect::component_package_name(id);
                // (discovery's view of the defaultScope: only one the user set)
                let ws_config = ws.config()?;
                let ws_default = crate::package_naming::explicit_default_scope(ws_config.as_ref());
                if crate::workspace::manifest::package_to_id(&pkg, ws_default)
                    != Some((id.scope.clone(), id.name.clone()))
                {
                    pj.insert("bit".into(), json!({ "name": id.name, "scope": id.scope }));
                }
                // (no dependency fields: the install that follows writes them from what the files import and what
                // the env says - React the env's peer, a test library a dev dependency; see manifest_deps)
                std::fs::write(
                    base.join("package.json"),
                    format!("{}\n", serde_json::to_string_pretty(&Value::Object(pj))?),
                )?;
            }

            // the config (legacy generateOneComponent): the template's, else its env
            let variant_env = crate::fs_version::WorkspaceContext::new(
                &ws.root,
                &ws.bitmap()?.entries,
                Some(&cfg),
            )
            .variant_env(id, &root_dir);
            let mut config: Option<Map<String, Value>> = out["config"].as_object().cloned();
            if config.is_none() && opts.env.is_none() {
                if let Some(env) = &template_env {
                    let bare = env.split('@').next().unwrap_or(env).to_string();
                    let key = if in_workspace(ws, &bare)? {
                        bare.clone()
                    } else {
                        env.clone()
                    };
                    config = Some(Map::from_iter([
                        (key, json!({})),
                        (ENVS_ASPECT.to_string(), json!({ "env": bare })),
                    ]));
                }
            }
            let from_template = config
                .as_ref()
                .and_then(|c| c.get(ENVS_ASPECT))
                .and_then(|e| e["env"].as_str())
                .map(String::from);
            if let (Some(c), Some(t_env), true) = (
                config.as_mut(),
                from_template.clone(),
                variant_env.is_some(),
            ) {
                // the variants set an env: the template's goes
                c.retain(|k, _| k.split('@').next() != Some(t_env.as_str()));
                if let Some(envs) = c.get_mut(ENVS_ASPECT).and_then(|e| e.as_object_mut()) {
                    envs.remove("env");
                    if envs.is_empty() {
                        c.remove(ENVS_ASPECT);
                    }
                }
            }
            if let Some(user_env) = &opts.env {
                let user_env = env_for_config(ws, user_env, &remote)?;
                let c = config.get_or_insert_with(Map::new);
                if let Some(t_env) = &from_template {
                    c.retain(|k, _| k.split('@').next() != Some(t_env.as_str()));
                }
                let bare = user_env.split('@').next().unwrap_or(&user_env).to_string();
                c.insert(user_env.clone(), json!({}));
                c.insert(ENVS_ASPECT.to_string(), json!({ "env": bare }));
            }
            if let Some(c) = config.filter(|c| !c.is_empty()) {
                let mut bitmap = ws.bitmap()?;
                if let Some(e) = bitmap.entries.iter_mut().find(|e| e.root_dir() == root_dir) {
                    e.value["config"] = Value::Object(c);
                }
                ws.write_bitmap(&bitmap)?;
            }
            let (env, env_set_by) = match (&opts.env, &from_template, &variant_env) {
                (Some(e), _, _) => (Some(e.clone()), "--env flag"),
                (None, Some(e), None) => (Some(e.clone()), "template"),
                (None, _, Some(e)) => (Some(e.clone()), "workspace variants"),
                _ => (
                    template_env
                        .as_ref()
                        .map(|e| e.split('@').next().unwrap_or(e).to_string()),
                    "<default>",
                ),
            };
            let package = crate::deps::detect::component_package_name(id);
            created.push(Created {
                id: id.to_string(),
                dir: root_dir,
                files: files.len(),
                env,
                env_set_by,
                package,
            });
        }
        Ok(())
    })();
    if let Err(e) = result {
        // like legacy: what this create wrote goes
        for d in &written {
            let _ = std::fs::remove_dir_all(d);
        }
        let ids: Vec<String> = planned.iter().map(|(_, d)| d.clone()).collect();
        if let Ok(mut bitmap) = ws.bitmap() {
            bitmap
                .entries
                .retain(|e| !ids.iter().any(|d| d == e.root_dir()));
            let _ = ws.write_bitmap(&bitmap);
        }
        return Err(e);
    }
    let dependencies = tpl["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str().map(String::from))
        .collect();
    Ok(CreateReport {
        created,
        dependencies,
        workspace_declared,
    })
}

/// `bitx create` from a core env's template: each component's files written as the repository writes its others,
/// registered with its language's tool (uv, Cargo, Maven or Gradle) and tracked (`bitx add`, in manifest and bitmap
/// mode alike); the workspace takes the language when it didn't yet.
fn create_core(
    ws: &Workspace,
    t: &crate::core_templates::CoreTemplate,
    names: &[String],
    opts: &CreateOptions,
) -> Result<CreateReport> {
    let default_scope = ws.default_scope()?;
    let env = crate::core_envs::env_id(t.toolchain);
    if opts
        .env
        .as_deref()
        .is_some_and(|e| e.split('@').next() != Some(env.as_str()))
    {
        bail!(
            "a {} component's env is {env}: --env doesn't apply to it",
            t.toolchain.language()
        );
    }
    // the workspace takes the language (Python and Java are opt-in: `languages` in workspace.jsonc)
    if !crate::toolchain::enabled(&ws.root, t.toolchain) {
        let file = ws.root.join(crate::workspace::WORKSPACE_JSONC);
        let src = std::fs::read_to_string(&file)?;
        let mut langs = crate::toolchain::languages(&ws.root).unwrap_or_default();
        langs.push(t.toolchain.name().to_string());
        std::fs::write(
            &file,
            crate::workspace::jsonc::set_value(
                &src,
                &["teambit.workspace/workspace", "languages"],
                &json!(langs),
            )?,
        )?;
    }
    let mut created = Vec::new();
    for raw in names {
        let (scope, name) = split_scope(raw);
        let scope = scope
            .or_else(|| opts.scope.clone())
            .or_else(|| default_scope.clone())
            .ok_or_else(|| anyhow!("failed finding defaultScope: pass --scope"))?;
        let name = match &opts.namespace {
            Some(ns) => format!("{}/{name}", ns.trim_matches('/')),
            None => name,
        };
        let id = ComponentId { scope, name };
        let n = crate::core_templates::Names::of(&id.name).in_scope(&id.scope);
        let dir = match opts.path.as_deref() {
            Some(_) => component_path(ws, &id, opts.path.as_deref(), names.len())?,
            None => crate::core_templates::preferred_dir(&ws.root, t.toolchain, &n.package)
                .map(Ok)
                .unwrap_or_else(|| component_path(ws, &id, None, names.len()))?,
        };
        if !opts.force && ws.root.join(&dir).exists() {
            bail!("unable to create a component at \"{dir}\", this path already exists, please use \"--path\" to create the component in a different path");
        }
        // (Java: the root build its modules build through, when the workspace has none yet)
        if t.toolchain == crate::toolchain::Toolchain::Java {
            let ws_name = ws
                .root
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| "workspace".into());
            crate::core_templates::ensure_java_root(&ws.root, &id.scope, &ws_name)?;
        }
        let files = crate::core_templates::files(&ws.root, t, &n, &dir);
        let base = ws.root.join(&dir);
        for (rel, content) in &files {
            let p = base.join(rel);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&p, content)?;
        }
        crate::core_templates::register(&ws.root, t.toolchain, &dir)?;
        let main = files.first().map(|(p, _)| p.clone());
        let added = crate::add::add(
            ws,
            &crate::add::AddOptions {
                paths: vec![dir.clone()],
                cwd: ws.root.clone(),
                id: Some(id.name.clone()),
                main,
                scope: Some(id.scope.clone()),
                ..Default::default()
            },
        );
        let added = match added {
            Ok(a) => a,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&base);
                return Err(e);
            }
        };
        let root_dir = added
            .first()
            .map(|a| a.root_dir.clone())
            .unwrap_or_else(|| dir.clone());
        created.push(Created {
            id: id.to_string(),
            dir: root_dir,
            files: files.len(),
            env: Some(env.clone()),
            env_set_by: "template",
            package: n.package.clone(),
        });
    }
    // (a core env's component registers with its language's tool: no npm workspace declared for it)
    Ok(CreateReport {
        created,
        dependencies: Vec::new(),
        workspace_declared: None,
    })
}

#[derive(Default)]
pub struct NewOptions {
    /// the aspect (env) that registers the starter
    pub aspect: Option<String>,
    pub default_scope: Option<String>,
    pub skip_git: bool,
    /// none of the starter's components
    pub empty: bool,
    /// in the current directory, not a new one
    pub current_dir: bool,
    /// the agent instructions file: claude, cursor, copilot (default AGENTS.md)
    pub agent: Option<String>,
    /// load the starter's aspect from this workspace (its installed, compiled package) instead of Bit's core
    pub load_from: Option<PathBuf>,
}

pub struct NewReport {
    pub path: PathBuf,
    pub forked: Vec<String>,
    pub created: Vec<String>,
    pub app_name: Option<String>,
}

/// legacy's package name for a fork target (refactorMultipleAndInstall): `@org/scope.name`, `@scope/name` without an owner
fn fork_package_name(id: &ComponentId) -> String {
    let name = id.name.replace('/', ".");
    let scope = id.scope.replacen('.', "/", 1);
    if scope.contains('/') {
        format!("@{scope}.{name}")
    } else {
        format!("@{scope}/{name}")
    }
}

/// legacy's variable/class replacement (shouldAvoidPackageNames): in `import … from '<pkg>'` lines only the part
/// before `from`, and the module unless it's a package
fn replace_avoiding_packages(text: &str, pairs: &[(String, String)]) -> String {
    text.split('\n')
        .map(|line| {
            if (line.starts_with("import ") || line.starts_with("export "))
                && line.contains(" from ")
            {
                let (rest, module) = line.split_once(" from ").unwrap();
                let module = if module.contains('@') {
                    module.to_string()
                } else {
                    crate::rename::replace_all(module, pairs)
                };
                format!("{} from {module}", crate::rename::replace_all(rest, pairs))
            } else {
                crate::rename::replace_all(line, pairs)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `bitx new <template> <name>` (legacy WorkspaceGenerator): a workspace from a starter - its files, git, the
/// workspace, agent instructions, the components it forks (renamed into the new scope, references between
/// them rewritten) and creates, then installed
/// `bitx new --load-from <workspace> --aspect <id>` (legacy findTemplateInOtherWorkspace): the starters of an aspect
/// of another workspace, from its package there (compiled, in that workspace's node_modules).
fn starters_in_workspace(dir: &std::path::Path, aspect: Option<&str>) -> Result<Value> {
    let aspect = aspect.ok_or_else(|| anyhow!("to load a template from a different workspace, please provide the aspect-id using --aspect flag"))?;
    if !dir.join(crate::workspace::WORKSPACE_JSONC).is_file() {
        bail!(
            "fatal: \"{}\" is not a valid Bit workspace, make sure the path is correct",
            dir.display()
        );
    }
    let main = crate::defender::env_main(&dir.join("node_modules"), aspect, "")
        .map_err(|why| anyhow!("the aspect {aspect} in {}: {why}", dir.display()))?;
    Ok(
        json!({ "kind": "env", "envId": aspect, "envMain": main, "starters": true, "componentId": installed_component_id(&dir.join("node_modules"), aspect) }),
    )
}

/// An env's starters from its package on the registry (`bitx new <starter> --env <env-id>[@version]`), installed for
/// it into ~/.bitx: legacy findWorkspaceTemplateInGlobalScope.
fn remote_env_starters(aspect: &str) -> Result<Value> {
    let (id, ver) = split_env(aspect);
    let project = crate::ui::runtime::generator_env(&id, &ver)
        .with_context(|| format!("loading the env {aspect} for its starters"))?;
    let nm = project.join("node_modules");
    let main = crate::defender::env_main(&nm, &id, "")
        .map_err(|why| anyhow!("the env {aspect}: {why}"))?;
    Ok(
        json!({ "kind": "env", "envId": aspect, "envMain": main, "starters": true, "componentId": installed_component_id(&nm, &id) }),
    )
}

/// The component id an installed env's package records (`componentId` in its package.json), with its version: the
/// id of the aspect component legacy hands the starter (`aspectComponent`)
fn installed_component_id(nm: &std::path::Path, id: &str) -> Option<String> {
    let pkg = crate::deps::detect::component_package_name(&ComponentId::parse_scoped(id).0);
    let pj: Value =
        serde_json::from_slice(&std::fs::read(nm.join(pkg).join("package.json")).ok()?).ok()?;
    let c = &pj["componentId"];
    let (scope, name) = (c["scope"].as_str()?, c["name"].as_str()?);
    Some(match c["version"].as_str().filter(|v| !v.is_empty()) {
        Some(v) => format!("{scope}/{name}@{v}"),
        None => format!("{scope}/{name}"),
    })
}

pub fn new_workspace(
    cwd: &std::path::Path,
    template: &str,
    name: &str,
    opts: &NewOptions,
) -> Result<NewReport> {
    if Workspace::find(cwd).is_ok() {
        bail!("Error: unable to generate a new workspace inside of an existing workspace");
    }
    let path = if opts.current_dir {
        cwd.to_path_buf()
    } else {
        cwd.join(name)
    };
    if !opts.current_dir && path.exists() {
        bail!(
            "unable to create a workspace at \"{}\", this path already exists",
            path.display()
        );
    }
    let source = match &opts.load_from {
        Some(dir) => starters_in_workspace(dir, opts.aspect.as_deref())?,
        None => json!({ "kind": "core-starters" }),
    };
    let runtime = crate::ui::runtime::generators()?;
    let mut job = json!({
        "mode": "starter",
        "runtime": runtime,
        "source": source,
        "template": template,
        "aspect": opts.aspect,
        "name": name,
        "defaultScope": opts.default_scope,
        "empty": opts.empty,
        "skipGit": opts.skip_git,
    });
    // legacy getWorkspaceTemplate: the core aspects' starters, else, with `--aspect`/`--env`, the env's own (imported
    // into its global scope and loaded there): the env installed for it, its starters() listed
    let starter = match run_host(job.clone()) {
        Err(e)
            if opts.load_from.is_none()
                && opts
                    .aspect
                    .as_deref()
                    .is_some_and(|a| !crate::env_policy::is_core_env(&split_env(a).0))
                && format!("{e:#}").contains(&format!("template \"{template}\" was not found")) =>
        {
            let aspect = opts.aspect.as_deref().unwrap_or_default();
            job["source"] = remote_env_starters(aspect)?;
            run_host(job)?
        }
        r => r?,
    };
    let generate = || -> Result<NewReport> {
        std::fs::create_dir_all(&path)?;
        if !opts.skip_git && !path.join(".git").exists() {
            crate::progress::phase("git init", 0);
            let st = std::process::Command::new("git")
                .arg("init")
                .current_dir(&path)
                .stdout(std::process::Stdio::null())
                .status()
                .context("running git init (or pass --skip-git)")?;
            anyhow::ensure!(st.success(), "git init failed");
        }
        crate::progress::phase("creating the workspace", 0);
        crate::workspace::init::init(
            &path,
            &crate::workspace::init::InitOptions {
                default_scope: opts.default_scope.clone(),
                name: Some(name.to_string()),
                bitmap: true,
                ..Default::default()
            },
        )?;
        for f in starter["files"].as_array().into_iter().flatten() {
            let p = path.join(f["relativePath"].as_str().unwrap_or_default());
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(p, f["content"].as_str().unwrap_or_default())?;
        }
        // legacy writeAgentInstructions with skipGitCheck: `bit new` always creates a fresh workspace
        crate::agents::write_agent_instructions(&path, opts.agent.as_deref(), true)?;
        // the Bit Cloud MCP server for agents (legacy writeDefaultMcpConfig), merged into a .mcp.json the starter has
        // (an unparsable one is left as it is: never fails the workspace)
        let _ = crate::agents::setup_cloud_mcp(crate::agents::CloudEditor::ClaudeCode, &path);
        let ws = Workspace::find(&path)?;
        let remote = crate::remote::Remote::new();
        if starter["import"].as_array().is_some_and(|a| !a.is_empty()) {
            bail!("the starter \"{template}\" imports components, which {BIT} new doesn't support yet");
        }
        // forks: envs first (the items without an env), as legacy sortComponentsToFork
        let mut forks: Vec<Value> = starter["fork"].as_array().cloned().unwrap_or_default();
        forks.sort_by_key(|f| f["env"].is_string());
        let mut forked: Vec<(ComponentId, ComponentId)> = Vec::new();
        crate::progress::phase(format!("forking {} components", forks.len()), forks.len());
        for f in &forks {
            let source = f["id"].as_str().unwrap_or_default();
            let fo = crate::fork::ForkOptions {
                scope: f["targetScope"].as_str().map(String::from),
                path: f["path"].as_str().map(String::from),
                refactor: false,
                preserve: false,
                no_link: false,
                env: f["env"].as_str().map(String::from),
                skip_config: false,
            };
            let r = crate::fork::fork(&ws, &remote, source, f["targetName"].as_str(), &fo)
                .with_context(|| format!("forking {source}"))?;
            if let Some(cfg) = f["config"].as_object() {
                let mut bitmap = ws.bitmap()?;
                if let Some(e) = bitmap.entries.iter_mut().find(|e| e.root_dir() == r.dir) {
                    let c = e
                        .value
                        .as_object_mut()
                        .unwrap()
                        .entry("config")
                        .or_insert_with(|| json!({}));
                    if let Some(c) = c.as_object_mut() {
                        c.extend(cfg.clone());
                    }
                }
                ws.write_bitmap(&bitmap)?;
            }
            forked.push((ComponentId::parse(source).0, r.target));
            crate::progress::tick();
        }
        if !forked.is_empty() {
            // references between the forked components (legacy refactorMultipleAndInstall): package names and
            // ids, then variable/class names where the name changed
            let mut pairs: Vec<(String, String)> = Vec::new();
            let mut names: Vec<(String, String)> = Vec::new();
            for (src, target) in &forked {
                pairs.push((
                    crate::deps::detect::component_package_name(src),
                    fork_package_name(target),
                ));
                pairs.push((src.to_string(), target.to_string()));
                if src.name != target.name {
                    let leaf = |n: &str| n.rsplit('/').next().unwrap_or(n).to_string();
                    names.extend(crate::rename::identifier_replacements(
                        &leaf(&src.name),
                        &leaf(&target.name),
                    ));
                }
            }
            let ignore = crate::workspace::files::WorkspaceIgnore::new(&ws.root, false)?;
            let bitmap = ws.bitmap()?;
            let root_dirs: Vec<String> = bitmap
                .entries
                .iter()
                .map(|e| e.root_dir().to_string())
                .collect();
            for dir in &root_dirs {
                let prefix = format!("{dir}/");
                let nested: Vec<String> = root_dirs
                    .iter()
                    .filter(|d| d.starts_with(&prefix))
                    .cloned()
                    .collect();
                for file in crate::workspace::files::component_files(&ignore, dir, &nested)? {
                    let Ok(text) = std::fs::read_to_string(&file.abs) else {
                        continue;
                    };
                    let mut out = crate::rename::replace_all(&text, &pairs);
                    if !names.is_empty() {
                        out = replace_avoiding_packages(&out, &names);
                    }
                    if out != text {
                        std::fs::write(&file.abs, out)?;
                    }
                }
            }
            // the originals' packages aren't dependencies of the workspace: the forks replace them
            let cfg_path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
            let mut src = std::fs::read_to_string(&cfg_path)?;
            for (orig, _) in &forked {
                let pkg = crate::deps::detect::component_package_name(orig);
                for field in ["dependencies", "devDependencies", "peerDependencies"] {
                    src = crate::workspace::jsonc::remove_key(
                        &src,
                        &[
                            "teambit.dependencies/dependency-resolver",
                            "policy",
                            field,
                            &pkg,
                        ],
                    )?
                    .0;
                }
            }
            // as legacy's config writer leaves it: the policy's fields sorted by name, the resolver's defaults
            // written out, a final newline
            let parsed = crate::workspace::jsonc::parse(&src)?;
            let dr = "teambit.dependencies/dependency-resolver";
            for field in ["dependencies", "devDependencies", "peerDependencies"] {
                let Some(entries) = parsed[dr]["policy"][field].as_object() else {
                    continue;
                };
                let mut sorted: Vec<(&String, &Value)> = entries.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(b.0));
                if sorted.iter().map(|(k, _)| *k).eq(entries.keys()) {
                    continue;
                }
                for (k, _) in &sorted {
                    src = crate::workspace::jsonc::remove_key(&src, &[dr, "policy", field, k])?.0;
                }
                for (k, v) in &sorted {
                    src = crate::workspace::jsonc::set_value(&src, &[dr, "policy", field, k], v)?;
                }
            }
            if parsed[dr].get("linkCoreAspects").is_none() {
                src = crate::workspace::jsonc::set_value(
                    &src,
                    &[dr, "linkCoreAspects"],
                    &Value::Bool(true),
                )?;
            }
            if !src.ends_with('\n') {
                src.push('\n');
            }
            crate::workspace::jsonc::parse(&src)?;
            std::fs::write(&cfg_path, src)?;
        }
        let mut created = Vec::new();
        for c in starter["create"].as_array().into_iter().flatten() {
            let tname = c["templateName"].as_str().unwrap_or_default();
            let cname = c["componentName"].as_str().unwrap_or_default().to_string();
            let co = CreateOptions {
                aspect: c["aspect"].as_str().map(String::from),
                env: c["env"].as_str().map(String::from),
                path: c["path"].as_str().map(String::from),
                scope: c["scope"].as_str().map(String::from),
                ..Default::default()
            };
            for x in create(&ws, tname, &[cname], &co)?.created {
                created.push(x.id);
            }
        }
        Ok(NewReport {
            path: path.clone(),
            forked: forked.iter().map(|(_, t)| t.to_string()).collect(),
            created,
            app_name: starter["appName"].as_str().map(String::from),
        })
    };
    match generate() {
        Ok(r) => Ok(r),
        Err(e) => {
            // like legacy: a failed generation leaves nothing behind
            if !opts.current_dir {
                let _ = std::fs::remove_dir_all(&path);
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_core_aspect_is_told_from_a_missing_component_package() {
        assert!(missing_core_aspect(
            "Cannot find package '@teambit/workspace' imported from /ws/node_modules/x.js"
        ));
        assert!(missing_core_aspect(
            "Error: Cannot find module '@teambit/react/dist/x'\nRequire stack:"
        ));
        assert!(!missing_core_aspect(
            "Cannot find package '@teambit/vite.vitest-tester' imported from /x.js"
        ));
        assert!(!missing_core_aspect(
            "Cannot find package 'react' imported from /x.js"
        ));
    }

    #[test]
    fn an_aspect_matches_with_or_without_its_version() {
        assert!(aspect_matches(
            "bitdev.react/react-env",
            "bitdev.react/react-env"
        ));
        assert!(aspect_matches(
            "bitdev.react/react-env",
            "bitdev.react/react-env@6.0.36"
        ));
        assert!(!aspect_matches(
            "teambit.react/react",
            "bitdev.react/react-env"
        ));
    }
}
