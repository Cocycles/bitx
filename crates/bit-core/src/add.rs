//! `bitx add` (legacy tracker): directories become components in `.bitmap` - their name, scope and main file
//! decided like legacy's `bit add`. Files aren't touched.

use crate::platform::Canonical;
use crate::program::BIT;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::models::ComponentId;
use crate::workspace::bitmap::BitMapEntry;
use crate::workspace::files::{component_files, WorkspaceIgnore};
use crate::workspace::Workspace;

#[derive(Default)]
pub struct AddOptions {
    /// directories, relative to `cwd`
    pub paths: Vec<String>,
    pub cwd: std::path::PathBuf,
    /// the component's name (one directory only)
    pub id: Option<String>,
    pub main: Option<String>,
    pub namespace: Option<String>,
    pub scope: Option<String>,
    pub env: Option<String>,
    /// `--root`: track the workspace root itself (the workspace-root component, rootDir ".")
    pub root: bool,
}

/// The env of a workspace-root component no env was configured for (legacy WORKSPACE_ROOT_ENV).
pub const WORKSPACE_ROOT_ENV: &str = "teambit.harmony/empty-env";

pub struct Added {
    /// `<defaultScope>/<name>`
    pub id: String,
    pub root_dir: String,
    pub main_file: String,
    pub files: Vec<String>,
    /// the directory was tracked already
    pub existed: bool,
}

/// legacy DEFAULT_INDEX_EXTS, in order
const INDEX_EXTS: [&str; 12] = [
    "js", "ts", "jsx", "tsx", "cjs", "mjs", "mts", "cts", "css", "scss", "less", "sass",
];
const ANGULAR_ENTRY_POINTS: [&str; 2] = ["public-api.ts", "public_api.ts"];

