//! `bitx start --next`: bitx's own workspace UI. The app (ui/workspace-ui, built into the binary) reads plain JSON
//! from `/api/next/*`, answered from the same model the legacy UI's GraphQL reads; previews are the envs' own
//! servers, as in the legacy UI. Nothing is downloaded: no prebuilt @teambit/ui, no Bit runtime.

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use serde_json::{json, Value};

use super::model::{Comp, Snapshot};
use super::server::{self, Request, Response};
use super::{Event, Ui};

/// the app's files (relative path → content), embedded at build time from ui/workspace-ui/dist (empty when the
/// app wasn't built: `--next` then says so)
static ASSETS: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/workspace_ui_assets.rs"));

const COMPOSITIONS: &str = "teambit.compositions/compositions";
const DEPRECATION: &str = "teambit.component/deprecation";

/// whether this binary carries the app
pub fn available() -> bool {
    ASSETS.iter().any(|(p, _)| *p == "index.html")
}

fn asset(rel: &str) -> Option<Response> {
    let rel = rel.trim_start_matches('/');
    let (_, body) = ASSETS.iter().find(|(p, _)| *p == rel)?;
    let mut res = Response::new(200, server::content_type(rel), body.to_vec());
    // hashed bundle names never change; index.html always revalidates
    res = if rel.starts_with("assets/") { res.with_header("Cache-Control", "public, max-age=31536000, immutable") } else { res.with_header("Cache-Control", "no-cache") };
    Some(res)
}

/// the app's routes: its API and its files (a client-side route gets index.html); None: not the app's (previews)
pub fn http(ui: &Arc<Ui>, req: &Request) -> Option<Response> {
    let _ = ROOT.set(ui.model.ws.root.clone());
    let p = req.path.as_str();
    // previews, and the GraphQL legacy's preview runtime asks its host (the component's aspects, to wrap a
    // composition in their providers) until bitx has its own preview runtime
    if p.starts_with("/preview/") || p.starts_with("/_hmr/") || p.starts_with("/__bitx/") || p == "/graphql" {
        return None;
    }
    if let Some(api) = p.strip_prefix("/api/next/") {
        if req.method != "GET" && req.method != "HEAD" && !write_allowed(req) {
            return Some(Response::new(403, "application/json", json!({ "error": "not from this workspace's UI" }).to_string()));
        }
        let snap = ui.model.snapshot();
        let q = |k: &str| server::query_param(&req.query, k).unwrap_or_default();
        return Some(match api {
            "workspace" => Response::json(&workspace(ui, &snap)),
            "me" => Response::json(&me()),
            "components" => {
                let deps = dependents_map(&snap);
                // with what a gallery card renders: the preview server and the first composition
                Response::json(&Value::Array(
                    snap.comps
                        .iter()
                        .map(|c| {
                            let mut v = summary_with(&snap, c, Some(&deps), Some(&ui.model.ws.root));
                            let o = v.as_object_mut().unwrap();
                            o.insert("preview".into(), json!(preview_of(ui, c)));
                            o.insert("composition".into(), compositions_of(c).first().map(|x| x["identifier"].clone()).unwrap_or(Value::Null));
                            o.insert("description".into(), json!(description(c)));
                            v
                        })
                        .collect(),
                ))
            }
            "component" => match ui.model.component(&snap, &q("id")) {
                Some(c) => Response::json(&component(ui, &snap, &c)),
                None => Response::new(404, "application/json", json!({ "error": format!("no component {}", q("id")) }).to_string()),
            },
            // (sandboxed, never sniffed: a component's SVG or HTML opened from here can't run as the app)
            "file" => match ui.model.component(&snap, &q("id")).and_then(|c| c.read_file(&ui.model.ws, &q("path"))) {
                Some(body) => Response::new(200, server::content_type(&q("path")), body)
                    .with_header("Cache-Control", "no-store")
                    .with_header("Content-Security-Policy", "sandbox")
                    .with_header("X-Content-Type-Options", "nosniff"),
                None => Response::not_found(),
            },
            "graph" => Response::json(&graph(ui, &snap, &q("id"))),
            "units-graph" => Response::json(&units_graph(&snap)),
            "api" => match ui.model.component(&snap, &q("id")) {
                Some(c) => Response::json(&api_of(ui, &c)),
                None => Response::not_found(),
            },
            "contract" => match ui.model.component(&snap, &q("id")) {
                Some(c) => Response::json(&contract(ui, &snap, &c)),
                None => Response::not_found(),
            },
            "base-preview" => match ui.model.component(&snap, &q("id")) {
                Some(c) => Response::json(&base_preview(ui, &snap, &c)),
                None => Response::not_found(),
            },
            "diff" => match ui.model.component(&snap, &q("id")) {
                Some(c) => Response::json(&file_diffs(ui, &snap, &c)),
                None => Response::not_found(),
            },
            "changes" => Response::json(&changes(ui, &snap)),
            "impact" => Response::json(&impact(ui, &snap)),
            // every version from the head back: tags and snaps with their message, author and date (newest first)
            "history" => match ui.model.component(&snap, &q("id")) {
                Some(c) => {
                    let args = serde_json::Map::new();
                    let head = snap.head_of(&c);
                    let mut entries: Vec<Value> = super::schema::logs(ui, &c, head.clone(), &args)
                        .into_iter()
                        .filter(|e| e["message"] != "<no-data-available>")
                        .map(|e| json!({ "hash": e["hash"], "tag": e["tag"], "message": e["message"], "username": e["username"], "displayName": e["displayName"], "profileImage": e["profileImage"], "date": e["date"], "parents": e["parents"] }))
                        .collect();
                    // tags whose version objects aren't in the local scope (never imported): known, not detailed
                    let seen: std::collections::HashSet<String> = entries.iter().filter_map(|e| e["hash"].as_str().map(String::from)).collect();
                    let mut rest: Vec<(String, String)> = c.model.as_ref().map(|m| m.tags()).unwrap_or_default().into_iter().filter(|(_, h)| !seen.contains(h)).collect();
                    rest.sort_by(|a, b| crate::semver::Semver::parse(&b.0).cmp(&crate::semver::Semver::parse(&a.0)));
                    // their message, author and date from the component's scope (legacy's UI shows them too)
                    let remote = if rest.is_empty() { HashMap::new() } else { remote_logs(&c.id, head.as_deref().unwrap_or_default()) };
                    entries.extend(rest.into_iter().map(|(tag, hash)| match remote.get(&hash) {
                        Some(l) => json!({ "hash": hash, "tag": tag, "message": l["message"], "username": l["username"], "displayName": null, "profileImage": null, "date": l["date"], "parents": [], "remote": true }),
                        None => json!({ "hash": hash, "tag": tag, "message": "", "username": "", "displayName": null, "profileImage": null, "date": null, "parents": [], "remote": true }),
                    }));
                    // newest first, by date where known (a remote entry's date fills its place)
                    entries.sort_by(|a, b| date_ms(b).cmp(&date_ms(a)));
                    Response::json(&json!({ "head": head, "current": c.version, "entries": entries }))
                }
                None => Response::not_found(),
            },
            // the workspace's scopes as bit.cloud styles them (icon, colours); none offline
            "scopes" => {
                let mut ids: Vec<String> = snap.comps.iter().map(|c| c.id.scope.clone()).collect();
                ids.sort();
                ids.dedup();
                Response::json(&ui.cloud.scopes(&ids))
            }
            "type" => match ui.model.component(&snap, &q("id")) {
                Some(c) => Response::json(&type_decl(ui, &snap, &c, &q("name"))),
                None => Response::not_found(),
            },
            // a starter README.md the app wrote from what bitx knows of the unit; never over an existing one
            "readme" if req.method == "POST" => {
                let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                match ui.model.component(&snap, body["id"].as_str().unwrap_or_default()) {
                    Some(c) => match add_readme(ui, &c, body["content"].as_str().unwrap_or_default()) {
                        Ok(path) => Response::json(&json!({ "path": path })),
                        Err(e) => Response::new(409, "application/json", json!({ "error": format!("{e:#}") }).to_string()),
                    },
                    None => Response::not_found(),
                }
            }
            "check" if req.method == "POST" => {
                let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                let ids: Vec<String> = body["ids"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
                Response::json(&check(ui, body["task"].as_str().unwrap_or_default(), &ids))
            }
            _ => Response::not_found(),
        });
    }
    if p.starts_with("/api/") {
        return None;
    }
    if !matches!(req.method.as_str(), "GET" | "HEAD") {
        return Some(Response::not_found());
    }
    Some(match asset(p) {
        Some(r) => r,
        // a missing bundle file is missing; any other path is the app's route - a code file's included
        // (`/u/<id>/code/index.ts`, `…/logo.png`): its last segment's dot doesn't make it a file of ours
        None if p.starts_with("/assets/") => Response::not_found(),
        None => asset("index.html").unwrap_or_else(Response::not_found),
    })
}

/// who's logged in to bit.cloud (null: nobody), asked once every 10 minutes - a login or logout shows up then
fn me() -> Value {
    static ME: std::sync::Mutex<Option<(std::time::Instant, Value)>> = std::sync::Mutex::new(None);
    let mut cached = ME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, v)) = cached.as_ref() {
        if at.elapsed() < Duration::from_secs(600) {
            return v.clone();
        }
    }
    let v = crate::account::me().unwrap_or(Value::Null);
    *cached = Some((std::time::Instant::now(), v.clone()));
    v
}

