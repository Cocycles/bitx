//! Apps: workspace components with an app-type file (`*.<type>.*`, scopes/harmony/application). Legacy loads
//! every app as an aspect to learn its name; here it is read statically from the app file, no env loaded.
//!
//! In a manifest-mode workspace, a package that is an app or a service (units' kind) and has a `dev` (else `start`)
//! script is an app too, of type `package-script`: `bitx run` runs that script, as `npm run` does. A package with
//! an app file is the app its file declares.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use globset::{Glob, GlobSet, GlobSetBuilder};
use rayon::prelude::*;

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
    // `<name>.<type>-app.<js|ts…>` (hope-mobile.react-native-app.js)
    for fs_list in &files {
        for f in fs_list {
            let base = f.rsplit('/').next().unwrap_or(f);
            let parts: Vec<&str> = base.split('.').collect();
            if parts.len() >= 3 && ["ts", "tsx", "js", "jsx", "mjs", "cjs"].contains(&parts[parts.len() - 1]) {
                let t = parts[parts.len() - 2];
                if t.ends_with("-app") && t.len() > 4 && t.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
                    types.insert(t.to_string());
                }
            }
        }
    }
    let types: Vec<String> = types.into_iter().collect();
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
                let env = repo
                    .as_ref()
                    .and_then(|r| ModelComponent::load(r, &id).ok().flatten().map(|m| (r, m)))
                    .and_then(|(r, m)| m.resolve(e.version()).and_then(|h| Version::load(r, &h).ok().flatten()))
                    .and_then(|v| v.env());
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
        id,
    })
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

/// The app's `name: '…'`: the first `name` property in the file (the app options object), or a class
/// field `name = '…'` (`readonly name = 'default-gateway'`); else an `appName: '…'` option, which app types such as
/// Svelte's and Vue's make the app instance's name (`new SvelteApp(options.appName, …)`, the name Bit registers).
fn app_name(src: &str) -> Option<String> {
    property_string(src, "name").or_else(|| class_field_string(src, "name")).or_else(|| property_string(src, "appName"))
}

/// The type an app of type `t` reports (`app.applicationType`): node and react apps set theirs; a generic
/// bit-app has one only when its source sets `applicationType` (an options property or a class field).
fn application_type(t: &str, src: &str) -> Option<String> {
    match t {
        "node-app" => Some("node".into()),
        "react-app" => Some("react-common-js".into()),
        "bit-app" => property_string(src, "applicationType").or_else(|| class_field_string(src, "applicationType")),
        other => Some(other.into()),
    }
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

fn app_port(src: &str) -> Option<u16> {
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
    }
}
