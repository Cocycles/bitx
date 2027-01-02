//! Apps: workspace components with an app-type file (`*.<type>.*`, scopes/harmony/application). Legacy loads
//! every app as an aspect to learn its name; here it is read statically from the app file, no env loaded.
//!
//! In a manifest-mode workspace, a package that is an app or a service (units' kind) and has a `dev` (else `start`)
//! script is an app too, of type `package-script`: `bitx run` runs that script, as `npm run` does. A package with
//! an app file is the app its file declares.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use globset::{Glob, GlobSet, GlobSetBuilder};
use rayon::prelude::*;
use serde_json::Value;

use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::files::{component_files, WorkspaceIgnore};
use crate::workspace::Workspace;

/// App types registered by core aspects (node, react) plus the generic `*.bit-app.*`.
const CORE_APP_TYPES: &[&str] = &["bit-app", "node-app", "react-app"];
/// A manifest-mode package run by its own script.
pub const PACKAGE_SCRIPT_APP: &str = "package-script";
/// The scripts that run a package-script app, in order of preference.
const RUN_SCRIPTS: &[&str] = &["dev", "start"];
/// `<name>.<x>.ts` suffixes that are never app types: not looked up in installed packages.
const NOT_APP_TYPES: &[&str] = &[
    "spec", "test", "e2e", "docs", "composition", "compositions", "module", "aspect", "main", "ui", "preview", "runtime",
    "config", "d", "stories", "story", "fixture", "fixtures", "mock", "mocks", "types", "type", "graphql", "schema",
    "app-root", "cmd", "service", "env", "styles", "style", "setup", "mdx", "json", "min", "esm", "cjs", "worker",
    "app-type", "routes", "utils", "constants",
];

#[derive(Debug, Clone)]
pub struct App {
    pub name: String,
    pub app_type: String,
    /// the type the app reports (legacy `app.applicationType`, recorded in the application aspect's data):
    /// node apps "node", react apps "react-common-js", a bit-app only what its source sets, others their type name
    pub application_type: Option<String>,
    pub id: ComponentId,
    pub version: String,
    pub root_dir: String,
    /// the app file, relative to the component's rootDir
    pub file: String,
    pub env: Option<String>,
    pub port: Option<u16>,
    /// the name could not be read statically (falls back to the component name)
    pub inferred_name: bool,
    /// a package-script app: the package.json script that runs it (`dev`, `start`)
    pub script: Option<String>,
    /// the installed aspect (component id, no version) that registers the app's type, when it isn't a workspace
    /// component: Bit's runtime loads it first to know the type (it isn't loaded unless listed in workspace.jsonc)
    pub type_aspect: Option<String>,
    /// the installed version of `type_aspect` (its package.json componentId), what `run` asks Bit's runtime to load
    pub type_aspect_version: Option<String>,
    /// the type was learned statically - from an installed aspect's dist or a `*-app` file suffix - not from a core or
    /// workspace aspect: legacy knows it only when it loads the aspect registering it ([`legacy_registers`])
    pub static_type: bool,
    /// the aspects the component is configured with (ids without versions): its Version's, then variants',
    /// component.json's and .bitmap's (`"-"` removes one) - what legacy loads with it
    pub aspects: BTreeSet<String>,
}

pub struct AppList {
    pub apps: Vec<App>,
    pub app_types: Vec<String>,
}