fn workspace(ui: &Ui, snap: &Snapshot) -> Value {
    let lane = ui.model.ws.bitmap().ok().and_then(|b| b.lane_id());
    json!({
        "name": snap.name,
        "icon": snap.icon,
        "scope": snap.scope_name,
        "lane": lane,
        "components": snap.comps.len(),
    })
}

/// the language a component is written in, by its main file
fn language(main_file: &str) -> &'static str {
    match main_file.rsplit('.').next().unwrap_or("") {
        "ts" | "tsx" | "mts" | "cts" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "rs" => "rust",
        "java" => "java",
        "go" => "go",
        "mdx" | "md" => "mdx",
        "vue" => "vue",
        "svelte" => "svelte",
        _ => "other",
    }
}

/// the workspace root (crates' path dependencies are read from it)
static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// a workspace unit's package name → its `scope/name`
fn packages(snap: &Snapshot) -> HashMap<String, String> {
    snap.comps.iter().filter(|c| !c.report.package_name.is_empty()).map(|c| (c.report.package_name.clone(), c.key())).collect()
}

/// the workspace unit a dependency points at: by its component id, else by its package name (a manifest-mode
/// workspace's dependencies are packages)
fn dep_target(d: &Value, snap: &Snapshot, pkgs: &HashMap<String, String>) -> Option<String> {
    if let Some(k) = dep_key(d).filter(|k| snap.find(k).is_some()) {
        return Some(k);
    }
    let name = d["packageName"].as_str().or(d["id"].as_str())?;
    pkgs.get(name).cloned()
}

/// a unit's dependencies on other workspace units, with their lifecycle: what its recorded dependencies name
/// (by component id or package name), plus what status detected in its files - every language's (a Rust crate's
/// Cargo dependencies, a Python project's imports), which the recorded dependencies don't carry
fn unit_deps(c: &Comp, snap: &Snapshot, pkgs: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for d in &c.report.dependencies {
        if let Some(t) = dep_target(d, snap, pkgs).filter(|t| *t != c.key()) {
            if !out.iter().any(|(k, _)| *k == t) {
                out.push((t, d["lifecycle"].as_str().unwrap_or("runtime").to_string()));
            }
        }
    }
    // a crate's path dependencies on the workspace's other crates
    if let Some(dir) = c.root_dir.as_deref() {
        for dep_dir in crate::cargo::path_dep_dirs(&ROOT.get().cloned().unwrap_or_default(), dir) {
            if let Some(t) = snap.comps.iter().find(|o| o.root_dir.as_deref() == Some(dep_dir.as_str())).map(|o| o.key()) {
                if t != c.key() && !out.iter().any(|(k, _)| *k == t) {
                    out.push((t, "runtime".to_string()));
                }
            }
        }
    }
    for id in snap.status.get(&c.key()).map(|s| s.fs_component_deps.as_slice()).unwrap_or_default() {
        let t = format!("{}/{}", id.scope, id.name);
        if t != c.key() && snap.find(&t).is_some() && !out.iter().any(|(k, _)| *k == t) {
            out.push((t, "runtime".to_string()));
        }
    }
    out
}

/// workspace component → the workspace components that depend on it
fn dependents_map(snap: &Snapshot) -> HashMap<String, Vec<String>> {
    let pkgs = packages(snap);
    let mut m: HashMap<String, Vec<String>> = HashMap::new();
    for o in &snap.comps {
        for (t, _) in unit_deps(o, snap, &pkgs) {
            let v = m.entry(t).or_default();
            if !v.contains(&o.key()) {
                v.push(o.key());
            }
        }
    }
    m
}

/// a dependency's `scope/name` when it's a component
fn dep_key(d: &Value) -> Option<String> {
    let o = d["componentId"].as_object()?;
    Some(format!("{}/{}", o.get("scope")?.as_str()?, o.get("name")?.as_str()?))
}

/// app, env, aspect, hook, ui component, service or library: an app file, an env definition, an aspect env, a hook's
/// name, compositions or a React .tsx main file say so; else the manifest's evidence
fn kind(ws_root: &std::path::Path, c: &Comp, importers: usize) -> &'static str {
    let app_file = c.report.files.iter().any(|f| f.ends_with(".bit-app.ts") || f.ends_with(".app-root.ts") || f.contains(".react-app.") || f.contains(".node-app.") || f.contains(".app-root."));
    if app_file {
        return crate::units::APP;
    }
    // an env component: its env definition file
    if c.report.files.iter().any(|f| f.ends_with(".bit-env.ts") || f.ends_with(".bit-env.tsx") || f == "env.jsonc" || f.ends_with("/env.jsonc")) {
        return "env";
    }
    if c.report.env.as_deref().is_some_and(|e| e.contains("/aspect") || e.contains("envs/aspect")) {
        return "aspect";
    }
    // a hook: named for it (`use-accounts`, `hooks/…`)
    let last = c.id.name.rsplit('/').next().unwrap_or_default();
    if last.starts_with("use-") || (c.id.name.split('/').any(|s| s == "hooks") && last.starts_with("use")) {
        return "hook";
    }
    // a UI component: rendered in compositions, or a React env's with a .tsx source file (its main file is often an
    // index.ts re-exporting it)
    let react = c.report.env.as_deref().is_some_and(|e| e.contains("react") && !e.contains("react-native-env"));
    let tsx = |f: &String| f.ends_with(".tsx") && ![".composition.", ".compositions.", ".spec.", ".test.", ".docs.", ".stories."].iter().any(|x| f.contains(x));
    if !compositions_of(c).is_empty() || (react && c.report.files.iter().any(tsx)) {
        return "ui component";
    }
    let js = matches!(language(&c.main_file), "typescript" | "javascript");
    let detected = c.root_dir.as_ref().and_then(|dir| crate::units::detect_kind(&ws_root.join(dir), dir, importers).kind);
    match detected {
        // a JS/TS Bit component with no UI: Bit's "module" (`bit create module`); "library" stays the name of a
        // crate's, a Python or Java package's unit
        None | Some(crate::units::LIBRARY) if js && c.report.env.is_some() => MODULE,
        Some(k) => k,
        None => crate::units::LIBRARY,
    }
}

const MODULE: &str = "module";

fn change_kind(c: &Comp, st: Option<&crate::status::ComponentStatus>) -> Option<&'static str> {
    let st = st?;
    if !(c.modified || st.is_new) {
        return None;
    }
    if st.is_new || !st.file_changes.is_empty() {
        return Some("code");
    }
    // dependency lists and the dependency policy's overrides
    let deps = |r: &String| r.split(':').next().is_some_and(|k| k.trim().ends_with("ependencies") || k.trim() == "overrides");
    Some(if !st.modified_reasons.is_empty() && st.modified_reasons.iter().all(deps) { "deps" } else { "config" })
}