pub fn add(ws: &Workspace, opts: &AddOptions) -> Result<Vec<Added>> {
    if opts.paths.is_empty() {
        bail!("specify the directories to track as components");
    }
    if opts.id.is_some() && opts.paths.len() > 1 {
        bail!("--id names one component: add one directory at a time with it");
    }
    let mut bitmap = ws.bitmap()?;
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let default_scope = match &opts.scope {
        Some(s) => s.clone(),
        None => ws
            .default_scope()?
            .ok_or_else(|| anyhow!("workspace.jsonc has no defaultScope: pass --scope"))?,
    };
    // legacy's add-cmd and BitId checks on an explicit id
    if opts.id.is_some() && opts.namespace.is_some() {
        bail!("please use either [id] or [namespace] to add a particular component - they cannot be used together");
    }
    if let Some(id) = &opts.id {
        if id.contains('@') {
            bail!("please remove the version part from the specified id {id} and try again");
        }
        let name = id.trim_matches('/');
        let valid = !name.is_empty()
            && !name.contains("//")
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_/".contains(c));
        if !valid {
            bail!("error: \"{id}\" is invalid, component IDs can only contain alphanumeric, lowercase characters, and the following [\"-\", \"_\", \"/\"]");
        }
    }
    let mut out = Vec::new();
    let has_root = bitmap
        .entries
        .iter()
        .any(|e| e.root_dir() == crate::workspace::files::WORKSPACE_ROOT_DIR);
    let rel_of = |raw: &str| -> Result<String> {
        let abs = opts.cwd.join(raw);
        let rel = abs
            .canonical()
            .ok()
            .and_then(|a| {
                a.strip_prefix(ws.root.canonical().ok()?)
                    .ok()
                    .map(|p| p.to_path_buf())
            })
            .ok_or_else(|| anyhow!("\"{raw}\" isn't a directory in the workspace"))?;
        Ok(rel
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string())
    };
    // --root guards both ways (legacy): the workspace root is tracked only with it (unless it is tracked already),
    // and it tracks nothing but the root
    let tracks_root = opts
        .paths
        .iter()
        .any(|p| rel_of(p).is_ok_and(|r| r.is_empty()));
    if tracks_root && !opts.root && !has_root {
        bail!("unable to track the workspace root without the --root flag.\nif that is what you want, run \"{BIT} add . --root\". to track a component, pass its directory, e.g. \"{BIT} add my-component\"");
    }
    if opts.root && !tracks_root {
        bail!("the --root flag tracks the workspace root, but none of the given paths is the workspace root.\nrun \"{BIT} add . --root\" from the workspace root, or drop the flag to track the given paths as ordinary components");
    }
    for raw in &opts.paths {
        let abs = opts.cwd.join(raw);
        let root_dir = rel_of(raw)?;
        let is_root = root_dir.is_empty();
        let root_dir = if is_root {
            crate::workspace::files::WORKSPACE_ROOT_DIR.to_string()
        } else {
            root_dir
        };
        if !abs.is_dir() {
            bail!("\"{raw}\" isn't a directory: {BIT} add tracks directories");
        }
        let roots: Vec<String> = bitmap
            .entries
            .iter()
            .map(|e| e.root_dir().to_string())
            .collect();
        let existing = bitmap
            .entries
            .iter()
            .find(|e| e.root_dir() == root_dir)
            .cloned();
        // (the workspace root contains every component by definition)
        if existing.is_none() && !is_root {
            if let Some(parent) = bitmap
                .entries
                .iter()
                .find(|e| root_dir.starts_with(&format!("{}/", e.root_dir())))
            {
                bail!(
                    "components can't be nested under other components. unable to create a component in directory \"{root_dir}\" which is nested under component \"{}\".\nchoose a different directory",
                    parent.id()
                );
            }
            if let Some(child) = bitmap
                .entries
                .iter()
                .find(|e| e.root_dir().starts_with(&format!("{root_dir}/")))
            {
                bail!("unable to create a component in directory \"{root_dir}\": it contains component \"{}\" (components can't be nested)", child.id());
            }
        }
        let nested: Vec<String> = if is_root {
            Vec::new()
        } else {
            roots
                .iter()
                .filter(|d| d.starts_with(&format!("{root_dir}/")))
                .cloned()
                .collect()
        };
        let files: Vec<String> = component_files(&ignore, &root_dir, &nested)?
            .into_iter()
            .map(|f| f.relative_path)
            .collect();
        if files.is_empty() {
            bail!("directory \"{root_dir}\" is empty, no files to add");
        }
        // the name: the existing one, --id, or the directory's name; a namespace in front
        let base_name = match (&existing, &opts.id) {
            (Some(e), None) => e.name().to_string(),
            (_, Some(id)) => id.trim_matches('/').to_string(),
            (None, None) if is_root => {
                bail!("the workspace-root component needs a name: {BIT} add . --root -i <name>")
            }
            (None, None) => valid_id_chunk(root_dir.rsplit('/').next().unwrap_or(&root_dir)),
        };
        let name = match &opts.namespace {
            Some(ns) if existing.is_none() || opts.id.is_some() => {
                format!("{}/{base_name}", valid_id_chunk(ns.trim_matches('/')))
            }
            _ => base_name,
        };
        // (a workspace variant's `defaultScope` for the directory, unless --scope says otherwise - legacy)
        let variant_scope = opts
            .scope
            .is_none()
            .then(|| ws.config().ok().flatten())
            .flatten()
            .and_then(|cfg| {
                crate::fs_version::variant_aspect_config(
                    &cfg,
                    &ComponentId::new("", &name),
                    &root_dir,
                    "defaultScope",
                )
                .and_then(|v| v.as_str().map(String::from))
            });
        let scope = existing
            .as_ref()
            .map(|e| e.default_scope().to_string())
            .filter(|s| !s.is_empty() && opts.scope.is_none())
            .or(variant_scope)
            .unwrap_or_else(|| default_scope.clone());
        if existing.is_none() {
            if let Some(taken) = bitmap
                .entries
                .iter()
                .find(|e| e.name() == name && (e.default_scope() == scope || e.scope() == scope))
            {
                bail!("component \"{scope}/{name}\" is already tracked (in \"{}\"): pass --id to name this one differently", taken.root_dir());
            }
        }
        let immediate_dir = root_dir.rsplit('/').next().unwrap_or(&root_dir);
        // --main relative to the workspace (legacy accepts `src/index.js` for the component in `src`)
        // (legacy's {PARENT} placeholder: the component directory's name)
        let main = opts
            .main
            .as_deref()
            .map(|m| m.replace('\\', "/").replace("{PARENT}", immediate_dir))
            .map(|m| {
                m.strip_prefix(&format!("{root_dir}/"))
                    .map(String::from)
                    .unwrap_or(m)
            });
        // the root has no entry point: workspace.jsonc, the file that makes the directory a workspace, stands in
        let root_default = (is_root
            && main.is_none()
            && existing.is_none()
            && files.iter().any(|f| f == "workspace.jsonc"))
        .then(|| "workspace.jsonc".to_string());
        let main_file = root_default.or_else(|| main_file(&files, main.as_deref(), existing.as_ref().map(|e| e.main_file()), immediate_dir)).ok_or_else(|| {
            anyhow!("the component {scope}/{name} does not contain a main file.\nadd an index file (index.[{}]) or pass --main", INDEX_EXTS.join(", "))
        })?;
        let mut value = existing.as_ref().map(|e| e.value.clone()).unwrap_or_else(|| json!({ "name": name, "scope": "", "version": "", "defaultScope": scope, "mainFile": main_file, "rootDir": root_dir }));
        value["mainFile"] = main_file.clone().into();
        // the root's env: the configured one, else the empty env (the same two entries `env set` writes)
        let configured_env =
            opts.env.is_some() || value["config"].get("teambit.envs/envs").is_some();
        if is_root && !configured_env {
            let config = value
                .as_object_mut()
                .unwrap()
                .entry("config")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(c) = config.as_object_mut() {
                c.insert(WORKSPACE_ROOT_ENV.into(), json!({}));
                c.insert(
                    "teambit.envs/envs".into(),
                    json!({ "env": WORKSPACE_ROOT_ENV }),
                );
            }
        }
        if let Some(env) = &opts.env {
            let bare = env.split('@').next().unwrap_or(env);
            let config = value
                .as_object_mut()
                .unwrap()
                .entry("config")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(c) = config.as_object_mut() {
                c.insert(env.clone(), json!({}));
                c.insert("teambit.envs/envs".into(), json!({ "env": bare }));
            }
        }
        let key = existing
            .as_ref()
            .map(|e| e.key.clone())
            .unwrap_or_else(|| name.clone());
        bitmap.entries.retain(|e| e.root_dir() != root_dir);
        bitmap.entries.push(BitMapEntry { key, value });
        out.push(Added {
            id: format!("{scope}/{name}"),
            root_dir,
            main_file,
            files,
            existed: existing.is_some(),
        });
    }
    ws.write_bitmap(&bitmap)?;
    // a component the scope already has (re-added after export): at the scope's version, not new (legacy)
    if let Ok(repo) = crate::repo::Repository::open(&ws.scope_path) {
        let mut bitmap = ws.bitmap()?;
        crate::status::sync_bitmap_with_scope(ws, &mut bitmap, &repo)?;
    }
    // like legacy: the new components' packages in node_modules right away (installing packages is separate)
    let ids: Vec<String> = out
        .iter()
        .filter(|a| a.root_dir != crate::workspace::files::WORKSPACE_ROOT_DIR)
        .map(|a| a.id.clone())
        .collect();
    if !ids.is_empty() {
        if let Err(e) = crate::install::link(ws, &ids, None) {
            crate::progress::log(&format!("add: linking: {e:#}"));
        }
    }
    Ok(out)
}

