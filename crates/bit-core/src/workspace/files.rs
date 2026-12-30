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
/// Directories never descended into (`SCAN_IGNORE_LIST`, and bitx's own core builds' folder).
const SCAN_SKIP_DIRS: &[&str] = &["node_modules", ".bit", ".git", ".bitTmp", ".bitx-core-build"];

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

/// In manifest mode (no .bitmap), the workspace-root component at "." (a Java build's root) when bit.lock doesn't
/// track it as a package root: the other components' directories, as for a package root - it owns what none of them
/// does. Before bit.lock tracks it too (its first tag writes bit.lock after its files are read): the components the
/// manifests declare - else a parent pom's first version would record its modules' files as its own.
fn manifest_root_nested(root: &Path) -> Option<Vec<String>> {
    if root.join(".bitmap").is_file() {
        return None;
    }
    let lock = crate::workspace::manifest::read_lock(root).unwrap_or_default();
    if lock.get(WORKSPACE_ROOT_DIR).is_some_and(|e| e["packageRoot"] == true) {
        return None;
    }
    Some(manifest_components_dirs(root, &lock))
}

/// A manifest-mode package at "." (not a Java build's root) bit.lock doesn't track yet - its first tag writes bit.lock
/// after its files are read: as bit.lock will mark it a package root, it never owns the workspace's own files.
fn untracked_package_root(root: &Path) -> bool {
    if root.join(".bitmap").is_file() || crate::workspace::manifest::read_lock(root).unwrap_or_default().contains_key(WORKSPACE_ROOT_DIR) {
        return false;
    }
    let ws_config = std::fs::read_to_string(root.join("workspace.jsonc")).ok().and_then(|s| crate::workspace::jsonc::parse(&s).ok());
    let discovered = crate::workspace::manifest::discover(root, ws_config.as_ref()).unwrap_or_default();
    discovered.iter().any(|d| d.path == WORKSPACE_ROOT_DIR && d.source != crate::workspace::manifest::JAVA_ROOT)
}

fn manifest_components_dirs(root: &Path, lock: &std::collections::BTreeMap<String, serde_json::Value>) -> Vec<String> {
    let ws_config = std::fs::read_to_string(root.join("workspace.jsonc")).ok().and_then(|s| crate::workspace::jsonc::parse(&s).ok());
    let discovered = crate::workspace::manifest::discover(root, ws_config.as_ref()).unwrap_or_default();
    let mut dirs: std::collections::BTreeSet<String> = lock.keys().cloned().collect();
    dirs.extend(discovered.into_iter().map(|d| d.path));
    dirs.into_iter().filter(|d| !d.is_empty() && d.as_str() != WORKSPACE_ROOT_DIR).collect()
}

/// A version's files without those of the build members its own root manifests declare that are components of their
/// own, as discovery makes them: a Maven module (a pom that isn't an aggregator - an intermediate `pom` one, no
/// component, stays its root's, its own modules looked at in turn), a project the Gradle settings include, a Cargo
/// `[workspace]` member crate (but those it excludes). A root's version tagged before bitx left its members out (its
/// first tag, before bit.lock listed them) recorded their files too; written on import they'd take the folders the
/// members go in, and status would read them as the root's.
pub fn without_members_files(repo: &crate::repo::Repository, files: Vec<crate::models::VersionFile>) -> Vec<crate::models::VersionFile> {
    let dirs = declared_member_dirs(&files, &|p| version_file(repo, &files, p), false);
    if dirs.is_empty() {
        return files;
    }
    files.into_iter().filter(|f| !dirs.iter().any(|d| f.relative_path.starts_with(&format!("{d}/")))).collect()
}

/// A file of a version, by its path: its text.
fn version_file(repo: &crate::repo::Repository, files: &[crate::models::VersionFile], path: &str) -> Option<String> {
    files.iter().find(|f| f.relative_path == path).and_then(|f| repo.load(&f.hash).ok().flatten()).map(|o| String::from_utf8_lossy(&o.body).to_string())
}