pub fn list(ws: &Workspace) -> Result<AppList> {
    let bitmap = ws.bitmap()?;
    let entries: Vec<_> = bitmap.entries.iter().filter(|e| e.root_dir() != "." && e.is_available_on_current_lane()).collect();
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = entries.iter().map(|e| e.root_dir().to_string()).collect();
    let files: Vec<Vec<String>> = entries
        .par_iter()
        .map(|e| {
            let prefix = format!("{}/", e.root_dir());
            let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix)).cloned().collect();
            component_files(&ignore, e.root_dir(), &nested)
                .map(|fs| fs.into_iter().map(|f| f.relative_path).collect())
                .unwrap_or_default()
        })
        .collect();

    // app types: core ones plus those registered by workspace aspects
    let mut types: BTreeSet<String> = CORE_APP_TYPES.iter().map(|s| s.to_string()).collect();
    for (e, fs_list) in entries.iter().zip(&files) {
        for f in fs_list.iter().filter(|f| f.ends_with(".main.runtime.ts") || f.contains("app-type")) {
            if let Ok(src) = fs::read_to_string(ws.root.join(e.root_dir()).join(f)) {
                types.extend(registered_app_types(&src));
            }
        }
    }
    // and app types registered by installed aspects (not workspace components): an app file is named
    // `<name>.<type>.<js|ts…>`. A `<type>-app` is taken as one (hope-mobile.react-native-app.js); another unknown
    // `<type>` is one when a package the app file imports registers it in its dist (community-cloud.bit-cloud.ts
    // importing the installed bit-cloud aspect)
    // (types learned here are static: legacy knows one only when it loads the aspect registering it)
    let mut static_types: BTreeSet<String> = BTreeSet::new();
    let mut type_aspects: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    let mut unresolved: Vec<(String, usize, String)> = Vec::new();
    for (i, fs_list) in files.iter().enumerate() {
        for f in fs_list {
            let Some(t) = app_file_type(f) else { continue };
            if types.contains(t) && !static_types.contains(t) {
                continue;
            }
            if t.ends_with("-app") && t.len() > 4 {
                types.insert(t.to_string());
                static_types.insert(t.to_string());
                // (its aspect, when the app file imports it)
                unresolved.push((t.to_string(), i, f.clone()));
            } else if !NOT_APP_TYPES.contains(&t) {
                unresolved.push((t.to_string(), i, f.clone()));
            }
        }
    }
    let mut seen_packages: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for (t, i, f) in unresolved {
        if type_aspects.contains_key(&t) || (types.contains(&t) && !static_types.contains(&t)) {
            continue;
        }
        let root_dir = entries[i].root_dir();
        let Ok(src) = fs::read_to_string(ws.root.join(root_dir).join(&f)) else { continue };
        for pkg in imported_packages(&src) {
            let Some(dir) = [ws.root.join(root_dir).join("node_modules").join(&pkg), ws.root.join("node_modules").join(&pkg)].into_iter().find(|d| d.is_dir()) else {
                continue;
            };
            let registered = seen_packages.entry(dir.clone()).or_insert_with(|| installed_app_types(&dir));
            if registered.iter().any(|r| *r == t) {
                types.insert(t.clone());
                static_types.insert(t.clone());
                if let Some(aspect) = package_component_id(&dir) {
                    type_aspects.insert(t.clone(), aspect);
                }
                break;
            }
        }
    }
    let types: Vec<String> = types.into_iter().collect();
    let ws_config = ws.config().ok().flatten().unwrap_or(Value::Null);
    let matchers: Vec<(String, GlobSet)> = types
        .iter()
        .filter_map(|t| {
            let mut b = GlobSetBuilder::new();
            b.add(Glob::new(&format!("**/*.{t}.*")).ok()?);
            Some((t.clone(), b.build().ok()?))
        })
        .collect();

    let repo = Repository::open(&ws.scope_path).ok();
    let mut apps: Vec<App> = entries
        .par_iter()
        .zip(&files)
        .flat_map_iter(|(e, fs_list)| {
            let mut found = Vec::new();
            for f in fs_list {
                let Some((t, _)) = matchers.iter().find(|(_, m)| m.is_match(f)) else { continue };
                let mut src = fs::read_to_string(ws.root.join(e.root_dir()).join(f)).unwrap_or_default();
                // `export default new DefaultGateway()`: the name is in the class's file
                if app_name(&src).is_none() {
                    if let Some(class_src) = default_export_class_source(&ws.root.join(e.root_dir()), f, &src) {
                        src = class_src;
                    }
                }
                let id = e.id();
                let (name, inferred) = match app_name(&src) {
                    Some(n) => (n, false),
                    None => (id.name.rsplit('/').next().unwrap_or(&id.name).to_string(), true),
                };
                let version = repo
                    .as_ref()
                    .and_then(|r| ModelComponent::load(r, &id).ok().flatten().map(|m| (r, m)))
                    .and_then(|(r, m)| m.resolve(e.version()).and_then(|h| Version::load(r, &h).ok().flatten()));
                let env = version.as_ref().and_then(|v| v.env());
                let aspects = configured_aspects(&ws.root, &ws_config, e, version.as_ref());
                let application_type = application_type(t, &src);
                found.push(App {
                    name,
                    app_type: t.clone(),
                    application_type,
                    version: e.version().to_string(),
                    root_dir: e.root_dir().to_string(),
                    file: f.clone(),
                    env,
                    port: app_port(&src),
                    inferred_name: inferred,
                    script: None,
                    type_aspect: type_aspects.get(t).map(|(a, _)| a.clone()),
                    type_aspect_version: type_aspects.get(t).and_then(|(_, v)| v.clone()),
                    static_type: static_types.contains(t),
                    aspects,
                    id,
                });
            }
            found
        })
        .collect();
    let mut types = types;
    if ws.is_manifest_mode() {
        let with_file: BTreeSet<ComponentId> = apps.iter().map(|a| a.id.clone()).collect();
        // (the repo's own package too: a single app lives at the root - a monorepo's plain root isn't a component)
        let scripted: Vec<App> = bitmap
            .entries
            .iter()
            .filter(|e| e.is_available_on_current_lane() && !e.is_workspace_root() && !with_file.contains(&e.id()))
            .filter_map(|e| package_script_app(&ws.root, e.root_dir(), e.id(), e.version()))
            .collect();
        if !scripted.is_empty() {
            types.push(PACKAGE_SCRIPT_APP.to_string());
        }
        apps.extend(scripted);
    }
    // crates, Python projects and Java modules that are programs (a binary crate, a project with scripts, a module
    // with a main class): run with their own toolchain (`run::start`)
    let with_app: BTreeSet<ComponentId> = apps.iter().map(|a| a.id.clone()).collect();
    for e in entries.iter().filter(|e| !with_app.contains(&e.id())) {
        let dir = ws.root.join(e.root_dir());
        let Some(env) = crate::core_envs::for_dir(&ws.root, &dir) else { continue };
        if !matches!(env.kind(&dir, e.root_dir(), 0).kind, Some(crate::units::APP) | Some(crate::units::SERVICE)) {
            continue;
        }
        let t = env.toolchain().name().to_string();
        if !types.contains(&t) {
            types.push(t.clone());
        }
        let id = e.id();
        apps.push(App {
            name: id.name.rsplit('/').next().unwrap_or(&id.name).to_string(),
            app_type: t,
            application_type: None,
            version: e.version().to_string(),
            root_dir: e.root_dir().to_string(),
            file: e.main_file().to_string(),
            env: Some(crate::core_envs::env_id(env.toolchain())),
            port: None,
            inferred_name: false,
            script: None,
            type_aspect: None,
            type_aspect_version: None,
            static_type: false,
            aspects: BTreeSet::new(),
            id,
        });
    }
    apps.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.to_string().cmp(&b.id.to_string())));
    Ok(AppList { apps, app_types: types })
}