/// legacy determineMainFile: the existing one, --main, the only file, `index.<ext>`, `<dir>.<ext>`, Angular's
/// entry point.
fn main_file(
    files: &[String],
    main: Option<&str>,
    existing: Option<&str>,
    immediate_dir: &str,
) -> Option<String> {
    let search = |wanted: &str| -> Option<String> {
        if let Some(f) = files.iter().find(|f| *f == wanted) {
            return Some(f.clone());
        }
        // by file name, the closest to the root
        let mut by_name: Vec<&String> = files
            .iter()
            .filter(|f| f.rsplit('/').next() == Some(wanted))
            .collect();
        by_name.sort_by_key(|f| f.matches('/').count());
        by_name.first().map(|f| (*f).clone())
    };
    if let Some(m) = main {
        return search(&m.replace('\\', "/"));
    }
    if let Some(e) = existing.filter(|e| !e.is_empty() && files.iter().any(|f| f == e)) {
        return Some(e.to_string());
    }
    if files.len() == 1 {
        return Some(files[0].clone());
    }
    INDEX_EXTS
        .iter()
        .find_map(|ext| search(&format!("index.{ext}")))
        .or_else(|| {
            INDEX_EXTS
                .iter()
                .find_map(|ext| search(&format!("{immediate_dir}.{ext}")))
        })
        .or_else(|| ANGULAR_ENTRY_POINTS.iter().find_map(|f| search(f)))
}

