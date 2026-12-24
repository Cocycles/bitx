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
/// A package's own manifest files at its root, which Bit's lists above leave out of a .bitmap component (Bit generates
/// its package.json, `ws-config` its tsconfig.json): a manifest-mode package's own (its scripts, its `paths`
/// aliases), so its files - and a component whose Version recorded them keeps them, in a .bitmap workspace too.
pub const OWN_MANIFEST_FILES: &[&str] = &["package.json", "tsconfig.json"];
/// Directories never descended into (`SCAN_IGNORE_LIST`).
const SCAN_SKIP_DIRS: &[&str] = &["node_modules", ".bit", ".git", ".bitTmp"];

/// The workspace-level ignore rules: the root .bitignore (else .gitignore), Bit's own lists and workspace.jsonc's
/// `ignoredFiles` (legacy getIgnoreListHarmony).
pub struct WorkspaceIgnore {
    matcher: Gitignore,
    /// Bit's generated files (`BIT_GENERATED_IGNORE`), apart: a package's own package.json isn't one
    generated: Option<Gitignore>,
    root: PathBuf,
    track_all_files: bool,
    /// no .bitmap: components are the manifests' packages, their package.json and tsconfig.json their own
    manifest_mode: bool,
}

impl WorkspaceIgnore {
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
        for pat in ALWAYS_IGNORE {
            b.add_line(None, pat)?;
        }
        let generated = if track_all_files {
            None
        } else {
            let mut g = GitignoreBuilder::new(root);
            for pat in BIT_GENERATED_IGNORE {
                g.add_line(None, pat)?;
            }
            Some(g.build()?)
        };
        let manifest_mode = !root.join(super::BITMAP).exists();
        Ok(Self { matcher: b.build()?, generated, root: root.to_path_buf(), track_all_files, manifest_mode })
    }

    fn ignored(&self, ws_rel: &str) -> bool {
        self.ignored_by_user(ws_rel) || self.generated.as_ref().is_some_and(|g| g.matched_path_or_any_parents(ws_rel, false).is_ignore())
    }

    /// ignored by the user's rules (.gitignore / .bitignore, `ignoredFiles`) or Bit's always-ignored list - not by
    /// the list of files Bit generates
    fn ignored_by_user(&self, ws_rel: &str) -> bool {
        self.matcher.matched_path_or_any_parents(ws_rel, false).is_ignore()
    }

    /// the workspace root it reads the ignore files of
    pub fn root(&self) -> &Path {
        &self.root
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
    // gradle.properties (the build's signing and publishing passwords) nor Gradle's caches - what a Java version's
    // graph never records either (java::root_build_files). (A root that is a module keeps its gradle.properties as
    // any module does: its own `version` / `bit.*` settings, unless ignored.)
    let java_root = is_root && core.is_none() && crate::java::root_tool(&ws.root).is_some();
    // a package's own package.json and tsconfig.json at its root: a manifest-mode package's (not the workspace-root
    // component's - the repository's tooling), or what a .bitmap component's Version recorded (imported from a
    // manifest-mode repository)
    let own_manifests: Vec<&str> = if ws.track_all_files {
        Vec::new()
    } else if ws.manifest_mode {
        if is_root && package_root.is_none() { Vec::new() } else { OWN_MANIFEST_FILES.to_vec() }
    } else if !is_root && OWN_MANIFEST_FILES.iter().any(|f| base.join(f).is_file()) {
        let recorded = recorded_root_files(&ws.root, root_dir);
        OWN_MANIFEST_FILES.iter().copied().filter(|f| recorded.contains(*f)).collect()
    } else {
        Vec::new()
    };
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
        let own_manifest = own_manifests.contains(&rel.as_str());
        let ignored = if own_manifest { ws.ignored_by_user(&ws_rel) } else { ws.ignored(&ws_rel) };
        if ignored || (java_root && crate::java::private_build_file(&rel)) {
            continue;
        }
        if core.is_some_and(|c| c.generated_file(&rel)) {
            continue;
        }
        if !ws.track_all_files && !own_manifest && IGNORE_ROOT_ONLY.contains(&rel.as_str()) {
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

/// The root files (`OWN_MANIFEST_FILES`) the Version a .bitmap component is checked out at recorded: an npm package
/// imported from a manifest-mode repository keeps its own package.json and tsconfig.json. Empty for a new component
/// or one whose objects aren't in the scope. (Cached per Version: read only for a component with such a file.)
pub fn recorded_root_files(root: &Path, root_dir: &str) -> std::collections::HashSet<String> {
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;
    // per command: the .bitmap's root dirs → their ids and versions (read once, again only when the .bitmap changes),
    // and each Version's recorded root files
    type Index = (PathBuf, Option<(std::time::SystemTime, u64)>, HashMap<String, (crate::models::ComponentId, String)>);
    static INDEX: Mutex<Option<Index>> = Mutex::new(None);
    static FILES: Mutex<Option<HashMap<String, HashSet<String>>>> = Mutex::new(None);
    let bitmap_path = root.join(super::BITMAP);
    let stamp = std::fs::metadata(&bitmap_path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
    let hash = {
        let mut index = INDEX.lock().unwrap();
        if !index.as_ref().is_some_and(|(r, s, _)| r == root && *s == stamp) {
            let entries = crate::workspace::bitmap::BitMap::load(&bitmap_path)
                .map(|b| b.entries.iter().filter(|e| !e.version().is_empty()).map(|e| (e.root_dir().to_string(), (e.id(), e.version().to_string()))).collect())
                .unwrap_or_default();
            *index = Some((root.to_path_buf(), stamp, entries));
        }
        index.as_ref().and_then(|(_, _, m)| m.get(root_dir).cloned())
    };
    let Some((id, version)) = hash else { return HashSet::new() };
    let Ok(repo) = crate::repo::Repository::open(super::scope_path_for(root)) else { return HashSet::new() };
    let Some(hash) = crate::models::ModelComponent::load(&repo, &id).ok().flatten().and_then(|m| m.resolve(&version)) else { return HashSet::new() };
    if let Some(hit) = FILES.lock().unwrap().as_ref().and_then(|c| c.get(&hash)) {
        return hit.clone();
    }
    let files: HashSet<String> = crate::models::Version::load(&repo, &hash)
        .ok()
        .flatten()
        .map(|v| v.files().into_iter().map(|f| f.relative_path).filter(|p| OWN_MANIFEST_FILES.contains(&p.as_str())).collect())
        .unwrap_or_default();
    FILES.lock().unwrap().get_or_insert_with(HashMap::new).insert(hash, files.clone());
    files
}

/// The `.env` files (`ALWAYS_IGNORE`'s: `.env`, `.env.local`, `.env.<mode>.local`) git tracks inside a component's
/// folder (`root_dirs`; "." for the workspace-root component), relative to the workspace root: never recorded - they may
/// hold secrets, as legacy never records them - and said so, since git has them and the component won't. Empty
/// outside git.
pub fn left_out_env_files(root: &Path, root_dirs: &[String]) -> Vec<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--cached", "--", ":(glob)**/.env", ":(glob)**/.env.local", ":(glob)**/.env.*.local"])
        .stderr(std::process::Stdio::null())
        .output();
    let Some(out) = out.ok().filter(|o| o.status.success()) else { return Vec::new() };
    // a component's files: in its folder, and for the workspace-root component its own files only - outside the other
    // components' folders and not ignored by the workspace (.gitignore/.bitignore), which it'd never record anyway
    let has_root = root_dirs.iter().any(|d| d == WORKSPACE_ROOT_DIR || d.is_empty());
    let others: Vec<&String> = root_dirs.iter().filter(|d| !(d.as_str() == WORKSPACE_ROOT_DIR || d.is_empty())).collect();
    let ignore = if has_root { WorkspaceIgnore::new(root, false).ok() } else { None };
    let mut files: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .filter(|p| others.iter().any(|d| p.starts_with(&format!("{d}/"))) || ignore.as_ref().is_some_and(|i| !i.ignored_by_user(p)))
        .filter(|p| root.join(p).is_file())
        .map(String::from)
        .collect();
    files.sort();
    files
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
