//! Which files belong to a component, and their Bit file hashes.
//! Mirrors `getFilesByDir` in components/legacy/bit-map/component-map.ts.

use std::path::{Path, PathBuf};

use anyhow::Result;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::hash::sha1_hex;

/// Never tracked (`ALWAYS_IGNORE_LIST`).
pub const ALWAYS_IGNORE: &[&str] =
    &["**/.DS_Store", "**/.env", "**/.env.local", "**/.env.**.local", "**/component.json", "**/node_modules/**"];
/// Files Bit generates (`BIT_GENERATED_IGNORE_LIST`), unless `trackAllFiles`.
pub const BIT_GENERATED_IGNORE: &[&str] = &["package.json", "**/package-lock.json", "**/yarn.lock"];
/// Ignored only at a component's root (`IGNORE_ROOT_ONLY_LIST`).
pub const IGNORE_ROOT_ONLY: &[&str] = &[
    "tsconfig.json",
    ".eslintrc.json",
    ".prettierrc.cjs",
    ".oxlintrc.json",
    ".oxlintrc.jsonc",
    "oxlint.config.ts",
    "oxlint.config.js",
];
/// Directories never descended into (`SCAN_IGNORE_LIST`, and bitx's own core builds' folder).
const SCAN_SKIP_DIRS: &[&str] = &["node_modules", ".bit", ".git", ".bitTmp", ".bitx-core-build"];

/// The workspace-level ignore rules: the root .bitignore (else .gitignore), Bit's own lists and workspace.jsonc's
/// `ignoredFiles` (legacy getIgnoreListHarmony).
pub struct WorkspaceIgnore {
    matcher: Gitignore,
    root: PathBuf,
    track_all_files: bool,
}

impl WorkspaceIgnore {
    /// The workspace root the rules apply under.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `track_all_files`: also the files Bit generates - asked for here, or by workspace.jsonc's
    /// `teambit.workspace/workspace.trackAllFiles`.
    pub fn new(root: &Path, track_all_files: bool) -> Result<Self> {
        let config = std::fs::read_to_string(root.join(super::WORKSPACE_JSONC)).ok().and_then(|s| super::jsonc::parse(&s).ok());
        let ws_config = config.as_ref().map(|c| &c["teambit.workspace/workspace"]);
        let track_all_files = track_all_files || ws_config.is_some_and(|c| c["trackAllFiles"] == true);
        let mut b = GitignoreBuilder::new(root);
        // a .bitignore replaces the .gitignore (legacy retrieveUserIgnoreList)
        let bitignore = root.join(".bitignore");
        let user = if bitignore.is_file() { bitignore } else { root.join(".gitignore") };
        if user.is_file() {
            if let Some(e) = b.add(&user) {
                return Err(e.into());
            }
        }
        for pat in ws_config.and_then(|c| c["ignoredFiles"].as_array()).into_iter().flatten().filter_map(|p| p.as_str()) {
            b.add_line(None, pat)?;
        }
        let bit_lists: Vec<&str> = if track_all_files {
            ALWAYS_IGNORE.to_vec()
        } else {
            ALWAYS_IGNORE.iter().chain(BIT_GENERATED_IGNORE).copied().collect()
        };
        for pat in bit_lists {
            b.add_line(None, pat)?;
        }
        Ok(Self { matcher: b.build()?, root: root.to_path_buf(), track_all_files })
    }

    fn ignored(&self, ws_rel: &str) -> bool {
        self.matcher.matched_path_or_any_parents(ws_rel, false).is_ignore()
    }

    /// `ws_rel` (a path relative to the workspace root, `/` separated) is ignored: by .gitignore, .bitignore …
    pub fn is_ignored(&self, ws_rel: &str) -> bool {
        self.ignored(ws_rel)
    }
}

#[derive(Debug, Clone)]
pub struct ComponentFile {
    /// relative to the component's rootDir, linux separators
    pub relative_path: String,
    pub abs: PathBuf,
}

/// rootDir of the workspace-root component: it owns every file no other component claims (legacy WORKSPACE_ROOT_DIR)
pub const WORKSPACE_ROOT_DIR: &str = ".";