/// what the list shows for a component (`deps`: who uses it; `root`: the workspace, for its kind)
fn summary_with(snap: &Snapshot, c: &Comp, deps: Option<&HashMap<String, Vec<String>>>, root: Option<&std::path::Path>) -> Value {
    let key = c.key();
    let st = snap.status.get(&key);
    let mut issues: Vec<String> = Vec::new();
    if let Some(s) = st {
        if let Some(e) = &s.env_not_loaded {
            issues.push(format!("env {e} isn't installed"));
        }
        if s.main_file_missing {
            issues.push("main file missing".into());
        }
        if !s.circular_with.is_empty() {
            issues.push(format!("circular with {}", s.circular_with.join(", ")));
        }
        if !s.removed_deps.is_empty() {
            issues.push(format!("depends on deleted {}", s.removed_deps.join(", ")));
        }
        if s.missing_dir || s.no_files {
            issues.push("files missing".into());
        }
    }
    json!({
        "id": key,
        "scope": c.id.scope,
        "name": c.id.name,
        "version": c.version,
        "env": c.report.env,
        "envIcon": c.data("teambit.envs/envs")["icon"].as_str().filter(|s| !s.is_empty()),
        "language": language(&c.main_file),
        "packageName": c.report.package_name,
        "mainFile": c.main_file,
        // its folder, workspace-relative: tools' output names files by path, and the app maps a path back to its unit
        "dir": c.root_dir,
        "deprecated": c.config(DEPRECATION)["deprecate"].as_bool().unwrap_or(false),
        "usedBy": deps.and_then(|d| d.get(&key)).map(|v| v.len()).unwrap_or(0),
        "kind": root.map(|r| kind(r, c, deps.and_then(|d| d.get(&key)).map(|v| v.len()).unwrap_or(0))).unwrap_or(crate::units::LIBRARY),
        "status": {
            "new": st.is_some_and(|s| s.is_new),
            "modified": c.modified,
            "staged": snap.staged.get(&key).map(|v| v.len()).unwrap_or(0),
            "outdated": st.and_then(|s| s.outdated_to.clone()),
            "issues": issues,
            // what differs besides files (dependencies, config, env, main file)
            "reasons": st.map(|s| s.modified_reasons.clone()).unwrap_or_default(),
            "files": st.map(|s| s.file_changes.len()).unwrap_or(0),
            // a code change, only dependency versions, or other config (env, main file, aspects)
            "change": change_kind(c, st),
        },
    })
}

/// the docs' `description` (as the legacy UI shows it)
fn description(c: &Comp) -> String {
    c.data("teambit.docs/docs")["doc"]["props"].as_array().and_then(|p| p.iter().find(|x| x["name"] == "description")).and_then(|x| x["value"].as_str()).unwrap_or_default().to_string()
}

/// a component's compositions, as its env's preview runtime names them
fn compositions_of(c: &Comp) -> Vec<Value> {
    c.data(COMPOSITIONS)["compositions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            let id = x["identifier"].as_str().unwrap_or_default();
            let name = x["displayName"].as_str().filter(|d| !d.is_empty()).map(String::from).unwrap_or_else(|| humanize(id));
            json!({ "identifier": id, "name": name, "file": x["filepath"] })
        })
        .collect()
}

/// the env's running dev server (a stored version has none, as in the legacy UI); only for what a browser
/// renders - a Rust crate or Python package on a node env has no preview, its README is its overview
fn preview_of(ui: &Ui, c: &Comp) -> Option<String> {
    let renders = matches!(language(&c.main_file), "typescript" | "javascript" | "mdx" | "vue" | "svelte");
    c.root_dir.as_ref()?;
    if !renders {
        return None;
    }
    // the env id as the preview plan keys it (with its version), as the legacy UI asks
    let env = c.report.env.clone().or_else(|| c.data("teambit.envs/envs")["id"].as_str().map(String::from))?;
    ui.dev_server_for(&env).map(|main| ui.preview_url(&main))
}

/// a component's page: the summary, its files, dependencies, compositions, preview and history
fn component(ui: &Ui, snap: &Snapshot, c: &Comp) -> Value {
    let deps = dependents_map(snap);
    let pkgs = packages(snap);
    let mut v = summary_with(snap, c, Some(&deps), Some(&ui.model.ws.root));
    let compositions = compositions_of(c);
    let preview = preview_of(ui, c);
    let history: Vec<Value> = c
        .model
        .as_ref()
        .map(|m| {
            let mut tags: Vec<(String, String)> = m.tags();
            tags.sort_by(|a, b| crate::semver::Semver::parse(&b.0).cmp(&crate::semver::Semver::parse(&a.0)));
            tags.into_iter().map(|(tag, hash)| json!({ "tag": tag, "hash": hash })).collect()
        })
        .unwrap_or_default();
    let dependencies: Vec<Value> = c
        .report
        .dependencies
        .iter()
        .map(|d| {
            let id = dep_target(d, snap, &pkgs).or_else(|| d["componentId"].as_object().map(|o| format!("{}/{}", o["scope"].as_str().unwrap_or_default(), o["name"].as_str().unwrap_or_default())));
            json!({
                "id": d["id"].as_str().or(d["packageName"].as_str()),
                "component": id,
                "packageName": d["packageName"],
                "version": d["version"],
                "lifecycle": d["lifecycle"],
                "type": d["__type"],
            })
        })
        .collect();
    let mut dependencies = dependencies;
    for (t, l) in unit_deps(c, snap, &pkgs) {
        if !dependencies.iter().any(|d| d["component"].as_str() == Some(t.as_str())) {
            let version = snap.find(&t).map(|u| u.version.clone()).unwrap_or_default();
            dependencies.push(json!({ "id": t, "component": t, "packageName": Value::Null, "version": version, "lifecycle": l, "type": "component" }));
        }
    }
    let dependents: Vec<String> = deps.get(&c.key()).cloned().unwrap_or_default();
    let readme = c.report.files.iter().find(|f| f.eq_ignore_ascii_case("README.md") || f.eq_ignore_ascii_case("readme.mdx")).cloned();
    let obj = v.as_object_mut().unwrap();
    obj.insert("files".into(), json!(c.report.files));
    obj.insert("devFiles".into(), json!(c.report.dev_files.iter().map(|(a, fs)| json!({ "aspect": a, "files": fs })).collect::<Vec<_>>()));
    obj.insert("dependencies".into(), Value::Array(dependencies));
    obj.insert("dependents".into(), json!(dependents));
    obj.insert("compositions".into(), Value::Array(compositions));
    obj.insert("preview".into(), json!(preview));
    // (false right after start: no preview server is known before the previews are planned)
    obj.insert("previewsPlanned".into(), json!(ui.previews.get().is_some()));
    obj.insert("readme".into(), json!(readme));
    obj.insert("history".into(), Value::Array(history));
    obj.insert("aspects".into(), json!(c.report.aspects.iter().filter_map(|a| a["id"].as_str()).collect::<Vec<_>>()));
    v
}

/// `basicButton` / `BasicButton` → "Basic button"
fn humanize(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            out.push(' ');
            out.extend(ch.to_lowercase());
        } else if i == 0 {
            out.extend(ch.to_uppercase());
        } else {
            out.push(if ch == '_' || ch == '-' { ' ' } else { ch });
        }
    }
    out
}