/// The package at `root_dir` as a package-script app: an app or a service (its kind) with a `dev` or `start` script.
/// Named after the last part of its component name (`web` for `slice/web`).
fn package_script_app(root: &Path, root_dir: &str, id: ComponentId, version: &str) -> Option<App> {
    let src = fs::read_to_string(root.join(root_dir).join("package.json")).ok()?;
    let pj: serde_json::Value = serde_json::from_str(crate::workspace::manifest::strip_bom(&src)).ok()?;
    // (detect_kind reads the folder too: vite and the index.html it serves make an app)
    let _ = &pj;
    let kind = crate::units::detect_kind(&root.join(root_dir), root_dir, 0).kind;
    if !matches!(kind, Some(crate::units::APP) | Some(crate::units::SERVICE)) {
        return None;
    }
    let script = RUN_SCRIPTS.iter().find(|s| pj["scripts"][**s].as_str().is_some_and(|c| !c.trim().is_empty()))?;
    Some(App {
        name: id.name.rsplit('/').next().unwrap_or(&id.name).to_string(),
        app_type: PACKAGE_SCRIPT_APP.to_string(),
        application_type: None,
        version: version.to_string(),
        root_dir: root_dir.to_string(),
        file: "package.json".to_string(),
        env: None,
        port: None,
        inferred_name: false,
        script: Some(script.to_string()),
        type_aspect: None,
        type_aspect_version: None,
        static_type: false,
        aspects: BTreeSet::new(),
        id,
    })
}

/// The `<type>` of a file named `<name>.<type>.<ts|tsx|js|jsx|mjs|cjs>` (a lowercase id), if it is shaped so.
fn app_file_type(f: &str) -> Option<&str> {
    let base = f.rsplit('/').next().unwrap_or(f);
    let parts: Vec<&str> = base.split('.').collect();
    if parts.len() < 3 || parts[0].is_empty() || !["ts", "tsx", "js", "jsx", "mjs", "cjs"].contains(&parts[parts.len() - 1]) {
        return None;
    }
    let t = parts[parts.len() - 2];
    let ok = t.len() > 1 && t.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit()) && t.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    ok.then_some(t)
}

/// The packages a source file imports (`from '…'`, `import '…'`, `require('…')`, `import('…')`): bare specifiers only,
/// cut to the package name (`@scope/name`, `name`).
fn imported_packages(src: &str) -> Vec<String> {
    let stripped = strip_comments(src);
    let src = stripped.as_str();
    let mut out: Vec<String> = Vec::new();
    for marker in ["from ", "import ", "require(", "import("] {
        let mut rest = src;
        while let Some(i) = rest.find(marker) {
            rest = &rest[i + marker.len()..];
            let Some(spec) = leading_string(rest) else { continue };
            if spec.starts_with('.') || spec.starts_with('/') || spec.starts_with("node:") || spec.is_empty() {
                continue;
            }
            let mut segs = spec.split('/');
            let name = match segs.next() {
                Some(s) if s.starts_with('@') => segs.next().map(|n| format!("{s}/{n}")),
                Some(s) => Some(s.to_string()),
                None => None,
            };
            if let Some(n) = name.filter(|n| !out.contains(n)) {
                out.push(n);
            }
        }
    }
    out
}