/// The workspace's own files at its root: never a package root's (they configure the workspace, not the package).
pub(crate) const WORKSPACE_OWN_FILES: &[&str] = &["workspace.jsonc", "bit.lock", ".bitmap", ".mcp.json"];

/// When bit.lock tracks a package root at "." (manifest mode), the other components' directories - the ones it
/// doesn't own: those bit.lock lists and those the manifests declare now (a package just added isn't in bit.lock
/// yet). None otherwise (no bit.lock, or "." is the workspace-root component): the legacy rules apply.
fn package_root_nested(root: &Path) -> Option<Vec<String>> {
    let lock = crate::workspace::manifest::read_lock(root).ok()?;
    lock.get(WORKSPACE_ROOT_DIR).filter(|e| e["packageRoot"] == true)?;
    Some(manifest_components_dirs(root, &lock))
}

/// In manifest mode (no .bitmap), when bit.lock tracks the workspace-root component at "." (a Java build's root):
/// the other components' directories, as for a package root - it owns what none of them does.
fn manifest_root_nested(root: &Path) -> Option<Vec<String>> {
    if root.join(".bitmap").is_file() {
        return None;
    }
    let lock = crate::workspace::manifest::read_lock(root).ok()?;
    lock.get(WORKSPACE_ROOT_DIR).filter(|e| e["packageRoot"] != true)?;
    Some(manifest_components_dirs(root, &lock))
}

fn manifest_components_dirs(root: &Path, lock: &std::collections::BTreeMap<String, serde_json::Value>) -> Vec<String> {
    let ws_config = std::fs::read_to_string(root.join("workspace.jsonc")).ok().and_then(|s| crate::workspace::jsonc::parse(&s).ok());
    let discovered = crate::workspace::manifest::discover(root, ws_config.as_ref()).unwrap_or_default();
    let mut dirs: std::collections::BTreeSet<String> = lock.keys().cloned().collect();
    dirs.extend(discovered.into_iter().map(|d| d.path));
    dirs.into_iter().filter(|d| !d.is_empty() && d.as_str() != WORKSPACE_ROOT_DIR).collect()
}