/// the dependency graph around a component (or the whole workspace): nodes and edges, workspace components marked
fn graph(ui: &Ui, snap: &Snapshot, id: &str) -> Value {
    let remote = ui.model.ws.remote();
    let seeds: Vec<String> = if id.is_empty() { snap.comps.iter().map(|c| c.key()).collect() } else { vec![id.to_string()] };
    let mut nodes = std::collections::BTreeSet::new();
    let mut edges = std::collections::BTreeSet::new();
    for seed in &seeds {
        let Ok(g) = crate::comp_graph::DepsGraph::build(&ui.model.ws, &remote, seed, false) else { continue };
        nodes.insert(g.root.clone());
        for (s, ts) in g.edges {
            nodes.insert(s.clone());
            for (t, kind) in ts {
                nodes.insert(t.clone());
                edges.insert((s.clone(), t, kind));
            }
        }
    }
    let in_ws = |n: &str| snap.find(n.split('@').next().unwrap_or(n)).is_some();
    json!({
        "nodes": nodes.iter().map(|n| json!({ "id": n, "workspace": in_ws(n) })).collect::<Vec<_>>(),
        "edges": edges.iter().map(|(s, t, k)| json!({ "source": s, "target": t, "kind": k })).collect::<Vec<_>>(),
    })
}


/// every workspace unit and the dependency edges between them (local: no remote graph)
fn units_graph(snap: &Snapshot) -> Value {
    let pkgs = packages(snap);
    let edges: Vec<Value> = snap.comps.iter().flat_map(|c| unit_deps(c, snap, &pkgs).into_iter().map(move |(t, l)| json!({ "source": c.key(), "target": t, "lifecycle": l }))).collect();
    json!({ "edges": edges })
}