/// `src` without its `//` and `/* */` comments (string literals kept as they are, so `'http://…'` stays).
fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == q || (c == '\n' && q != '`') {
                quote = None;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('/', Some('/')) => {
                while chars.peek().is_some_and(|n| *n != '\n') {
                    chars.next();
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    if n == '\n' {
                        out.push('\n');
                    }
                    prev = n;
                }
            }
            ('\'' | '"' | '`', _) => {
                quote = Some(c);
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// The app types an installed aspect package registers, read from its compiled dist: `*.main.runtime.js`
/// (`registerAppType(new XAppType('x'))`, `getReactAppType('x')`) and `*app-type*.js` (the type's `name`: a class
/// field, `this.name = 'x'`, or Babel's `_defineProperty(this, "name", 'x')`). Only the dist's file list is read
/// when there is no such file.
fn installed_app_types(pkg_dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(pkg_dir.join("dist")) else { return vec![] };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !(name.ends_with(".js") || name.ends_with(".cjs") || name.ends_with(".mjs")) {
            continue;
        }
        let runtime = name.contains(".main.runtime.");
        let app_type = name.contains("app-type");
        if !runtime && !app_type {
            continue;
        }
        let Ok(src) = fs::read_to_string(entry.path()) else { continue };
        out.extend(registered_app_types(&src));
        if app_type {
            out.extend(app_type_name(&src));
        }
    }
    out
}

/// An app-type class's `name`, in its source or compiled forms.
fn app_type_name(src: &str) -> Option<String> {
    let valid = |s: &String| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if let Some(s) = class_field_string(src, "name").filter(valid) {
        return Some(s);
    }
    for marker in ["this.name =", "this.name=", "(this, \"name\",", "(this, 'name',"] {
        if let Some(i) = src.find(marker) {
            if let Some(s) = leading_string(&src[i + marker.len()..]).filter(valid) {
                return Some(s);
            }
        }
    }
    None
}

/// An installed package's component id (`scope/name`, from its package.json `componentId`) and version.
fn package_component_id(pkg_dir: &Path) -> Option<(String, Option<String>)> {
    let src = fs::read_to_string(pkg_dir.join("package.json")).ok()?;
    let pj: serde_json::Value = serde_json::from_str(crate::workspace::manifest::strip_bom(&src)).ok()?;
    let c = &pj["componentId"];
    Some((format!("{}/{}", c["scope"].as_str()?, c["name"].as_str()?), c["version"].as_str().map(String::from)))
}

/// The aspects a component is configured with, ids without versions: its Version's extensions, then the matching
/// variants', its component.json's and its .bitmap config's (each later one wins; `"-"` removes an aspect).
fn configured_aspects(root: &Path, ws_config: &Value, e: &crate::workspace::bitmap::BitMapEntry, version: Option<&Version>) -> BTreeSet<String> {
    let bare = |id: &str| id.split('@').next().unwrap_or(id).to_string();
    let mut out: BTreeSet<String> = version
        .and_then(|v| v.value["extensions"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|x| crate::models::ext_id(x))
        .map(|id| bare(&id))
        .collect();
    let mut apply = |id: &str, cfg: &Value| {
        if cfg.as_str() == Some("-") {
            out.remove(&bare(id));
        } else {
            out.insert(bare(id));
        }
    };
    let id = e.id();
    let variant_keys: BTreeSet<&String> = ws_config["teambit.workspace/variants"].as_object().into_iter().flat_map(|v| v.values()).filter_map(|c| c.as_object()).flat_map(|c| c.keys()).collect();
    for key in variant_keys {
        if let Some(cfg) = crate::workspace::variants::variant_aspect_config(ws_config, &id, e.root_dir(), key) {
            apply(key, &cfg);
        }
    }
    if let Ok(Some(cj)) = crate::component_json::ComponentJson::load(&root.join(e.root_dir())) {
        for (k, v) in &cj.extensions {
            apply(k, v);
        }
    }
    for (k, v) in e.config().into_iter().flatten() {
        apply(k, v);
    }
    out
}

/// Whether legacy Bit would know an app's type, so record the app (snap's application data) and give it a root
/// (install's `.bit_roots/<app>`). Legacy knows only the types of the aspects it loaded: core aspects, workspace.jsonc's
/// top-level aspects, the component's own aspects (`aspects`: its merged config) and its env (whose `apps()` registers
/// types). A type found statically ([`App::static_type`]) counts only when one of those registers it - `app list`,
/// `run` and the IDE still show the app.
pub fn legacy_registers(ws: &Workspace, app: &App, aspects: &BTreeSet<String>) -> bool {
    if !app.static_type {
        return true;
    }
    let ws_keys: BTreeSet<String> = ws
        .config()
        .ok()
        .flatten()
        .and_then(|c| c.as_object().map(|o| o.keys().filter(|k| k.contains('/')).map(|k| k.split('@').next().unwrap_or(k).to_string()).collect()))
        .unwrap_or_default();
    if let Some(a) = &app.type_aspect {
        if crate::deps::core_aspects::is_core_aspect_id(a) || ws_keys.contains(a) || aspects.contains(a) {
            return true;
        }
    }
    let t = app.app_type.as_str();
    let loaded = ws_keys.iter().chain(aspects.iter()).chain(app.env.iter()).filter(|a| !crate::deps::core_aspects::is_core_aspect_id(a));
    for a in loaded {
        let (cid, _) = ComponentId::parse_scoped(a);
        let dir = ws.root.join("node_modules").join(crate::deps::detect::component_package_name(&cid));
        if !dir.is_dir() {
            continue;
        }
        if installed_app_types(&dir).iter().any(|r| r == t) || env_provides_app_type(&dir, t) {
            return true;
        }
    }
    false
}

/// The apps legacy registers ([`legacy_registers`], each with its own configured aspects): what snap and install use.
pub fn legacy_apps(ws: &Workspace) -> Result<Vec<App>> {
    Ok(list(ws)?.apps.into_iter().filter(|a| legacy_registers(ws, a, &a.aspects)).collect())
}

/// An env whose `apps()` provides app type `t`: its env file (compiled `*.bit-env.js` / `*.env.js`, or the source
/// `*.bit-env.ts` of a workspace env not compiled yet) has an `apps()` naming `t`, or a package that file imports has an
/// app-type file naming it (`ReactNativeAppType.from()`, whose type defaults to `'react-native-app'`). An env file
/// without its own `apps()` inherits the one of the env it extends (`class MyEnv extends ReactNativeEnv`): the envs
/// it imports are checked the same way, a few levels up.
fn env_provides_app_type(pkg_dir: &Path, t: &str) -> bool {
    env_provides(pkg_dir, t, ENV_EXTENDS_DEPTH)
}

/// How many `extends` levels [`env_provides_app_type`] follows from an env without its own `apps()`.
const ENV_EXTENDS_DEPTH: usize = 3;

fn env_provides(pkg_dir: &Path, t: &str, depth: usize) -> bool {
    let quoted = [format!("'{t}'"), format!("\"{t}\"")];
    let names = |src: &str| quoted.iter().any(|q| src.contains(q.as_str()));
    let base = fs::canonicalize(pkg_dir).unwrap_or_else(|_| pkg_dir.to_path_buf());
    for src in package_sources(pkg_dir, is_env_file) {
        // (a comment mentioning apps() isn't one)
        let src = strip_comments(&src);
        let own_apps = src.contains("apps()");
        if own_apps && names(&src) {
            return true;
        }
        for pkg in imported_packages(&src) {
            let Some(dir) = resolve_package(&base, &pkg) else { continue };
            if own_apps {
                if package_sources(&dir, |n| n.contains("app-type")).iter().any(|s| names(s)) {
                    return true;
                }
            } else if depth > 0 && env_provides(&dir, t, depth - 1) {
                return true;
            }
        }
    }
    false
}

/// An env file's name: `*.bit-env.*` or `*.env.*`.
fn is_env_file(name: &str) -> bool {
    name.contains(".bit-env.") || name.contains(".env.")
}

/// The sources of a package's files whose names `matches`: its compiled dist (`.js`, `.cjs`), else - a workspace
/// component not compiled yet - its own source files (`.ts`, `.tsx`, `.js`), never declarations or maps.
fn package_sources(pkg_dir: &Path, matches: impl Fn(&str) -> bool) -> Vec<String> {
    let read = |dir: &Path, exts: &[&str]| -> Vec<String> {
        let Ok(rd) = fs::read_dir(dir) else { return vec![] };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".d.ts") || !exts.iter().any(|e| name.ends_with(e)) || !matches(&name) {
                continue;
            }
            if let Ok(src) = fs::read_to_string(entry.path()) {
                out.push(src);
            }
        }
        out
    };
    let dist = read(&pkg_dir.join("dist"), &[".js", ".cjs"]);
    if !dist.is_empty() || pkg_dir.join("dist").is_dir() {
        return dist;
    }
    read(pkg_dir, &[".ts", ".tsx", ".js", ".cjs"])
}