/// The folders a version's root manifests declare as its modules, projects or member crates, each one the version
/// has files in - a Maven module whose pom in it doesn't parse too ([`declared_member_dirs`]'s `unparsed`): a
/// component in one of them, inside this one, holds what this version recorded there (status).
pub fn declared_module_dirs(repo: &crate::repo::Repository, files: &[crate::models::VersionFile]) -> Vec<String> {
    declared_member_dirs(files, &|p| version_file(repo, files, p), true)
}

/// The component folders a version's root manifests declare ([`without_members_files`]), each one the version has
/// files in. `content`: a file of the version by its path. `unparsed`: a declared Maven module whose pom doesn't
/// parse is one too (else it's left out: not known to be a module rather than an aggregator).
fn declared_member_dirs(files: &[crate::models::VersionFile], content: &dyn Fn(&str) -> Option<String>, unparsed: bool) -> Vec<String> {
    let paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();
    let has_under = |d: &str| paths.iter().any(|p| p.starts_with(&format!("{d}/")));
    let clean = |d: &str| crate::java::contained_path(d.trim_end_matches('/')).filter(|d| d != ".");
    let mut dirs: Vec<String> = Vec::new();
    // Maven: the modules, through intermediate aggregators (theirs relative to them), as java::declared_modules
    let pom_at = |d: &str| if d.is_empty() { crate::java::POM.to_string() } else { format!("{d}/{}", crate::java::POM) };
    let mut todo: Vec<(String, String)> = content(crate::java::POM).as_deref().and_then(crate::java::parse_pom).map(|p| p.modules.into_iter().map(|m| (String::new(), m)).collect()).unwrap_or_default();
    let mut seen: Vec<String> = Vec::new();
    while let Some((base, m)) = todo.pop() {
        let m = if m.ends_with(".xml") { m.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default() } else { m };
        let joined = if base.is_empty() { m } else { format!("{base}/{m}") };
        let Some(dir) = clean(&joined) else { continue };
        if seen.contains(&dir) || seen.len() > 4096 {
            continue;
        }
        seen.push(dir.clone());
        match content(&pom_at(&dir)).as_deref().and_then(crate::java::parse_pom) {
            Some(p) if p.packaging == "pom" => todo.extend(p.modules.into_iter().map(|c| (dir.clone(), c))),
            Some(_) => dirs.push(dir),
            None if unparsed => dirs.push(dir),
            None => {}
        }
    }
    for settings in ["settings.gradle.kts", "settings.gradle"] {
        if let Some(src) = content(settings) {
            dirs.extend(crate::java::gradle_projects(&src).into_iter().filter_map(|p| clean(&p.dir)));
        }
    }
    if let Some(manifest) = content("Cargo.toml").and_then(|s| toml::from_str::<toml::Table>(&s).ok()) {
        let list = |k: &str| -> Vec<String> { manifest.get("workspace").and_then(|w| w.get(k)).and_then(|m| m.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().and_then(clean)).collect()).unwrap_or_default() };
        let (members, exclude) = (list("members"), list("exclude"));
        let crate_dirs: Vec<&str> = paths.iter().filter_map(|p| p.strip_suffix("/Cargo.toml")).collect();
        for d in crate_dirs {
            if members.iter().any(|m| glob_segments(m, d)) && !exclude.iter().any(|x| glob_segments(x, d) || d.starts_with(&format!("{x}/"))) {
                dirs.push(d.to_string());
            }
        }
    }
    let mut dirs: Vec<String> = dirs.into_iter().filter(|d| has_under(d)).collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