/// the component's public API as written (`bitx api`)
fn api_of(ui: &Ui, c: &Comp) -> Value {
    let api = match &c.root_dir {
        Some(dir) => crate::api::package_api(&c.key(), &ui.model.ws.root.join(dir), &c.main_file),
        None => {
            let Some(v) = stored_version(ui, c, &c.version) else { return json!({ "items": [] }) };
            let Ok(repo) = crate::repo::Repository::open(&ui.model.ws.scope_path) else { return json!({ "items": [] }) };
            crate::api::version_api(&repo, &c.key(), &v).unwrap_or_default()
        }
    };
    json!({
        "mainFile": api.main_file,
        // (members and docs: the API tab lists a class's methods one by one, each with what its comment says)
        "items": api.items.iter().map(|i| json!({
            "name": i.name, "kind": i.kind, "signature": i.signature, "summary": i.summary, "file": i.file, "typeOnly": i.type_only,
            "doc": i.doc, "release": i.release, "value": i.value,
            "members": i.members.iter().map(|m| json!({ "name": m.name, "kind": m.kind, "signature": m.signature, "static": m.is_static, "internal": m.internal, "from": m.from, "release": m.release, "doc": m.doc, "value": m.value })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "problems": api.problems,
    })
}

/// where a type a signature names comes from: its declaration in the unit's files (exported or not), else
/// the import that brings it in (and the workspace unit behind that package)
fn type_decl(ui: &Ui, snap: &Snapshot, c: &Comp, name: &str) -> Value {
    if name.is_empty() || !name.chars().all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$') {
        return json!({ "found": false });
    }
    let code = |f: &str| [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs"].iter().any(|e| f.ends_with(e));
    let files: Vec<(String, String)> = c.report.files.iter().filter(|f| code(f)).filter_map(|f| c.read_file(&ui.model.ws, f).map(|b| (f.clone(), String::from_utf8_lossy(&b).into_owned()))).collect();
    for (f, text) in &files {
        if let Some((line, decl)) = find_decl(text, name) {
            return json!({ "found": true, "file": f, "line": line, "text": decl });
        }
    }
    for (f, text) in &files {
        if let Some(spec) = find_import(text, name) {
            let pkgs = packages(snap);
            let unit = pkgs.get(&spec).cloned().or_else(|| pkgs.iter().find(|(p, _)| spec.starts_with(&format!("{p}/"))).map(|(_, id)| id.clone()));
            return json!({ "found": false, "from": spec, "unit": unit, "file": f });
        }
    }
    json!({ "found": false })
}

/// `[export] [declare] type|interface|class|enum|function Name` and its body (balanced), at most 300 lines
fn find_decl(text: &str, name: &str) -> Option<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        let mut t = l.trim_start();
        for pre in ["export ", "declare ", "default ", "abstract "] {
            t = t.strip_prefix(pre).map(str::trim_start).unwrap_or(t);
        }
        let Some((kw, rest)) = ["type ", "interface ", "class ", "enum ", "function "].iter().find_map(|k| t.strip_prefix(k).map(|r| (*k, r))) else { continue };
        let ident: String = rest.trim_start().chars().take_while(|ch| ch.is_alphanumeric() || *ch == '_' || *ch == '$').collect();
        if ident != name {
            continue;
        }
        let braced = kw != "type ";
        let (mut depth, mut opened, mut out) = (0i32, false, Vec::new());
        for (j, l) in lines.iter().enumerate().skip(i).take(300) {
            out.push(*l);
            for ch in l.chars() {
                match ch {
                    '{' | '(' | '[' => {
                        depth += 1;
                        opened |= ch == '{';
                    }
                    '}' | ')' | ']' => depth -= 1,
                    _ => {}
                }
            }
            let end = l.trim_end();
            let next_continues = lines.get(j + 1).map(|n| { let n = n.trim_start(); n.starts_with('|') || n.starts_with('&') || n.starts_with('=') }).unwrap_or(false);
            if depth <= 0 && ((braced && opened) || (!braced && (end.ends_with(';') || !next_continues) && !end.ends_with('=') && !end.ends_with('|') && !end.ends_with('&'))) {
                break;
            }
        }
        return Some((i + 1, out.join("\n")));
    }
    None
}

/// the module an `import { Name } from '…'` (or `import Name from '…'`) brings `name` from
fn find_import(text: &str, name: &str) -> Option<String> {
    let mut rest = text;
    while let Some(at) = rest.find("import ") {
        let stmt = &rest[at..];
        let from = stmt.find(" from ")?;
        let head = &stmt[7..from];
        let after = stmt[from + 6..].trim_start();
        let quote = after.chars().next()?;
        let spec: String = after[1..].chars().take_while(|ch| *ch != quote).collect();
        let words = head.split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$'));
        if words.clone().any(|w| w == name) {
            return Some(spec);
        }
        rest = &stmt[from + 6..];
    }
    None
}

fn stored_version(ui: &Ui, c: &Comp, version: &str) -> Option<crate::models::Version> {
    let repo = crate::repo::Repository::open(&ui.model.ws.scope_path).ok()?;
    let hash = c.model.as_ref()?.resolve(version)?;
    crate::models::Version::load(&repo, &hash).ok().flatten()
}

/// What Review compares a unit with: its last exported version when it has snaps not exported yet - a snap doesn't
/// end a review, an export does - else the version it's on. None: nothing to compare with (new, never exported).
fn review_base(ui: &Ui, snap: &Snapshot, c: &Comp) -> Option<(String, crate::models::Version)> {
    let repo = crate::repo::Repository::open(&ui.model.ws.scope_path).ok()?;
    let model = c.model.as_ref()?;
    if let Some(oldest) = snap.staged.get(&c.key()).and_then(|v| v.first()) {
        if let Some(first) = model.resolve(oldest).and_then(|h| crate::models::Version::load(&repo, &h).ok().flatten()) {
            // the first local snap's parent is what was exported last; no parent: never exported
            let parent = first.parents().into_iter().next()?;
            if let Some(v) = crate::models::Version::load(&repo, &parent).ok().flatten() {
                return Some((model.display_version(&parent), v));
            }
        }
    }
    let hash = model.resolve(&c.version)?;
    crate::models::Version::load(&repo, &hash).ok().flatten().map(|v| (c.version.clone(), v))
}

/// Where Bit Cloud serves the review base's built preview (its build's preview artifacts, on Bit's preview host),
/// for Review to show it beside the working tree's live one: `{ version, url, env }`, or `{ version?, reason }`
/// when there's none (a new unit, a base never exported, no built preview, bit.cloud off or unreachable). Answers
/// are kept per version; a failure is asked again next time.
fn base_preview(ui: &Ui, snap: &Snapshot, c: &Comp) -> Value {
    static ANSWERS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Value>>> = std::sync::OnceLock::new();
    let Some((version, _)) = review_base(ui, snap, c) else { return json!({ "reason": "new" }) };
    if c.id.scope.is_empty() {
        return json!({ "version": version, "reason": "never exported" });
    }
    let at = format!("{}@{version}", c.key());
    let cache = ANSWERS.get_or_init(Default::default);
    if let Some(v) = cache.lock().unwrap().get(&at) {
        return v.clone();
    }
    let q = "query BASE_PREVIEW($scope: String!, $id: String!) { getHost(id: $scope) { get(id: $id) { server { env url } } } }";
    // (Review waits on it: bit.cloud not answering is a reason shown, not a page stuck)
    match crate::remote::symphony_within(q, json!({ "scope": c.id.scope, "id": at }), Some(std::time::Duration::from_secs(15))) {
        Ok(d) => {
            let server = &d["getHost"]["get"]["server"];
            // its page on bit.cloud, where a logged-in browser sees it whatever the scope's visibility
            let cfg = crate::global_config::GlobalConfig::load();
            let page = c.id.scope.split_once('.').map(|(owner, scope)| format!("https://{}/{owner}/{scope}/{}/~compositions?version={version}", cfg.cloud_domain(), c.id.name));
            let v = match server["url"].as_str().filter(|u| u.starts_with("https://")) {
                // the preview host serves a private scope's previews only with a login an iframe here doesn't have:
                // asked once without one, so Review says so instead of framing bit.cloud's "not found"
                Some(url) => {
                    let agent: crate::platform::HttpAgent = crate::platform::http_agent("ui", |c| c.timeout_global(Some(std::time::Duration::from_secs(10))));
                    match agent.get(url).call() {
                        Ok(_) => json!({ "version": version, "url": url, "env": server["env"], "open": true, "page": page }),
                        // (the host's answer: private to this page)
                        Err(ureq::Error::StatusCode(_)) => json!({ "version": version, "url": url, "env": server["env"], "open": false, "page": page }),
                        // (no answer - offline, a timeout: asked again next time, never kept as private)
                        Err(e) => {
                            crate::progress::log_file(&format!("ui: the base preview of {at} didn't answer: {e}"));
                            return json!({ "version": version, "url": url, "env": server["env"], "open": false, "page": page });
                        }
                    }
                }
                None if d["getHost"]["get"].is_null() => json!({ "version": version, "reason": "not on bit.cloud" }),
                None => json!({ "version": version, "reason": "no built preview", "page": page }),
            };
            cache.lock().unwrap().insert(at, v.clone());
            v
        }
        Err(e) => {
            crate::progress::log_file(&format!("ui: no base preview for {at}: {e:#}"));
            json!({ "version": version, "reason": format!("{e:#}") })
        }
    }
}

/// The unit's public API changes against its review base: (base, exports now, changes). Kept while its files and
/// base stay the same - extracting a stored version's API writes it to a temporary directory and parses it.
type ApiDiff = (Option<String>, usize, Vec<crate::api::ApiChange>);
/// A write (run checks, add a README) only from the app's own page on this machine: a connection from another
/// machine (`start --host`) is refused whatever its headers say, and another site open in the browser can send a
/// request to localhost, but not one its browser marks same-origin. BITX_START_BEHIND_PROXY=1 (a hosted
/// workspace, reached only through its proxy - on another machine, or beside it keeping the public name) drops the
/// first check and lets the page's name be any, never the second.
///
/// A connection from this machine is trusted as this machine: a local process (or a tunnel - ssh -R, ngrok, an
/// editor's port forwarding - that delivers from 127.0.0.1) can send these headers itself, as it can edit the files.
fn write_allowed(req: &Request) -> bool {
    write_allowed_with(req, server::behind_proxy())
}

fn write_allowed_with(req: &Request, behind_proxy: bool) -> bool {
    if behind_proxy {
        same_origin(req, true)
    } else {
        req.from_this_machine() && same_origin(req, false)
    }
}

/// Whether a write comes from the app's own page (the connection being from this machine is checked apart:
/// `Request::from_this_machine`). The host it was asked as must be a loopback name (a site rebound to 127.0.0.1 by
/// its DNS sends its own name as the host - with a matching Origin) - any name with `any_host` (behind a trusted
/// proxy: the workspace's own domain) - and the browser must say where it came from: Sec-Fetch-Site same-origin, else
/// an Origin naming that host (http, or https with `any_host`). A request saying neither (a script's request) isn't
/// a write the app made.
fn same_origin(req: &Request, any_host: bool) -> bool {
    let Some(host) = req.header("Host") else { return false };
    if !any_host && !server::is_loopback_host(host) {
        return false;
    }
    if let Some(site) = req.header("Sec-Fetch-Site") {
        return site == "same-origin";
    }
    let origin = req.header("Origin");
    let named = |scheme: &str| origin.and_then(|o| o.strip_prefix(scheme)).is_some_and(|o| o.eq_ignore_ascii_case(host));
    named("http://") || (any_host && named("https://"))
}

/// Write `content` as the unit's README.md (its directory's): refused when it has one, or lives only in the scope
fn add_readme(ui: &Ui, c: &Comp, content: &str) -> anyhow::Result<String> {
    if c.report.files.iter().any(|f| f.eq_ignore_ascii_case("README.md") || f.eq_ignore_ascii_case("readme.mdx")) {
        anyhow::bail!("{} has a README already", c.key());
    }
    let dir = c.root_dir.as_ref().ok_or_else(|| anyhow::anyhow!("{} isn't in the workspace's files", c.key()))?;
    if content.trim().is_empty() {
        anyhow::bail!("an empty README");
    }
    let path = ui.model.ws.root.join(dir).join("README.md");
    if path.exists() {
        anyhow::bail!("{} exists", path.display());
    }
    std::fs::write(&path, content)?;
    Ok(format!("{dir}/README.md"))
}

/// The history a component's scope has (its `getLogs`), by hash - for the versions the local scope never imported
/// (an import brings the head's). Kept per component and head once the scope answered; a scope that can't answer
/// (offline, no access) leaves them as tags until the next look.
fn remote_logs(id: &crate::models::ComponentId, head: &str) -> HashMap<String, Value> {
    static LOGS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, HashMap<String, Value>>>> = std::sync::OnceLock::new();
    let key = format!("{id}@{head}");
    let cache = LOGS.get_or_init(Default::default);
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return hit.clone();
    }
    if id.scope.is_empty() {
        return HashMap::new();
    }
    // (a quick remote: a blackholed network costs the history tab seconds, not minutes)
    let remote = crate::remote::Remote::quick();
    match remote.graphql(&id.scope, "query getLogs($id: String!) { scope { getLogs(id: $id) { message username email date hash tag } } }", json!({ "id": id.to_string() }), "read") {
        Ok(d) => {
            let logs = d["scope"]["getLogs"].as_array().cloned().unwrap_or_default();
            let map: HashMap<String, Value> = logs.into_iter().filter_map(|l| Some((l["hash"].as_str()?.to_string(), l))).collect();
            cache.lock().unwrap().insert(key, map.clone());
            map
        }
        // not kept: the next look at the history asks again (back online, logged in)
        Err(e) => {
            crate::progress::log_file(&format!("ui: no history from {} for {id}: {e:#}", id.scope));
            HashMap::new()
        }
    }
}

/// An entry's date in epoch ms (local entries carry a number, a scope's a string; none: last)
fn date_ms(e: &Value) -> i64 {
    e["date"].as_i64().or_else(|| e["date"].as_str().and_then(|d| d.parse().ok())).unwrap_or(i64::MIN)
}

static CONTRACTS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, (String, ApiDiff)>>> = std::sync::OnceLock::new();

/// one computation per unit at a time: Review asks for a unit's contract and, with it, impact asks for the same
/// comparison - before, each request missed the cache together and ran its own TypeScript check of the same files
/// (three at once, 8 GB heaps, ~10s each, on a 120-component workspace)
static COMPUTING: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Arc<std::sync::Mutex<()>>>>> = std::sync::OnceLock::new();

fn api_diff(ui: &Ui, snap: &Snapshot, c: &Comp) -> ApiDiff {
    let base = review_base(ui, snap, c);
    let sig = format!("{}|{}", base.as_ref().map(|b| b.0.as_str()).unwrap_or(""), c.hashes.values().cloned().collect::<Vec<_>>().join(","));
    let cache = CONTRACTS.get_or_init(Default::default);
    let cached = || cache.lock().unwrap().get(&c.key()).filter(|(s, _)| *s == sig).map(|(_, v)| v.clone());
    once_per_key(COMPUTING.get_or_init(Default::default), &c.key(), cached, || compute_api_diff(ui, &base, c, &sig))
}

/// `compute` for `key` unless `cached` has it - and one at a time per key: a caller that waited for another's turn
/// takes the answer it cached
fn once_per_key<T>(turns: &std::sync::Mutex<HashMap<String, Arc<std::sync::Mutex<()>>>>, key: &str, cached: impl Fn() -> Option<T>, compute: impl FnOnce() -> T) -> T {
    if let Some(v) = cached() {
        return v;
    }
    let turn = turns.lock().unwrap().entry(key.to_string()).or_default().clone();
    let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = cached() {
        return v;
    }
    compute()
}

fn compute_api_diff(ui: &Ui, base: &Option<(String, crate::models::Version)>, c: &Comp, sig: &str) -> ApiDiff {
    let cache = CONTRACTS.get_or_init(Default::default);
    let v: ApiDiff = match &c.root_dir {
        None => (None, 0, Vec::new()),
        Some(dir) => {
            let now = crate::api::package_api(&c.key(), &ui.model.ws.root.join(dir), &c.main_file);
            let before = base.as_ref().and_then(|(label, v)| crate::repo::Repository::open(&ui.model.ws.scope_path).ok().and_then(|repo| crate::api::version_api(&repo, &c.key(), v).ok()).map(|a| (label.clone(), a)));
            match before {
                Some((label, b)) => (Some(label), now.items.len(), crate::api::diff(&b.items, &now.items)),
                None => (None, now.items.len(), Vec::new()),
            }
        }
    };
    cache.lock().unwrap().insert(c.key(), (sig.to_string(), v.clone()));
    v
}

/// what changed in the public API since the review base: each change with its verdict for consumers
fn contract(ui: &Ui, snap: &Snapshot, c: &Comp) -> Value {
    let (base, exports, changes) = api_diff(ui, snap, c);
    let verdict = |v: &str| changes.iter().filter(|x| x.verdict == v).count();
    json!({
        "base": base,
        "exports": exports,
        "breaking": verdict("breaking"),
        "feature": verdict("feature"),
        "review": verdict("review"),
        "changes": changes.iter().map(|x| json!({ "name": x.name, "kind": x.kind, "change": x.change, "before": x.before, "after": x.after, "verdict": x.verdict, "reason": x.reason })).collect::<Vec<_>>(),
    })
}

/// the component's files against its review base: per file, its status and hunks
fn file_diffs(ui: &Ui, snap: &Snapshot, c: &Comp) -> Value {
    let Some(dir) = &c.root_dir else { return json!({ "files": [] }) };
    let repo = crate::repo::Repository::open(&ui.model.ws.scope_path).ok();
    let review = review_base(ui, snap, c);
    let stored: std::collections::BTreeMap<String, String> = review.as_ref().map(|(_, v)| v.files().into_iter().map(|f| (f.relative_path, f.hash)).collect()).unwrap_or_default();
    let read_stored = |h: &String| repo.as_ref().and_then(|r| r.load(h).ok().flatten()).map(|o| String::from_utf8_lossy(&o.body).into_owned()).unwrap_or_default();
    let base = ui.model.ws.root.join(dir);
    let paths: std::collections::BTreeSet<&String> = stored.keys().chain(c.hashes.keys()).collect();
    let mut files = Vec::new();
    for p in paths {
        let unchanged = stored.get(p).is_some_and(|h| c.hashes.get(p) == Some(h));
        if unchanged {
            continue;
        }
        let a = stored.get(p).map(read_stored).unwrap_or_default();
        let b = if c.hashes.contains_key(p) { std::fs::read(base.join(p)).map(crate::workspace::files::normalize_eol).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default() } else { String::new() };
        if a == b {
            continue;
        }
        use crate::diff::FileStatus;
        let st = if !stored.contains_key(p) { FileStatus::Added } else if !c.hashes.contains_key(p) { FileStatus::Deleted } else { FileStatus::Modified };
        let fd = crate::diff::file_diff(p, st, a.as_bytes(), b.as_bytes());
        let (mut add, mut del) = (0, 0);
        let hunks: Vec<Value> = fd
            .hunks
            .iter()
            .map(|h| {
                add += h.lines.iter().filter(|(k, _)| *k == '+').count();
                del += h.lines.iter().filter(|(k, _)| *k == '-').count();
                json!({ "oldStart": h.old_start, "newStart": h.new_start, "context": h.context, "lines": h.lines.iter().map(|(k, l)| json!([k.to_string(), l])).collect::<Vec<_>>() })
            })
            .collect();
        let status = match st {
            FileStatus::Added => "added",
            FileStatus::Deleted => "deleted",
            FileStatus::Modified => "modified",
        };
        let test = c.report.dev_files.iter().any(|(a, fs)| a == "teambit.defender/tester" && fs.contains(p));
        files.push(json!({ "path": p, "status": status, "additions": add, "deletions": del, "test": test, "hunks": hunks }));
    }
    json!({ "base": review.map(|b| b.0), "files": files })
}

/// The units under review: modified or new, and those with snaps not exported yet whose files differ from what was
/// exported last (a dependent snapped along, with no file of its own changed, is reached, not changed).
fn changed_units<'a>(ui: &Ui, snap: &'a Snapshot) -> Vec<&'a std::sync::Arc<Comp>> {
    snap.comps
        .iter()
        .filter(|c| {
            c.modified
                || snap.status.get(&c.key()).is_some_and(|s| s.is_new)
                || (snap.staged.contains_key(&c.key())
                    && match review_base(ui, snap, c) {
                        Some((_, v)) => {
                            let files: std::collections::BTreeMap<String, String> = v.files().into_iter().map(|f| (f.relative_path, f.hash)).collect();
                            files != c.hashes
                        }
                        None => true,
                    })
        })
        .collect()
}