/// A package as Node resolves it from `from` (a package's real directory): `node_modules/<pkg>` in it or an
/// ancestor, or a sibling when an ancestor is itself a node_modules (pnpm's layout).
fn resolve_package(from: &Path, pkg: &str) -> Option<PathBuf> {
    for dir in from.ancestors() {
        let candidate = if dir.file_name().is_some_and(|n| n == "node_modules") { dir.join(pkg) } else { dir.join("node_modules").join(pkg) };
        if candidate.join("package.json").is_file() {
            return Some(candidate);
        }
    }
    None
}

/// App type names an aspect registers: `new XAppType('name', …)` or `getReactAppType('name')`.
fn registered_app_types(src: &str) -> Vec<String> {
    if !src.contains("AppType") {
        return vec![];
    }
    let mut out = Vec::new();
    for marker in ["AppType("] {
        let mut rest = src;
        while let Some(i) = rest.find(marker) {
            rest = &rest[i + marker.len()..];
            if let Some(s) = leading_string(rest) {
                if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                    out.push(s);
                }
            }
        }
    }
    out
}

/// The app's `name: '…'`: the `name` of the app options object the file exports ([`exported_object`], its own
/// properties only - a helper object above it with a `name`, such as a dev-server middleware, or a nested plugin's
/// `name` isn't the app's), or a class field `name = '…'` (`readonly name = 'default-gateway'`); else an
/// `appName: '…'` option, which app types such as Svelte's and Vue's make the app instance's name
/// (`new SvelteApp(options.appName, …)`, the name Bit registers). A file without an exported object: the first
/// `name` property in it.
fn app_name(src: &str) -> Option<String> {
    let opt = |key| app_option(src, key);
    opt("name").or_else(|| class_field_string(src, "name")).or_else(|| opt("appName"))
}

/// The type an app of type `t` reports (`app.applicationType`): node and react apps set theirs; a generic
/// bit-app has one only when its source sets `applicationType` (an option of the exported options object, as
/// [`app_name`] reads it, or a class field).
fn application_type(t: &str, src: &str) -> Option<String> {
    match t {
        "node-app" => Some("node".into()),
        "react-app" => Some("react-common-js".into()),
        "bit-app" => app_option(src, "applicationType").or_else(|| class_field_string(src, "applicationType")),
        other => Some(other.into()),
    }
}

/// A string option of the app: a top-level property of the object the file exports ([`exported_object`]), or -
/// no exported object found - the first such property anywhere in the file.
fn app_option(src: &str, key: &str) -> Option<String> {
    match exported_object(src) {
        Some(obj) => property_string(&top_level_properties(&obj), key),
        None => property_string(src, key),
    }
}

/// The object literal (comments stripped, braces included) an app file exports as the app's options:
/// `export default {…}`, `export default X.from({…})` / `new X({…})` / `export default X` where `X` is declared as
/// one of those; else an `export const X = …` / `export const X: T = …` of one of those - the first whose type or
/// constructor names an `App`, else the first.
fn exported_object(src: &str) -> Option<String> {
    let src = strip_comments(src);
    for (i, _) in src.match_indices("export default") {
        if !statement_start(&src, i) {
            continue;
        }
        let expr = &src[i + "export default".len()..];
        if let Some((obj, _)) = value_object(expr) {
            return Some(obj.to_string());
        }
        let ident: String = expr.trim_start().chars().take_while(|c| is_ident_char(*c)).collect();
        if let Some((obj, _)) = (!ident.is_empty()).then(|| declared_value(&src, &ident)).flatten().and_then(value_object) {
            return Some(obj.to_string());
        }
    }
    let mut first = None;
    for kw in ["export const ", "export let ", "export var "] {
        for (i, _) in src.match_indices(kw) {
            if !statement_start(&src, i) {
                continue;
            }
            let rest = &src[i + kw.len()..];
            let name_len = rest.chars().take_while(|c| is_ident_char(*c)).map(char::len_utf8).sum::<usize>();
            let Some(eq) = assignment(&rest[name_len..]) else { continue };
            let annotation = &rest[name_len..name_len + eq];
            let Some((obj, callee)) = value_object(&rest[name_len + eq + 1..]) else { continue };
            if annotation.contains("App") || callee.contains("App") {
                return Some(obj.to_string());
            }
            if first.as_ref().is_none_or(|(at, _)| i < *at) {
                first = Some((i, obj.to_string()));
            }
        }
    }
    first.map(|(_, obj)| obj)
}