#[cfg(test)]
mod tests {
    fn files(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn main_file_strategies() {
        assert_eq!(
            super::main_file(&files(&["a.ts"]), None, None, "x").as_deref(),
            Some("a.ts")
        );
        assert_eq!(
            super::main_file(&files(&["a.ts", "index.tsx", "index.ts"]), None, None, "x")
                .as_deref(),
            Some("index.ts")
        );
        assert_eq!(
            super::main_file(&files(&["button.tsx", "utils.ts"]), None, None, "button").as_deref(),
            Some("button.tsx")
        );
        assert_eq!(
            super::main_file(&files(&["button.tsx", "utils.ts"]), None, None, "no-index"),
            None
        );
        assert_eq!(
            super::main_file(&files(&["foo.ts", "bar.ts"]), Some("bar.ts"), None, "x").as_deref(),
            Some("bar.ts")
        );
        assert_eq!(
            super::main_file(&files(&["src/public-api.ts", "a.ts"]), None, None, "x").as_deref(),
            Some("src/public-api.ts")
        );
    }
}

/// legacy BitId.getValidIdChunk: a chunk that isn't a valid id chunk loses its dots, its spaces become dashes, and
/// it's decamelized with dashes (`myComp` → `my-comp`, `A1` → `a1`).
pub fn valid_id_chunk(chunk: &str) -> String {
    let valid = |c: &str| {
        !c.is_empty()
            && c.chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || "$-_!/".contains(ch))
    };
    if valid(chunk) {
        return chunk.to_string();
    }
    let s = chunk.replace('.', "").replace(' ', "-");
    // decamelize (v1): aB → a-B, then ABc → A-Bc, then lower case
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars
                .get(i + 1)
                .is_some_and(|n| n.is_lowercase() || n.is_ascii_digit());
            if prev.is_lowercase() || prev.is_ascii_digit() || (prev.is_uppercase() && next_lower) {
                out.push('-');
            }
        }
        out.push(c);
    }
    out.to_lowercase()
}

#[cfg(test)]
mod valid_chunk_tests {
    use super::valid_id_chunk;

    #[test]
    fn decamelizes_like_legacy() {
        assert_eq!(valid_id_chunk("A1"), "a1");
        assert_eq!(valid_id_chunk("myComp"), "my-comp");
        assert_eq!(valid_id_chunk("MyComp"), "my-comp");
        assert_eq!(valid_id_chunk("XMLParser"), "xml-parser");
        assert_eq!(valid_id_chunk("my comp.js"), "my-compjs");
        assert_eq!(valid_id_chunk("ok-name"), "ok-name");
    }
}
