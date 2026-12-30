//! Classify a component's imports into component and package dependencies.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::RwLock;

use anyhow::Result;

use super::{is_builtin, is_relative, package_name, scan_file, style_file_lookup};
use crate::models::ComponentId;
use crate::workspace::files::ComponentFile;

/// Default package name of a component: `@<owner>/<scope-name>.<name with / → .>`
/// (components/modules/component-package-name/component-id-to-package-name.ts).
/// Names set by the workspace (`teambit.pkg/pkg` config `packageJson.name`; in manifest mode the
/// package.json `name`), registered when the workspace's components are loaded.
static CONFIGURED: RwLock<Option<HashMap<ComponentId, String>>> = RwLock::new(None);

pub fn set_configured_package_names(names: HashMap<ComponentId, String>) {
    *CONFIGURED.write().unwrap() = Some(names);
}

/// `packageJson.name` of a `teambit.pkg/pkg` config, placeholders filled in (`{name}` with `/` → `.`,
/// `{scope}`, `{scopeId}`, `{owner}`), like replacePlaceHolderForPackageValue.
pub fn configured_package_name(id: &ComponentId, pkg_config: &serde_json::Value) -> Option<String> {
    let template = pkg_config["packageJson"]["name"].as_str()?;
    let (owner, scope) = id.scope.split_once('.').unwrap_or(("", id.scope.as_str()));
    Some(
        template
            .replace("{name}", &id.name.replace('/', "."))
            .replace("{scopeId}", &id.scope)
            .replace("{scope}", scope)
            .replace("{owner}", owner),
    )
}

/// The name the workspace configures for one of its components now (pkg config, package.json `name`),
/// if any: it wins over the name the component's last version recorded, so a renamed package links
/// under its new name before it's snapped again.
pub fn workspace_package_name(id: &ComponentId) -> Option<String> {
    CONFIGURED.read().unwrap().as_ref().and_then(|m| m.get(id)).cloned()
}

pub fn component_package_name(id: &ComponentId) -> String {
    if let Some(n) = CONFIGURED.read().unwrap().as_ref().and_then(|m| m.get(id)) {
        return n.clone();
    }
    default_package_name(id)
}

/// The name legacy derives from the id alone.
pub fn default_package_name(id: &ComponentId) -> String {
    let name = id.name.replace('/', ".");
    match id.scope.split_once('.') {
        Some((owner, scope_name)) => format!("@{owner}/{scope_name}.{name}"),
        None if id.scope.is_empty() => format!("@bit/{name}"),
        // the scope is the owner (bindingPrefix "@<scope>"), and isn't repeated in the name
        None => format!("@{}/{name}", id.scope),
    }
}

/// What the workspace knows about its components, for classification.
pub struct WorkspaceComponents {
    by_package: HashMap<String, ComponentId>,
    /// (rootDir + "/", id), longest first
    by_dir: Vec<(String, ComponentId)>,
}

impl WorkspaceComponents {
    pub fn new(items: impl IntoIterator<Item = (ComponentId, String)>) -> Self {
        let mut by_package = HashMap::new();
        let mut by_dir = Vec::new();
        for (id, root_dir) in items {
            by_package.insert(component_package_name(&id), id.clone());
            by_dir.push((format!("{root_dir}/"), id));
        }
        by_dir.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        Self { by_package, by_dir }
    }

    /// Register an extra package name (e.g. a custom `packageName`) for a component.
    pub fn add_package(&mut self, name: String, id: ComponentId) {
        self.by_package.insert(name, id);
    }

    fn component_at(&self, ws_rel: &str) -> Option<&ComponentId> {
        self.by_dir.iter().find(|(d, _)| ws_rel.starts_with(d.as_str())).map(|(_, id)| id)
    }
}

#[derive(Debug, Default, Clone)]
pub struct Detected {
    pub components: BTreeSet<ComponentId>,
    pub packages: BTreeSet<String>,
    /// relative imports that reach into another component's directory
    pub relative_to_component: BTreeSet<(String, ComponentId)>,
    /// files we have no scanner for
    pub unscanned: usize,
}

/// Detect a component's dependencies from its files.
pub fn detect(
    ws_root: &Path,
    root_dir: &str,
    own_id: &ComponentId,
    files: &[ComponentFile],
    ws: &WorkspaceComponents,
) -> Result<Detected> {
    let mut d = Detected::default();
    for f in files {
        let Ok(src) = std::fs::read_to_string(&f.abs) else {
            d.unscanned += 1;
            continue;
        };
        let Some(specs) = scan_file(&f.relative_path, &src) else {
            d.unscanned += 1;
            continue;
        };
        let file_dir = match f.relative_path.rsplit_once('/') {
            Some((dir, _)) => format!("{root_dir}/{dir}"),
            None => root_dir.to_string(),
        };
        for spec in specs {
            if is_builtin(&spec) {
                continue;
            }
            // a Sass / Less file's bare `@use 'extends.scss'` of a file next to it (legacy's sass-lookup)
            let style_target = (!is_relative(&spec)).then(|| style_file_lookup(ws_root, root_dir, &format!("{root_dir}/{}", f.relative_path), &spec)).flatten();
            if is_relative(&spec) || style_target.is_some() {
                let target = style_target.unwrap_or_else(|| normalize(&format!("{file_dir}/{spec}")));
                if let Some(other) = ws.component_at(&format!("{target}/")).or_else(|| ws.component_at(&target)) {
                    if other != own_id {
                        d.relative_to_component.insert((f.relative_path.clone(), other.clone()));
                        d.components.insert(other.clone());
                    }
                }
                continue;
            }
            // css/sass url-ish and virtual specifiers aren't packages
            if spec.contains(':') || spec.starts_with('/') || spec.starts_with('~') && spec.len() == 1 {
                continue;
            }
            let spec = spec.strip_prefix('~').unwrap_or(&spec);
            let name = package_name(spec).to_string();
            if name.is_empty() {
                continue;
            }
            match ws.by_package.get(&name) {
                Some(id) if id == own_id => {}
                Some(id) => {
                    d.components.insert(id.clone());
                }
                None => {
                    d.packages.insert(name);
                }
            }
        }
    }
    Ok(d)
}

/// Resolve `.` and `..` segments in a linux path.
fn normalize(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn package_names() {
        assert_eq!(component_package_name(&ComponentId::new("teambit.react", "ui/button")), "@teambit/react.ui.button");
        assert_eq!(default_package_name(&ComponentId::new("remote", "hello")), "@remote/hello");
        let cfg = serde_json::json!({ "packageJson": { "name": "@{owner}/{scope}-{name}" } });
        assert_eq!(configured_package_name(&ComponentId::new("acme.web", "ui/card"), &cfg).as_deref(), Some("@acme/web-ui.card"));
        assert_eq!(normalize("a/b/../c/./d"), "a/c/d");
    }
}