/// `at` starts a statement: the start of the file or a line, or after a `;` or `}`.
fn statement_start(src: &str, at: usize) -> bool {
    src[..at].trim_end_matches([' ', '\t']).chars().last().is_none_or(|c| matches!(c, '\n' | '\r' | ';' | '}'))
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The offset of the `=` that assigns a declaration's value in `s` (what follows a declared name: an optional type
/// annotation, then `=`), not one of `=>`, `==`, `<=`, `>=`, `!=`, nor one inside the annotation's brackets.
fn assignment(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut depth = 0usize;
    for (i, &c) in b.iter().enumerate() {
        let prev = i.checked_sub(1).map(|p| b[p]);
        let next = b.get(i + 1).copied();
        match c {
            b'{' | b'(' | b'[' | b'<' => depth += 1,
            b'}' | b')' | b']' => depth = depth.saturating_sub(1),
            b'>' if prev != Some(b'=') => depth = depth.saturating_sub(1),
            b';' if depth == 0 => return None,
            b'=' if depth == 0 && !matches!(prev, Some(b'=' | b'!' | b'<' | b'>')) && !matches!(next, Some(b'=' | b'>')) => return Some(i),
            _ => {}
        }
    }
    None
}

/// The value of a `const` / `let` / `var` `name` declared in `src`: the text after its `=`.
fn declared_value<'a>(src: &'a str, name: &str) -> Option<&'a str> {
    for kw in ["const ", "let ", "var "] {
        for (i, _) in src.match_indices(kw) {
            if src[..i].chars().last().is_some_and(is_ident_char) {
                continue;
            }
            let rest = src[i + kw.len()..].trim_start();
            let Some(after) = rest.strip_prefix(name) else { continue };
            if after.chars().next().is_some_and(is_ident_char) {
                continue;
            }
            if let Some(eq) = assignment(after) {
                return Some(&after[eq + 1..]);
            }
        }
    }
    None
}

/// The object literal an expression starts with (after whitespace): `{…}`, or the first argument of a call
/// `X.from({…})` / `new X({…})` / `defineX<T>({…})`; with the callee (empty for a bare literal).
fn value_object(expr: &str) -> Option<(&str, &str)> {
    let e = expr.trim_start();
    if e.starts_with('{') {
        return balanced(e).map(|o| (o, ""));
    }
    let e = e.strip_prefix("new ").map(str::trim_start).unwrap_or(e);
    let callee_len = e.chars().take_while(|c| is_ident_char(*c) || *c == '.').map(char::len_utf8).sum::<usize>();
    if callee_len == 0 {
        return None;
    }
    let (callee, mut rest) = e.split_at(callee_len);
    rest = rest.trim_start();
    if rest.starts_with('<') {
        let mut depth = 0usize;
        let end = rest.char_indices().find_map(|(i, c)| {
            match c {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(i)
        })?;
        rest = rest[end + 1..].trim_start();
    }
    let arg = rest.strip_prefix('(')?.trim_start();
    if !arg.starts_with('{') {
        return None;
    }
    balanced(arg).map(|o| (o, callee))
}

/// The balanced `{…}` `s` starts with (string and template literals skipped).
fn balanced(s: &str) -> Option<&str> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' {
                chars.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// An object literal's own properties: its text with whatever is nested in it (objects, arrays, call arguments)
/// blanked, line breaks kept, so a property found in it is a top-level one.
fn top_level_properties(obj: &str) -> String {
    let inner = obj.strip_prefix('{').and_then(|o| o.strip_suffix('}')).unwrap_or(obj);
    let mut out = String::with_capacity(inner.len());
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut chars = inner.chars();
    let keep = |out: &mut String, c: char, depth: usize| out.push(if depth == 0 || c == '\n' { c } else { ' ' });
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            keep(&mut out, c, depth);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    keep(&mut out, n, depth);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                keep(&mut out, c, depth);
            }
            '{' | '[' | '(' => {
                keep(&mut out, c, depth);
                depth += 1;
            }
            '}' | ']' | ')' => {
                depth = depth.saturating_sub(1);
                keep(&mut out, c, depth);
            }
            _ => keep(&mut out, c, depth),
        }
    }
    out
}

/// `[modifiers] key = '…'` on its own line (a class field).
fn class_field_string(src: &str, key: &str) -> Option<String> {
    for line in src.lines() {
        let mut t = line.trim_start();
        for m in ["public ", "readonly ", "static ", "override "] {
            t = t.strip_prefix(m).unwrap_or(t).trim_start();
            t = t.strip_prefix(m).unwrap_or(t).trim_start();
        }
        if let Some(rest) = t.strip_prefix(key) {
            let rest = rest.trim_start();
            let rest = rest.strip_prefix(':').map(|r| r.split_once('=').map(|(_, v)| v).unwrap_or("")).unwrap_or(rest);
            if let Some(v) = rest.trim_start().strip_prefix('=') {
                if let Some(s) = leading_string(v) {
                    return Some(s);
                }
            }
        }
    }
    None
}

/// The source of the class a `.bit-app` file instantiates as its default export (`export default new X()`,
/// X imported from a relative file).
fn default_export_class_source(dir: &Path, app_file: &str, src: &str) -> Option<String> {
    let i = src.find("export default new ")?;
    let class: String = src[i + "export default new ".len()..].chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$').collect();
    let line = src.lines().find(|l| l.trim_start().starts_with("import ") && l.contains(&class) && l.contains("from"))?;
    let q = line.rfind(['\'', '"'])?;
    let start = line[..q].rfind(['\'', '"'])? + 1;
    let spec = &line[start..q];
    if !spec.starts_with('.') {
        return None;
    }
    let base = dir.join(Path::new(app_file).parent().unwrap_or(Path::new(""))).join(spec);
    let stem = base.to_string_lossy().trim_end_matches(".js").to_string();
    [".ts", ".tsx", ".js", ".mjs", ".cjs"].iter().map(|ext| PathBuf::from(format!("{stem}{ext}"))).find(|p| p.is_file()).and_then(|p| fs::read_to_string(p).ok())
}