/// List a component's files. `nested_dirs` are other components' rootDirs inside this one - for the workspace-root
/// component (rootDir "."), every other component's (read from .bitmap here, whatever the caller passed).
pub fn component_files(ws: &WorkspaceIgnore, root_dir: &str, nested_dirs: &[String]) -> Result<Vec<ComponentFile>> {
    let is_root = root_dir == WORKSPACE_ROOT_DIR || root_dir.is_empty();
    // a package root (manifest mode, `packageRoot` in bit.lock) is a package, not the workspace-root: it skips the
    // other components' directories as bit.lock lists them and never owns the workspace's own files
    let package_root = if is_root { package_root_nested(&ws.root) } else { None };
    // (manifest mode's workspace-root component: bit.lock's components are the others; bitx writes bit.lock on every
    // tag - not a file of the root)
    let manifest_root = if is_root && package_root.is_none() { manifest_root_nested(&ws.root) } else { None };
    let bitmap_mode = ws.root.join(".bitmap").is_file();
    let root_nested: Vec<String>;
    let nested_dirs: &[String] = if let Some(others) = package_root.as_ref().or(manifest_root.as_ref()) {
        others
    } else if is_root {
        root_nested = crate::workspace::bitmap::BitMap::load(&ws.root.join(".bitmap"))
            .map(|b| b.entries.iter().map(|e| e.root_dir().to_string()).filter(|d| !d.is_empty() && d != WORKSPACE_ROOT_DIR).collect())
            .unwrap_or_default();
        &root_nested
    } else {
        nested_dirs
    };
    let base = if is_root { ws.root.clone() } else { ws.root.join(root_dir) };
    let own_ignore = own_ignore_file(&base)?;
    // a core env's component: never what its toolchain generates - a venv, caches, build output (whatever its
    // .gitignore says)
    let core = crate::core_envs::for_dir(&ws.root, &base);
    // the workspace-root component of a Java build whose root is only the build (not a module itself): never its
    // gradle.properties (the build's signing and publishing passwords) nor Gradle's caches - a Java version's graph
    // records only the keys of the root one java::public_properties keeps (java::root_build_files). (A root that is a module keeps its gradle.properties as
    // any module does: its own `version` / `bit.*` settings, unless ignored.)
    let java_root = is_root && core.is_none() && crate::java::root_tool(&ws.root).is_some();
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(&base)
        .standard_filters(false)
        .hidden(false)
        .follow_links(true)
        .filter_entry(move |e| {
            let name = e.file_name().to_string_lossy();
            let dir = e.file_type().is_some_and(|t| t.is_dir());
            // (an npm project inside it - a bundled tool's sources, a web UI - stays its files: it's often what the
            // component is built from; it just isn't read for npm imports, see fs_version)
            !(dir && (SCAN_SKIP_DIRS.contains(&name.as_ref()) || core.is_some_and(|c| c.generated_dir(&name, e.depth())) || (java_root && name == ".gradle")))
        })
        .build();
    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            // a symlink pointing nowhere (a test fixture, a stale link) isn't a file of the component (legacy skips it)
            Err(e) if e.io_error().is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) => continue,
            Err(e) => return Err(e.into()),
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let abs = entry.into_path();
        let ws_rel = to_linux(abs.strip_prefix(&ws.root).unwrap_or(&abs));
        let rel = to_linux(abs.strip_prefix(&base).unwrap_or(&abs));
        // .bitmap belongs to the workspace: the root tracks the one at its rootDir and no nested workspace's; any other
        // component skips only the map at its own rootDir - one deeper (a test fixture's workspace) is a file of it
        // (legacy's getScanIgnorePatterns: `*/**/.bitmap` for the root, `<rootDir>/.bitmap` otherwise)
        let skipped_map = if is_root { rel.ends_with("/.bitmap") } else { rel == ".bitmap" };
        if skipped_map || nested_dirs.iter().any(|d| ws_rel.starts_with(&format!("{d}/"))) {
            continue;
        }
        if package_root.is_some() && WORKSPACE_OWN_FILES.contains(&ws_rel.as_str()) {
            continue;
        }
        if manifest_root.is_some() && matches!(ws_rel.as_str(), "bit.lock" | ".mcp.json") {
            continue;
        }
        // (a manifest-mode Java build's root component, on its first tag too: bitx's own workspace files -
        // workspace.jsonc, bit.lock - are the workspace's, never the build's)
        if java_root && !bitmap_mode && WORKSPACE_OWN_FILES.contains(&ws_rel.as_str()) {
            continue;
        }
        if ws.ignored(&ws_rel) || (java_root && crate::java::private_build_file(&rel)) {
            continue;
        }
        if core.is_some_and(|c| c.generated_file(&rel)) {
            continue;
        }
        if !ws.track_all_files && IGNORE_ROOT_ONLY.contains(&rel.as_str()) {
            continue;
        }
        if let Some(own) = &own_ignore {
            if own.matched_path_or_any_parents(&rel, false).is_ignore() {
                continue;
            }
        }
        out.push(ComponentFile { relative_path: rel, abs });
    }
    out.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(out)
}

/// The component's own `.bitignore`, else `.gitignore`, at its root.
fn own_ignore_file(base: &Path) -> Result<Option<Gitignore>> {
    for f in [".bitignore", ".gitignore"] {
        let p = base.join(f);
        if p.is_file() {
            let mut b = GitignoreBuilder::new(base);
            if let Some(e) = b.add(&p) {
                return Err(e.into());
            }
            return Ok(Some(b.build()?));
        }
    }
    Ok(None)
}