/// A `/`-separated glob (`crates/*`, `libs/net-*`) matching `dir` segment by segment, `*` within one segment.
fn glob_segments(pattern: &str, dir: &str) -> bool {
    let (p, d): (Vec<&str>, Vec<&str>) = (pattern.split('/').collect(), dir.split('/').collect());
    p.len() == d.len()
        && p.iter().zip(&d).all(|(p, d)| match p.split_once('*') {
            None => p == d,
            Some((pre, post)) => d.len() >= pre.len() + post.len() && d.starts_with(pre) && d.ends_with(post) && !post.contains('*'),
        })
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
    let new_package_root = manifest_root.is_some() && untracked_package_root(&ws.root);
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
        if manifest_root.is_some() && (matches!(ws_rel.as_str(), "bit.lock" | ".mcp.json") || (new_package_root && WORKSPACE_OWN_FILES.contains(&ws_rel.as_str()))) {
            continue;
        }
        // (a manifest-mode Java build's root component, on its first tag too: bitx's own workspace files -
        // workspace.jsonc, bit.lock - are the workspace's, never the build's)
        if java_root && !bitmap_mode && WORKSPACE_OWN_FILES.contains(&ws_rel.as_str()) {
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

/// Bit stores text files with LF line endings; binary files as-is. Legacy's `eol.lf` (toolbox.string.eol): a buffer
/// `isBinaryFileSync` calls binary is kept; otherwise it's decoded as UTF-8 (invalid sequences become U+FFFD, as
/// Node's `Buffer#toString` does), every `\r\n` / `\r` becomes `\n`, and it's re-encoded - only when that changed
/// something, i.e. when there was a `\r`.
pub fn normalize_eol(contents: Vec<u8>) -> Vec<u8> {
    if !contents.contains(&b'\r') || is_binary(&contents) {
        return contents;
    }
    let text = match String::from_utf8(contents) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push(b'\n');
            if bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    out
}

/// How many leading bytes `isbinaryfile` looks at.
const BINARY_CHECK_BYTES: usize = 512;

/// `isBinaryFileSync(buffer)` of isbinaryfile 4.0.6 - the version legacy Bit pins - ported line for line: the same
/// BOM and `%PDF-` signatures, in the same order, then the same suspicious-byte count over the first 512 bytes, with
/// its UTF-8 skipping and early exit. Hashes depend on it (a file it calls binary keeps its line endings), and legacy
/// and bitx share scopes, so keep it identical rather than "better".
pub fn is_binary(contents: &[u8]) -> bool {
    let bytes_read = contents.len();
    // empty file. no clue what it is.
    if bytes_read == 0 {
        return false;
    }
    let buf = contents;
    let total = bytes_read.min(BINARY_CHECK_BYTES);
    // UTF-8 BOM
    if bytes_read >= 3 && buf[..3] == [0xef, 0xbb, 0xbf] {
        return false;
    }
    // UTF-32 BE BOM
    if bytes_read >= 4 && buf[..4] == [0x00, 0x00, 0xfe, 0xff] {
        return false;
    }
    // UTF-32 LE BOM
    if bytes_read >= 4 && buf[..4] == [0xff, 0xfe, 0x00, 0x00] {
        return false;
    }
    // GB 18030 BOM
    if bytes_read >= 4 && buf[..4] == [0x84, 0x31, 0x95, 0x33] {
        return false;
    }
    // PDF. This is binary.
    if total >= 5 && &buf[..5] == b"%PDF-" {
        return true;
    }
    // UTF-16 BE BOM
    if bytes_read >= 2 && buf[..2] == [0xfe, 0xff] {
        return false;
    }
    // UTF-16 LE BOM
    if bytes_read >= 2 && buf[..2] == [0xff, 0xfe] {
        return false;
    }
    let continuation = |b: u8| (128..192).contains(&b);
    let mut suspicious = 0usize;
    let mut i = 0;
    while i < total {
        let b = buf[i];
        if b == 0 {
            // NULL byte--it's binary!
            return true;
        }
        if (b < 7 || b > 14) && (b < 32 || b > 127) {
            // UTF-8 detection: a lead byte with its continuation bytes isn't suspicious. Like the original, a failed
            // check still steps past the byte after the lead (even a NUL), and counts the pair once.
            if b > 193 && b < 224 && i + 1 < total {
                i += 1;
                if continuation(buf[i]) {
                    i += 1;
                    continue;
                }
            } else if b > 223 && b < 240 && i + 2 < total {
                i += 1;
                if continuation(buf[i]) && continuation(buf[i + 1]) {
                    i += 2;
                    continue;
                }
            }
            suspicious += 1;
            // Read at least 32 bytes before making a decision (`suspicious * 100 / total > 10`, without the division)
            if i > 32 && suspicious * 100 > total * 10 {
                return true;
            }
        }
        i += 1;
    }
    suspicious * 100 > total * 10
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

    #[test]
    fn a_root_versions_build_members_files_are_theirs() {
        let f = |p: &str| crate::models::VersionFile { relative_path: p.into(), hash: String::new(), name: p.rsplit('/').next().unwrap().into(), test: false };
        let files = vec![f("pom.xml"), f("a/pom.xml"), f("a/src/A.java"), f("b/x.txt"), f("settings.gradle"), f("p/q/build.gradle"), f("Cargo.toml"), f("crates/m/Cargo.toml"), f("crates/m/src/lib.rs"), f("crates/n/README.md"), f("src/main.rs")];
        let content = |p: &str| -> Option<String> {
            match p {
                "pom.xml" => Some("<project><artifactId>r</artifactId><modules><module>a</module><module>gone</module><module>services</module></modules></project>".into()),
                "a/pom.xml" => Some("<project><artifactId>a</artifactId></project>".into()),
                "services/pom.xml" => Some("<project><artifactId>services</artifactId><packaging>pom</packaging><modules><module>billing</module></modules></project>".into()),
                "services/billing/pom.xml" => Some("<project><artifactId>billing</artifactId></project>".into()),
                "settings.gradle" => Some("include ':p:q'\n".into()),
                "Cargo.toml" => Some("[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/legacy\"]\n".into()),
                _ => None,
            }
        };
        // (each with files in the version; a member crate: its Cargo.toml; an intermediate aggregator pom stays the
        // root's, its module isn't; an excluded crate stays the root's)
        let files: Vec<_> = files.into_iter().chain([f("services/pom.xml"), f("services/billing/pom.xml"), f("services/billing/B.java"), f("crates/legacy/Cargo.toml"), f("crates/legacy/src/lib.rs")]).collect();
        assert_eq!(super::declared_member_dirs(&files, &content, false), ["a", "crates/m", "p/q", "services/billing"]);
        assert!(super::glob_segments("libs/net-*", "libs/net-http") && !super::glob_segments("libs/*", "libs/a/b"));
    }

    /// A PDF whose first 512 bytes look like text (no NUL, few high bytes), with CR/LF bytes and NULs further in.
    fn tricky_pdf() -> Vec<u8> {
        let mut b = b"%PDF-1.6\r%\xe2\xe3\xcf\xd3\r\n".to_vec();
        while b.len() < 600 {
            b.extend_from_slice(b"1 0 obj\r\n<< /Type /Catalog /Pages 2 0 R >>\r\nendobj\r\n");
        }
        b.extend_from_slice(b"stream\r\n\x00\x01\x02\r\r\n\x0d\x0a\xff\x00endstream\r\n%%EOF\r");
        b
    }

    // isbinaryfile 4.0.6's own cases (test/index.test.ts), with synthetic stand-ins for its fixtures.

    #[test]
    fn a_binary_program_is_binary() {
        let mut elf = b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x03\x00\x3e\x00".to_vec();
        elf.extend((0u8..=255).cycle().take(1000));
        assert!(is_binary(&elf));
    }

    #[test]
    fn an_extensionless_script_is_text() {
        assert!(!is_binary(b"#!/usr/bin/env perl\r\nuse strict;\r\nprint \"hello\\n\";\r\n"));
    }

    #[test]
    fn russian_text_is_text() {
        assert!(!is_binary("Привет, мир! Это текстовый файл.\r\nВторая строка.\r\n".repeat(20).as_bytes()));
    }

    #[test]
    fn a_zero_byte_file_is_text() {
        assert!(!is_binary(b""));
    }

    #[test]
    fn a_gif_is_binary() {
        let mut gif = b"GIF89a\x10\x00\x10\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00!\xf9\x04".to_vec();
        gif.extend((0u8..=255).rev().cycle().take(600));
        assert!(is_binary(&gif));
    }

    #[test]
    fn utf8_lua_is_text() {
        assert!(!is_binary("-- ¿Qué tal? «ñandú» — 日本語\r\nlocal x = 'é'\r\nreturn x\r\n".repeat(10).as_bytes()));
    }

    #[test]
    fn a_pdf_is_binary_even_when_its_head_looks_like_text() {
        let pdf = tricky_pdf();
        assert!(is_binary(&pdf));
        // only the signature makes it binary: the same bytes without it read as text
        assert!(!is_binary(&pdf[5..512]));
    }

    // the rest of the algorithm, branch by branch

    #[test]
    fn boms_win_over_everything_after_them() {
        let junk: Vec<u8> = std::iter::repeat_n(0u8, 100).collect();
        for bom in [&[0xef, 0xbb, 0xbf][..], &[0x00, 0x00, 0xfe, 0xff], &[0xff, 0xfe, 0x00, 0x00], &[0x84, 0x31, 0x95, 0x33], &[0xfe, 0xff], &[0xff, 0xfe]] {
            assert!(!is_binary(&[bom, &junk].concat()), "{bom:x?}");
        }
        // the UTF-32 LE BOM is checked before %PDF-, UTF-16 after it (they can't overlap, but keep the order)
        assert!(!is_binary(b"\xff\xfe\x00\x00%PDF-"));
    }

    #[test]
    fn a_short_buffer_does_not_match_a_longer_bom() {
        // `ff fe 00` is no UTF-32 LE BOM (4 bytes needed) but is the UTF-16 LE one
        assert!(!is_binary(&[0xff, 0xfe, 0x00]));
        // `ef bb` alone: two suspicious bytes out of two
        assert!(is_binary(&[0xef, 0xbb]));
    }

    #[test]
    fn a_nul_within_512_bytes_is_binary_beyond_is_not() {
        let mut b = vec![b'a'; 511];
        b.push(0);
        assert!(is_binary(&b));
        let mut b = vec![b'a'; 512];
        b.push(0);
        b.extend_from_slice(b"\r\n");
        assert!(!is_binary(&b));
    }

    #[test]
    fn a_nul_right_after_a_utf8_lead_byte_is_skipped_like_the_original() {
        // `c3 00`: the lead byte's failed continuation check steps over the NUL and counts one suspicious byte
        let mut b = b"\xc3\x00".to_vec();
        b.extend(vec![b'a'; 98]);
        assert!(!is_binary(&b));
    }

    #[test]
    fn the_suspicious_ratio_is_more_than_ten_percent_of_the_bytes_read() {
        // 10 non-lead high bytes in 100: exactly 10% - text; 11 - binary
        let mut b = vec![b'a'; 90];
        b.extend([0xa9; 10]);
        assert!(!is_binary(&b));
        let mut b = vec![b'a'; 89];
        b.extend([0xa9; 11]);
        assert!(is_binary(&b));
        // over 512 bytes only the first 512 count: 51 of 512 is under 10%, 52 over, whatever follows
        let mut b = vec![0x01; 51];
        b.extend(vec![b'a'; 461]);
        b.extend(vec![0x01; 1000]);
        assert!(!is_binary(&b));
        let mut b = vec![0x01; 52];
        b.extend(vec![b'a'; 460]);
        assert!(is_binary(&b));
    }

    #[test]
    fn a_short_text_with_one_odd_byte_is_binary_like_the_original() {
        // 1 suspicious byte in 6 is over 10%: legacy keeps this file as is, so must bitx
        assert!(is_binary(b"caf\xe9\r\n"));
        assert_eq!(normalize_eol(b"caf\xe9\r\n".to_vec()), b"caf\xe9\r\n");
    }

    #[test]
    fn four_byte_utf8_counts_as_suspicious_like_the_original() {
        // isbinaryfile only knows 2- and 3-byte sequences: an emoji-only file reads as binary
        assert!(is_binary("😀".repeat(50).as_bytes()));
        assert!(!is_binary(format!("{}{}", "a".repeat(400), "😀").as_bytes()));
    }

    #[test]
    fn control_characters_7_to_14_and_del_are_text() {
        let b: Vec<u8> = (7u8..=14).chain([127]).cycle().take(300).collect();
        assert!(!is_binary(&b));
    }

    // normalize_eol: legacy's eol.lf

    #[test]
    fn a_pdf_keeps_its_line_endings() {
        let pdf = tricky_pdf();
        assert_eq!(normalize_eol(pdf.clone()), pdf);
    }

    #[test]
    fn text_line_endings_become_lf() {
        assert_eq!(normalize_eol(b"a\r\nb\rc\n\r\n\r".to_vec()), b"a\nb\nc\n\n\n");
        assert_eq!(normalize_eol(b"no cr\n".to_vec()), b"no cr\n");
    }

    #[test]
    fn invalid_utf8_text_with_a_cr_is_decoded_lossily_like_node() {
        // legacy round-trips the text through a JS string, so invalid bytes become U+FFFD - only when a CR changes it
        let text = |b: &[u8]| [&b"x".repeat(100)[..], b].concat();
        assert_eq!(normalize_eol(text(b"caf\xe9\r\n")), text("caf\u{fffd}\n".as_bytes()));
        assert_eq!(normalize_eol(text(b"caf\xe9\n")), text(b"caf\xe9\n"));
    }

    #[test]
    fn ordinary_text_normalizes_as_before_but_not_all_valid_utf8() {
        // ordinary source text (ASCII, 2- and 3-byte UTF-8) normalizes as before this port, so its hashes don't change
        let src = "export const a = 1;\r\n// é — 日本語\r\nexport const b = 2;\r".repeat(30);
        assert_eq!(normalize_eol(src.clone().into_bytes()), src.replace("\r\n", "\n").replace('\r', "\n").into_bytes());
        // but valid UTF-8 can read as binary, as in legacy, and then keeps its CRLF (a new hash against an older bitx):
        // 4-byte UTF-8 counts as 4 suspicious bytes - a dozen emoji in 512 bytes are more than 10%...
        let few = format!("{}{}\r\nend\r\n", "x".repeat(400), "😀".repeat(6));
        assert_eq!(normalize_eol(few.clone().into_bytes()), few.replace("\r\n", "\n").into_bytes());
        let many = format!("{}{}\r\nend\r\n", "x".repeat(400), "😀".repeat(12));
        assert_eq!(normalize_eol(many.clone().into_bytes()), many.into_bytes());
        // ...and so are C0 control bytes other than 7-14 (ESC included): 11 in 100
        let ctl = format!("{}{}\r\n", "a".repeat(87), "\x1b".repeat(11));
        assert_eq!(normalize_eol(ctl.clone().into_bytes()), ctl.into_bytes());
        let ctl = format!("{}{}\r\n", "a".repeat(88), "\x1b".repeat(10));
        assert_eq!(normalize_eol(ctl.clone().into_bytes()), ctl.replace("\r\n", "\n").into_bytes());
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// Parity with legacy, enforced: testdata/isbinaryfile-4.0.6.json holds inputs and what the real isbinaryfile 4.0.6
    /// (`isBinaryFileSync`) and legacy's `eol.lf` made of them (`out`: null when unchanged) - BOMs, `%PDF-`, NULs and
    /// UTF-8 sequences at the 512-byte boundary, the 10% threshold, emoji, control bytes, invalid UTF-8 and random
    /// buffers. To regenerate it (or extend the cases), from that directory:
    /// `node gen-isbinaryfile-fixture.cjs <legacy Bit's node_modules/isbinaryfile> > isbinaryfile-4.0.6.json`.
    #[test]
    fn matches_isbinaryfile_and_legacy_eol_lf() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!("testdata/isbinaryfile-4.0.6.json")).unwrap();
        assert!(cases.len() >= 300);
        for c in &cases {
            let name = c["name"].as_str().unwrap();
            let input = unhex(c["in"].as_str().unwrap());
            assert_eq!(is_binary(&input), c["binary"].as_bool().unwrap(), "is_binary: {name}");
            let expected = c["out"].as_str().map(unhex).unwrap_or_else(|| input.clone());
            assert_eq!(normalize_eol(input), expected, "normalize_eol: {name}");
        }
    }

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