/// The app's `port: <n>`, read as [`app_option`] reads a string option.
fn app_port(src: &str) -> Option<u16> {
    let scope = exported_object(src).map(|o| top_level_properties(&o));
    let src = scope.as_deref().unwrap_or(src);
    let i = find_property(src, "port")?;
    let digits: String = src[i..].chars().skip_while(|c| c.is_whitespace()).take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn property_string(src: &str, key: &str) -> Option<String> {
    let i = find_property(src, key)?;
    leading_string(&src[i..])
}

/// Byte offset just after `key:` as an object property (not part of a longer identifier, not in a comment line).
fn find_property(src: &str, key: &str) -> Option<usize> {
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if !trimmed.starts_with("//") && !trimmed.starts_with('*') {
            let mut search = 0;
            while let Some(j) = line[search..].find(key) {
                let at = search + j;
                let before_ok = line[..at].chars().last().map_or(true, |c| !(c.is_alphanumeric() || c == '_' || c == '.' || c == '$'));
                let after = line[at + key.len()..].trim_start();
                let quoted_key = line[..at].ends_with('\'') || line[..at].ends_with('"');
                if before_ok && !quoted_key && after.starts_with(':') {
                    let colon = line[at + key.len()..].find(':').unwrap();
                    return Some(offset + at + key.len() + colon + 1);
                }
                search = at + key.len();
            }
        }
        offset += line.len();
    }
    None
}