fn to_linux(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Bit stores text files with LF line endings; binary files as-is.
pub fn normalize_eol(contents: Vec<u8>) -> Vec<u8> {
    if !contents.contains(&b'\r') || is_binary(&contents) {
        return contents;
    }
    let mut out = Vec::with_capacity(contents.len());
    let mut i = 0;
    while i < contents.len() {
        if contents[i] == b'\r' {
            out.push(b'\n');
            if contents.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
        } else {
            out.push(contents[i]);
        }
        i += 1;
    }
    out
}

/// Approximates the `isbinaryfile` heuristic: a NUL byte, or many non-text bytes, in the first 512 bytes.
pub fn is_binary(contents: &[u8]) -> bool {
    let head = &contents[..contents.len().min(512)];
    if head.contains(&0) {
        return true;
    }
    if std::str::from_utf8(head).is_ok() {
        return false;
    }
    let suspicious = head.iter().filter(|b| **b < 7 || (**b > 14 && **b < 32)).count();
    suspicious * 10 > head.len()
}

/// The Source hash Bit would store for this file.
pub fn file_hash(path: &Path) -> Result<String> {
    Ok(sha1_hex(&normalize_eol(std::fs::read(path)?)))
}

/// A component file's contents as they're versioned and compared (legacy fileContentsForVersioning): only the
/// workspace-root component's `.bitmap` is transformed - the map of components, without the workspace state a
/// snap, an export or a lane switch changes (versions, the lane, config, components of other lanes and deleted ones).
pub fn contents_for_versioning(root_dir: &str, relative_path: &str, contents: Vec<u8>) -> Vec<u8> {
    if root_dir != WORKSPACE_ROOT_DIR || relative_path != ".bitmap" {
        return contents;
    }
    let text = String::from_utf8_lossy(&contents).to_string();
    normalize_bitmap_for_versioning(&text).map(String::into_bytes).unwrap_or(contents)
}

/// legacy normalizeBitmapContentForVersioning.
pub fn normalize_bitmap_for_versioning(raw: &str) -> Option<String> {
    let start = raw.find('{')?;
    let mut parsed: serde_json::Value = serde_json::from_str(&raw[start..]).ok()?;
    let map = parsed.as_object_mut()?;
    map.shift_remove("_bit_lane");
    map.shift_remove("$schema-version");
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        let Some(entry) = map.get_mut(&key).and_then(|e| e.as_object_mut()) else { continue };
        let removed = entry.get("config").and_then(|c| c.get("teambit.component/remove")).is_some_and(|r| r != "-" && r["removed"] == true);
        if entry.get("isAvailableOnCurrentLane") == Some(&serde_json::Value::Bool(false)) || removed {
            map.shift_remove(&key);
            continue;
        }
        entry.shift_remove("isAvailableOnCurrentLane");
        entry.shift_remove("onLanesOnly");
        if entry.contains_key("version") {
            entry.insert("version".into(), "".into());
        }
        if entry.contains_key("scope") || entry.contains_key("defaultScope") {
            let scope = entry.get("scope").and_then(|s| s.as_str()).filter(|s| !s.is_empty()).or_else(|| entry.get("defaultScope").and_then(|s| s.as_str())).unwrap_or("").to_string();
            entry.insert("scope".into(), scope.into());
            entry.shift_remove("defaultScope");
        }
        entry.shift_remove("config");
        entry.shift_remove("nextVersion");
    }
    Some(format!("{}{}", &raw[..start], crate::json::stringify_indent(&parsed, 4).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(files: &[&str]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-root-files-{}", uuid::Uuid::new_v4().simple()));
        for f in files {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, if f.ends_with(".json") { "{}" } else { "x" }).unwrap();
        }
        d
    }

    fn root_files(d: &Path) -> Vec<String> {
        component_files(&WorkspaceIgnore::new(d, false).unwrap(), WORKSPACE_ROOT_DIR, &[]).unwrap().into_iter().map(|f| f.relative_path).collect()
    }

    #[test]
    fn only_a_manifest_mode_java_roots_component_leaves_the_workspace_files_out() {
        // a JavaScript manifest-mode root: workspace.jsonc stays its file, as before
        let js = case(&["package.json", "workspace.jsonc", "README.md"]);
        assert!(root_files(&js).contains(&"workspace.jsonc".to_string()), "{:?}", root_files(&js));
        // a Maven build's root: the build's files only
        let java = case(&["pom.xml", "workspace.jsonc", "README.md"]);
        let files = root_files(&java);
        assert!(files.contains(&"pom.xml".to_string()) && !files.contains(&"workspace.jsonc".to_string()), "{files:?}");
        std::fs::remove_dir_all(&js).ok();
        std::fs::remove_dir_all(&java).ok();
    }
}