/// the units under review, each with what it reaches
fn changes(ui: &Ui, snap: &Snapshot) -> Value {
    let deps = dependents_map(snap);
    let changed = changed_units(ui, snap);
    // everything that depends on a changed unit, transitively
    let mut impacted: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut queue: Vec<String> = changed.iter().map(|c| c.key()).collect();
    while let Some(k) = queue.pop() {
        for d in deps.get(&k).into_iter().flatten() {
            if impacted.insert(d.clone()) {
                queue.push(d.clone());
            }
        }
    }
    let items: Vec<Value> = changed
        .iter()
        .map(|c| {
            let mut v = summary_with(snap, c, Some(&deps), Some(&ui.model.ws.root));
            let d = file_diffs(ui, snap, c);
            let files = d["files"].as_array().cloned().unwrap_or_default();
            let sum = |k: &str| files.iter().map(|f| f[k].as_u64().unwrap_or(0)).sum::<u64>();
            let o = v.as_object_mut().unwrap();
            o.insert("files".into(), json!(files.len()));
            o.insert("additions".into(), json!(sum("additions")));
            o.insert("deletions".into(), json!(sum("deletions")));
            o.insert("testsTouched".into(), json!(files.iter().any(|f| f["test"] == true)));
            o.insert("dependents".into(), json!(deps.get(&c.key()).cloned().unwrap_or_default()));
            // what it's compared with, and whether that's past local snaps (the last export)
            o.insert("base".into(), d["base"].clone());
            o.insert("sinceExport".into(), json!(snap.staged.contains_key(&c.key())));
            if !files.is_empty() && !c.modified {
                o["status"]["change"] = json!("code");
                o["status"]["files"] = json!(files.len());
            }
            v
        })
        .collect();
    let changed_keys: std::collections::BTreeSet<String> = changed.iter().map(|c| c.key()).collect();
    json!({
        "changed": items,
        "impacted": impacted.into_iter().filter(|k| !changed_keys.contains(k)).collect::<Vec<_>>(),
    })
}