/// A string literal at the start of `s` (after whitespace).
fn leading_string(s: &str) -> Option<String> {
    let s = s.trim_start();
    let q = s.chars().next().filter(|c| matches!(c, '\'' | '"' | '`'))?;
    let end = s[1..].find(q)?;
    Some(s[1..1 + end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An env extending another without its own `apps()` provides the base's types - also a workspace env not compiled
    /// yet (its `*.bit-env.ts` source, no dist) extending an installed one; an env overriding `apps()` doesn't inherit.
    #[test]
    fn env_app_types_follow_extends() {
        let root = std::env::temp_dir().join(format!("bitx-apps-env-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let write = |p: &str, s: &str| {
            let p = root.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, s).unwrap();
        };
        let pj = |n: &str| format!(r#"{{ "name": "{n}", "version": "1.0.0" }}"#);
        write("node_modules/@a/app-type/package.json", &pj("@a/app-type"));
        write("node_modules/@a/app-type/dist/x.app-type.js", "const name = o.name || 'rn-app';\n");
        write("node_modules/@a/base/package.json", &pj("@a/base"));
        write("node_modules/@a/base/dist/base.bit-env.js", "const t = require(\"@a/app-type\");\nclass Base {\n  apps() {\n    return [t.from()];\n  }\n}\n");
        write("node_modules/@a/mid/package.json", &pj("@a/mid"));
        write("node_modules/@a/mid/dist/mid.bit-env.js", "const b = require(\"@a/base\");\n// apps() comes from Base\nclass Mid extends b.Base {}\n");
        write("node_modules/@a/own/package.json", &pj("@a/own"));
        write("node_modules/@a/own/dist/own.bit-env.js", "const b = require(\"@a/base\");\nclass Own extends b.Base {\n  apps() {\n    return [];\n  }\n}\n");
        // a workspace env, source only
        write("envs/my-env/package.json", &pj("@ws/my-env"));
        write("envs/my-env/my-env.bit-env.ts", "import { Mid } from '@a/mid';\n\nexport class MyEnv extends Mid {}\n");
        assert!(env_provides_app_type(&root.join("node_modules/@a/base"), "rn-app"));
        assert!(env_provides_app_type(&root.join("node_modules/@a/mid"), "rn-app"));
        assert!(env_provides_app_type(&root.join("envs/my-env"), "rn-app"));
        assert!(!env_provides_app_type(&root.join("node_modules/@a/own"), "rn-app"));
        assert!(!env_provides_app_type(&root.join("node_modules/@a/base"), "other-app"));
        let _ = fs::remove_dir_all(&root);
    }
    #[test]
    fn statics() {
        assert_eq!(class_field_string("class A {\n  /** name */\n  readonly name = 'default-gateway'\n}", "name").as_deref(), Some("default-gateway"));
        assert_eq!(class_field_string("class B {\n  name = 'bit-app';\n}", "name").as_deref(), Some("bit-app"));
        let src = "import x from 'y';\n// name: 'nope'\nexport const A: Opts = {\n  name: 'community-cloud',\n  port: 3000,\n  appName: 'x',\n};";
        assert_eq!(app_name(src).as_deref(), Some("community-cloud"));
        assert_eq!(app_port(src), Some(3000));
        let svelte = "import { SvelteApp } from '@acme/svelte-app-type';\n\nexport default SvelteApp.from({\n  appName: 'my-svelte-app',\n  entry: './my-svelte-app.app-root'\n});";
        assert_eq!(app_name(svelte).as_deref(), Some("my-svelte-app"));
        assert_eq!(application_type("node-app", "").as_deref(), Some("node"));
        assert_eq!(application_type("react-app", "").as_deref(), Some("react-common-js"));
        assert_eq!(application_type("bit-app", "export default new App({ name: 'x' });"), None);
        assert_eq!(application_type("bit-app", "class G {\n  readonly applicationType = 'gateway'\n}").as_deref(), Some("gateway"));
        assert_eq!(application_type("bit-app", "const o = {\n  name: 'x',\n  applicationType: 'svc',\n};").as_deref(), Some("svc"));
        assert_eq!(application_type("react-native-app", "").as_deref(), Some("react-native-app"));
        assert_eq!(
            registered_app_types("const t = new NodeAppType('node-app', env); x = new CloudAppType(react?.getReactAppType('bit-cloud'), c);"),
            vec!["node-app".to_string(), "bit-cloud".to_string()]
        );
        assert_eq!(app_file_type("src/community-cloud.bit-cloud.ts"), Some("bit-cloud"));
        assert_eq!(app_file_type("index.ts"), None);
        assert_eq!(app_file_type("Foo.Bar.tsx"), None);
        assert_eq!(
            imported_packages("import { A } from '@acme/x.cloud/dist/a';\nimport './s.css';\nconst p = require(\"path\");\nimport b from 'lodash';"),
            vec!["@acme/x.cloud".to_string(), "lodash".to_string(), "path".to_string()]
        );
        assert_eq!(imported_packages("// import { X } from '@acme/off';\n/* import '@acme/block'; */\nimport { Y } from '@acme/on'; // from 'trailing'\nconst u = 'http://x';"), vec!["@acme/on".to_string()]);
        assert_eq!(app_type_name("class C {\n  constructor(r) {\n    this.r = r;\n    _defineProperty(this, \"name\", 'bit-cloud');\n  }\n}").as_deref(), Some("bit-cloud"));
        assert_eq!(app_type_name("class C {\n  constructor() {\n    this.name = 'svc';\n  }\n}").as_deref(), Some("svc"));
        assert_eq!(app_type_name("export class C {\n  name = 'edge';\n}").as_deref(), Some("edge"));
    }

    /// The app's name, type and port come from the object the file exports, its own properties only: not from a
    /// helper object above it, nor from an object nested in it.
    #[test]
    fn options_from_exported_object() {
        // a named dev-server middleware above the typed options
        let rspack = "import type { ReactRspackAppOptions } from '@acme/rspack';\n\nconst relayGuard = {\n  name: 'api-relay-guard',\n  path: '/api-relay',\n  port: 9999,\n  middleware: (req, res, next) => next(),\n};\n\nexport const MyApp: ReactRspackAppOptions = {\n  name: 'my-app',\n  entry: [require.resolve('./my-app.app-root')],\n  port: 3000,\n  devServer: { setupMiddlewares: (m) => [relayGuard, ...m] },\n};\n\nexport default MyApp;\n";
        assert_eq!(app_name(rspack).as_deref(), Some("my-app"));
        assert_eq!(app_port(rspack), Some(3000));
        // `export default X.from({ … })` with a named helper above
        let from = "const helper = { name: 'helper' };\nconst applicationType = { applicationType: 'nope' };\n\nexport default NodeApp.from({\n  name: 'api',\n  applicationType: 'svc',\n  main: './api.app-root.js',\n});";
        assert_eq!(app_name(from).as_deref(), Some("api"));
        assert_eq!(application_type("bit-app", from).as_deref(), Some("svc"));
        // a nested `name` (a plugin's) isn't the app's: no top-level name, so `appName`
        let nested = "export const App: Opts = {\n  plugins: [{ name: 'plugin' }, new P({ name: 'p2' })],\n  options: {\n    name: 'inner',\n  },\n  appName: 'outer-app',\n};";
        assert_eq!(app_name(nested).as_deref(), Some("outer-app"));
        assert_eq!(application_type("bit-app", "export default new App({\n  meta: { applicationType: 'inner' },\n});"), None);
        // `export default new X({ … })`, and `export default X` of a `X.from({ … })` declaration
        assert_eq!(app_name("const p = { name: 'proxy' };\nexport default new MyApp({ name: 'svc' });").as_deref(), Some("svc"));
        assert_eq!(app_name("const p = { name: 'proxy' };\nconst app = SvelteApp.from({\n  appName: 'sv',\n});\nexport default app;").as_deref(), Some("sv"));
        // an exported helper: the export whose type names an App wins
        assert_eq!(app_name("export const guard = { name: 'guard' };\nexport const Web: ReactAppOptions = { name: 'web' };").as_deref(), Some("web"));
        // a typed `const` (not exported) the file default-exports by name, after a named middleware with a `path`,
        // and functions with object literals of their own above it
        let typed_default = "const esmRequire = createRequire(import.meta.url);\nfunction readToken() {\n  return process.env.T;\n}\nconst apiRelay = {\n  context: ['/api-relay/graphql'],\n  target: 'https://api.example.com',\n  on: { proxyReq: (r) => r.setHeader('a', readToken()) },\n};\nfunction isAllowed(origin) {\n  return !origin;\n}\nconst relayGuard = {\n  name: 'api-relay-guard',\n  path: '/api-relay',\n  middleware: (req, res, next) => next(),\n};\n\nconst webApp: ReactRspackAppOptions = {\n  name: 'web-app',\n  clientRoot: esmRequire.resolve('./client.app-root.js'),\n  ssr: false,\n  deploy: Pages.deploy({ projectName: 'web-app', domains: { staging: 'pre.example.com' } }),\n  transformers: [\n    (c) => {\n      c.raw.devServer.setupMiddlewares = (m) => { m.unshift(relayGuard); return m; };\n      return c;\n    },\n  ],\n};\n\nexport default webApp;\n";
        assert_eq!(app_name(typed_default).as_deref(), Some("web-app"));
        // a type annotation with `=>` and `;` in it
        assert_eq!(app_name("const h = { name: 'h' };\nexport const A: { f: () => void; name: string } = { name: 'a', f: () => {} };").as_deref(), Some("a"));
        // no exported object: the first `name` in the file, as before
        assert_eq!(app_name("const opts = {\n  name: 'plain',\n};\nmodule.exports = opts;").as_deref(), Some("plain"));
        assert_eq!(application_type("bit-app", "const o = {\n  name: 'x',\n  applicationType: 'svc',\n};").as_deref(), Some("svc"));
        // a commented-out export isn't one
        assert_eq!(app_name("const a = { name: 'real' };\n// export default { name: 'old' };").as_deref(), Some("real"));
    }
}