/// What the changes under review do to the units using them directly: in each dependent's own code, every use of a
/// breaking or to-check API change, with its file and line - read, never built (`bitx impact --repo`, on the
/// workspace's own units). A dependent that uses nothing that changed is safe whatever its count.
/// a direct user's impact verdict (`scope/name` → (what it was computed from, the verdict))
/// at most this many users read at once (each a TypeScript worker)
const IMPACT_WORKERS: usize = 4;

static USER_VERDICTS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, (String, Value)>>> = std::sync::OnceLock::new();

fn impact(ui: &Ui, snap: &Snapshot) -> Value {
    let deps = dependents_map(snap);
    let changed = changed_units(ui, snap);
    let mut api_changes: std::collections::BTreeMap<String, Vec<crate::api::ApiChange>> = std::collections::BTreeMap::new();
    let mut direct: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for c in &changed {
        let (_, _, list) = api_diff(ui, snap, c);
        let risky: Vec<_> = list.into_iter().filter(|x| x.verdict == crate::api::BREAKING || x.verdict == crate::api::REVIEW).collect();
        if !risky.is_empty() {
            direct.extend(deps.get(&c.key()).cloned().unwrap_or_default());
            api_changes.insert(c.id.to_string(), risky);
        }
    }
    // each user's verdict, kept while neither its files nor what changed (the API changes, the changed units' files)
    // do: reading a user's code runs TypeScript on it (~1s each), and Review asks again each time it's opened
    let changed_sig = format!(
        "{}|{}",
        serde_json::to_string(&api_changes).unwrap_or_default(),
        changed.iter().map(|c| format!("{}:{}", c.key(), c.hashes.values().cloned().collect::<Vec<_>>().join(","))).collect::<Vec<_>>().join(";")
    );
    let users: Vec<Arc<Comp>> = direct.iter().filter_map(|k| ui.model.component(snap, k)).filter(|d| d.root_dir.is_some()).collect();
    let cache = USER_VERDICTS.get_or_init(Default::default);
    let sig_of = |d: &Comp| format!("{changed_sig}|{}", d.hashes.values().cloned().collect::<Vec<_>>().join(","));
    // the users whose verdict isn't kept read at once, a few TypeScript workers at a time (each ~1s and a Node
    // process of its own: a unit with 63 users took two minutes one after another)
    // (this request's verdicts are its own: another request with other changes may replace the kept ones meanwhile)
    let mut mine: HashMap<String, Value> = HashMap::new();
    let mut missing: Vec<&Arc<Comp>> = Vec::new();
    for d in &users {
        match cache.lock().unwrap().get(&d.key()).filter(|(s, _)| *s == sig_of(d)) {
            Some((_, v)) => drop(mine.insert(d.key(), v.clone())),
            None => missing.push(d),
        }
    }
    if !missing.is_empty() {
        let t = crate::consumers::targets(&ui.model.ws, &api_changes);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let read = std::sync::Mutex::new(Vec::new());
        let workers = std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(2).clamp(1, IMPACT_WORKERS);
        std::thread::scope(|s| {
            for _ in 0..workers.min(missing.len()) {
                s.spawn(|| loop {
                    let Some(d) = missing.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) else { break };
                    let r = crate::consumers::check_dir(&ui.model.ws.root.join(d.root_dir.as_ref().unwrap()), &d.key(), &t);
                    let v = json!({ "id": d.key(), "verdict": r.verdict(), "uses": r.uses, "filesUsing": r.files_using });
                    cache.lock().unwrap().insert(d.key(), (sig_of(d), v.clone()));
                    read.lock().unwrap().push((d.key(), v));
                });
            }
        });
        mine.extend(read.into_inner().unwrap());
    }
    let mut out: Vec<Value> = users
        .iter()
        .map(|d| mine.remove(&d.key()).unwrap_or_else(|| json!({ "id": d.key(), "verdict": crate::consumers::NOT_CHECKED, "uses": [], "filesUsing": 0 })))
        .collect();
    let rank = |v: &Value| match v["verdict"].as_str() {
        Some("breaks") => 0,
        Some("review") => 1,
        Some("unknown") | Some(crate::consumers::NOT_CHECKED) => 2,
        _ => 3,
    };
    out.sort_by_key(|v| rank(v));
    json!({ "checked": out.len(), "dependents": out })
}

/// a check on units, run by bitx itself (test, check-types, lint): its exit, output and time, per unit for the
/// commands that take one pattern
fn check(ui: &Ui, task: &str, ids: &[String]) -> Value {
    let Ok(exe) = std::env::current_exe() else { return json!({ "ok": false, "output": "can't find bitx" }) };
    let run = |args: &[String]| -> (bool, String, u128) {
        let t = std::time::Instant::now();
        let out = std::process::Command::new(&exe).args(args).current_dir(&ui.model.ws.root).env("NO_COLOR", "1").env("FORCE_COLOR", "0").output();
        match out {
            Ok(o) => {
                let mut text = String::from_utf8_lossy(&o.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&o.stderr));
                (o.status.success(), strip_ansi(&text), t.elapsed().as_millis())
            }
            Err(e) => (false, e.to_string(), t.elapsed().as_millis()),
        }
    };
    let results: Vec<Value> = match task {
        "test" => {
            let mut args = vec!["test".to_string(), "--unmodified".to_string()];
            args.extend(ids.iter().cloned());
            let (ok, output, ms) = run(&args);
            vec![json!({ "ids": ids, "ok": ok, "output": output, "ms": ms })]
        }
        // one bitx run over every unit (a pattern list), not one per unit: each run loads the workspace and starts the
        // checker, ~15s on a large workspace - a run per unit made a hundred units take half an hour
        "check-types" | "lint" => {
            let mut args = vec![task.to_string(), ids.join(", ")];
            if task == "check-types" {
                args.extend(["--unmodified".to_string(), "--strict".to_string()]);
            }
            let (ok, output, ms) = run(&args);
            vec![json!({ "ids": ids, "ok": ok, "output": output, "ms": ms })]
        }
        _ => return json!({ "ok": false, "output": format!("unknown check {task}") }),
    };
    json!({ "task": task, "ok": results.iter().all(|r| r["ok"] == true), "results": results })
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// `/api/next/events`: a websocket of what changed - `{"type":"changed"|"added"|"removed","id":…}` - the app
/// refetches what it shows
pub fn events(ui: &Arc<Ui>, mut socket: tungstenite::WebSocket<TcpStream>) {
    use tungstenite::Message;
    let (tx, rx) = mpsc::channel();
    ui.subscribers.lock().unwrap().push(tx);
    let _ = socket.get_ref().set_read_timeout(Some(Duration::from_millis(250)));
    let mut last_ping = std::time::Instant::now();
    loop {
        match socket.read() {
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
        while let Ok(e) = rx.try_recv() {
            let msg = match e {
                Event::ComponentChanged(id) => json!({ "type": "changed", "id": id }),
                Event::ComponentAdded(id) => json!({ "type": "added", "id": id }),
                Event::ComponentRemoved(id, _) => json!({ "type": "removed", "id": id }),
                Event::PreviewsPlanned => json!({ "type": "previews" }),
            };
            if socket.send(Message::text(msg.to_string())).is_err() {
                return;
            }
        }
        if last_ping.elapsed() > Duration::from_secs(20) {
            last_ping = std::time::Instant::now();
            if socket.send(Message::Ping(Vec::new().into())).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn requests_for_one_unit_compute_its_contract_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let turns = std::sync::Mutex::new(HashMap::new());
        let cache: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);
        let runs = AtomicUsize::new(0);
        let answers: Vec<u32> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..3)
                .map(|_| {
                    s.spawn(|| {
                        once_per_key(&turns, "my.scope/button", || *cache.lock().unwrap(), || {
                            runs.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(std::time::Duration::from_millis(150));
                            *cache.lock().unwrap() = Some(7);
                            7
                        })
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(answers, vec![7, 7, 7]);
        assert_eq!(runs.load(Ordering::SeqCst), 1, "three requests at once ran the check {} times", runs.load(Ordering::SeqCst));
    }

    fn req(headers: &[(&str, &str)]) -> Request {
        Request {
            method: "POST".into(),
            path: "/api/next/readme".into(),
            query: String::new(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: Vec::new(),
            peer: Some("127.0.0.1:50000".parse().unwrap()),
        }
    }

    /// A write only from the app's page on this machine: a loopback host, and the browser saying same-origin
    #[test]
    fn writes_only_from_the_apps_own_page_on_this_machine() {
        let same_origin = |h: &[(&str, &str)]| super::same_origin(&req(h), false);
        assert!(same_origin(&[("Host", "localhost:3001"), ("Sec-Fetch-Site", "same-origin")]));
        assert!(same_origin(&[("Host", "127.0.0.1:3001"), ("Origin", "http://127.0.0.1:3001")]));
        assert!(same_origin(&[("Host", "[::1]:3001"), ("Sec-Fetch-Site", "same-origin")]));
        // another site open in the browser
        assert!(!same_origin(&[("Host", "localhost:3001"), ("Sec-Fetch-Site", "cross-site")]));
        assert!(!same_origin(&[("Host", "localhost:3001"), ("Origin", "http://evil.test")]));
        // a site rebound to 127.0.0.1 by its DNS: its own name as the host, "same-origin"
        assert!(!same_origin(&[("Host", "evil.test:3001"), ("Sec-Fetch-Site", "same-origin")]));
        // another machine on the network, or a request saying nothing of where it came from
        assert!(!same_origin(&[("Host", "192.168.1.20:3001")]));
        assert!(!same_origin(&[("Host", "localhost:3001")]));
    }

    fn from(peer: &str, headers: &[(&str, &str)]) -> Request {
        let mut r = req(headers);
        r.peer = Some(peer.parse().unwrap());
        r
    }

    /// A write needs both: a connection from this machine, and the app's own page's headers
    #[test]
    fn writes_only_from_connections_on_this_machine() {
        let page = [("Host", "localhost:3001"), ("Origin", "http://localhost:3001"), ("Sec-Fetch-Site", "same-origin")];
        assert!(super::write_allowed_with(&req(&page), false));
        for peer in ["192.168.1.20:50000", "[::ffff:10.0.0.7]:50000", "[fe80::1]:50000"] {
            assert!(!super::write_allowed_with(&from(peer, &page), false), "a write from {peer}");
        }
        let mut r = req(&page);
        r.peer = None;
        assert!(!super::write_allowed_with(&r, false), "a write from an unknown peer");
        assert!(!super::write_allowed_with(&req(&[("Host", "localhost:3001"), ("Origin", "http://evil.test")]), false));
    }

    /// BITX_START_BEHIND_PROXY: other machines' connections (a hosted workspace's proxy) get past the peer
    /// check, under the workspace's own name - never without the app's own page's headers
    #[test]
    fn writes_behind_a_proxy_still_need_the_apps_own_page() {
        let proxy = "10.4.0.12:50000";
        let page = [("Host", "ws-1.example.test"), ("Origin", "https://ws-1.example.test"), ("Sec-Fetch-Site", "same-origin")];
        assert!(super::write_allowed_with(&from(proxy, &page), true));
        assert!(!super::write_allowed_with(&from(proxy, &page), false), "off by default");
        assert!(super::write_allowed_with(&from(proxy, &[("Host", "ws-1.example.test"), ("Origin", "https://ws-1.example.test")]), true));
        assert!(!super::write_allowed_with(&from(proxy, &[("Host", "ws-1.example.test"), ("Sec-Fetch-Site", "cross-site")]), true));
        assert!(!super::write_allowed_with(&from(proxy, &[("Host", "ws-1.example.test"), ("Origin", "https://evil.test")]), true));
        assert!(!super::write_allowed_with(&from(proxy, &[("Host", "ws-1.example.test")]), true), "a request saying nothing of where it came from");
        // a proxy beside it (peer 127.0.0.1) still needs the page's headers
        assert!(!super::write_allowed_with(&req(&[("Host", "ws-1.example.test")]), true));
        assert!(!super::write_allowed_with(&req(&[("Host", "ws-1.example.test"), ("Sec-Fetch-Site", "cross-site")]), true));
    }

    /// Trust mode behind a proxy on the same machine (sidecar / in-pod nginx) that keeps the public Host
    #[test]
    fn review_trusted_proxy_on_loopback_keeping_host() {
        let page = [("Host", "ws-1.example.test"), ("Origin", "https://ws-1.example.test"), ("Sec-Fetch-Site", "same-origin")];
        assert!(super::write_allowed_with(&req(&page), true), "loopback-peer proxy in trust mode refused");
        assert!(!super::write_allowed_with(&req(&page), false), "a public name from loopback without trust mode");
    }

    /// A non-browser client on this machine (or through a local tunnel: peer 127.0.0.1) that sends the page's headers
    /// itself is accepted - by design: it's this machine, which can edit the workspace's files anyway. Documented in
    /// `start --help` (tunnels make the UI reachable as if it were local).
    #[test]
    fn review_forged_headers_via_local_tunnel() {
        assert!(super::write_allowed_with(&req(&[("Host", "localhost:3001"), ("Sec-Fetch-Site", "same-origin")]), false));
        // a loopback address other than 127.0.0.1 is a loopback name too (`--host 127.0.0.2`)
        assert!(super::write_allowed_with(&req(&[("Host", "127.0.0.2:3001"), ("Origin", "http://127.0.0.2:3001")]), false));
    }

    /// A same-site sibling (another workspace on the same registrable domain), a null origin, and a duplicated
    /// Sec-Fetch-Site (the first wins) aren't the page's own
    #[test]
    fn review_trusted_same_site_sibling() {
        let proxy = "10.4.0.12:50000";
        assert!(!super::write_allowed_with(&from(proxy, &[("Host", "ws-1.example.test"), ("Sec-Fetch-Site", "same-site"), ("Origin", "https://ws-2.example.test")]), true));
        assert!(!super::write_allowed_with(&from(proxy, &[("Host", "ws-1.example.test"), ("Origin", "null")]), true));
        assert!(!super::write_allowed_with(&from(proxy, &[("Host", "ws-1.example.test"), ("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Site", "same-origin")]), true));
    }


    #[test]
    fn finds_a_local_type_and_its_import() {
        let src = "import { gql } from '@apollo/client';\nimport type { Account } from '@teambit/accounts.entities.account';\n\nexport type UseAccountResponse = {\n  accounts: Account[];\n  loading: boolean;\n};\n\ninterface Inner {\n  a: { b: string };\n}\nexport function useAccounts(): UseAccountResponse { return x; }\n";
        let (line, text) = find_decl(src, "UseAccountResponse").unwrap();
        assert_eq!(line, 4);
        assert!(text.ends_with("};"), "{text}");
        let (_, inner) = find_decl(src, "Inner").unwrap();
        assert_eq!(inner.lines().count(), 3);
        assert_eq!(find_import(src, "Account").as_deref(), Some("@teambit/accounts.entities.account"));
        assert_eq!(find_decl(src, "Missing"), None);
        let union = "type Kind =\n  | 'a'\n  | 'b';\nconst x = 1;";
        assert_eq!(find_decl(union, "Kind").unwrap().1.lines().count(), 3);
    }
    use super::*;

    #[test]
    fn humanizes_composition_names() {
        assert_eq!(humanize("BasicButton"), "Basic button");
        assert_eq!(humanize("basic_button"), "Basic button");
    }

    #[test]
    fn language_by_main_file() {
        assert_eq!(language("index.tsx"), "typescript");
        assert_eq!(language("src/lib.rs"), "rust");
        assert_eq!(language("pkg/__init__.py"), "python");
    }
}
