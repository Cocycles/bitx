//! A manifest-mode workspace's versions live in its manifests: the `version` of each package.json, Cargo.toml,
//! pyproject.toml, pom.xml and Gradle build (a Go module's, in its release's git tag). `bitx tag` starts a package's first tag from it, and writes every tag back into it (and into the
//! version ranges other packages of the workspace have on it), the way `npm version` and changesets do.
//! Formatting is kept: only the version strings change.

use super::jsonc;
use super::BitMap;
use crate::install::range::Range;
use crate::models::ComponentId;
use crate::semver::Semver;
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

const NPM_DEP_SECTIONS: &[&str] = &[
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
];

/// The version a package's manifest declares: package.json `version`, else its core env's (a crate's, a Python
/// project's, a Java module's). None without one.
pub fn read(root: &Path, dir: &str) -> Option<String> {
    let d = root.join(dir);
    if let Ok(src) = fs::read_to_string(d.join("package.json")) {
        let pj: Value = serde_json::from_str(src.trim_start_matches('\u{feff}')).ok()?;
        return pj["version"]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(String::from);
    }
    crate::toolchain::Toolchain::of_dir(&d)
        .and_then(|t| crate::core_envs::of(t).read_version(root, &d))
}

/// Cargo.toml `[package] version` (`version.workspace = true` read from the root's `[workspace.package]`)
pub(crate) fn cargo_read(root: &Path, dir: &Path) -> Option<String> {
    let src = fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    match cargo_package_version(&src)? {
        CargoVersion::Own(v, _) => Some(v),
        CargoVersion::Inherited => {
            cargo_workspace_version(&fs::read_to_string(root.join("Cargo.toml")).ok()?)
                .map(|(v, _)| v)
        }
    }
}

/// Each component's manifest version, where it's a valid one: what its first tag is bumped from
pub fn bases(root: &Path, bitmap: &BitMap) -> HashMap<ComponentId, Semver> {
    bitmap
        .entries
        .iter()
        .filter_map(|e| Some((e.id(), Semver::parse(&read(root, e.root_dir())?)?)))
        .collect()
}

#[derive(Debug, Default)]
pub struct Written {
    /// absolute path → new content, for the files that change
    pub files: Vec<(PathBuf, String)>,
    /// what wasn't written, and why
    pub notes: Vec<String>,
}

/// The manifest files a tag edits: each read once, edited by whichever writer needs it (two can touch one file).
#[derive(Default)]
pub struct Edits {
    /// path → (original, edited)
    files: BTreeMap<PathBuf, (String, String)>,
}

impl Edits {
    /// The file as edited so far (read on first use); None when it doesn't exist.
    pub fn load(&mut self, p: &Path) -> Option<String> {
        if let Some((_, e)) = self.files.get(p) {
            return Some(e.clone());
        }
        let s = fs::read_to_string(p).ok()?;
        self.files.insert(p.to_path_buf(), (s.clone(), s.clone()));
        Some(s)
    }

    /// Replace the file's edited content (it must have been loaded).
    pub fn set(&mut self, p: &Path, content: String) {
        if let Some(f) = self.files.get_mut(p) {
            f.1 = content;
        }
    }
}

/// What a core env's version writer gets: the components of its own that a tag moved, every component's directory
/// (and the root's) for the pins on them, the edits so far and the notes to report.
pub struct VersionWrite<'a> {
    pub root: &'a Path,
    pub bitmap: &'a BitMap,
    /// (component, rootDir, new version, as the tag wrote it)
    pub tagged: Vec<(ComponentId, String, Semver, String)>,
    pub dirs_all: &'a [String],
    pub edits: &'a mut Edits,
    pub notes: &'a mut Vec<String>,
}

/// The manifest edits for `tagged` (component → its new version): each one's own version, and the ranges the
/// workspace's packages have on it that the new version leaves (`workspace:` and path-only references follow
/// on their own). npm packages' here; a crate's, a Python project's, a Java module's by its core env.
pub fn write(root: &Path, bitmap: &BitMap, tagged: &[(ComponentId, String)]) -> Result<Written> {
    let mut out = Written::default();
    let dirs: HashMap<ComponentId, String> = bitmap
        .entries
        .iter()
        .map(|e| (e.id(), e.root_dir().to_string()))
        .collect();
    let mut edits = Edits::default();
    // the directories whose packages (and the root's) may pin what was tagged
    let mut dirs_all: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    dirs_all.push(".".into());
    dirs_all.sort();
    dirs_all.dedup();
    let mut npm_names: HashMap<String, Semver> = HashMap::new();
    let mut by_env: std::collections::BTreeMap<
        crate::toolchain::Toolchain,
        Vec<(ComponentId, String, Semver, String)>,
    > = Default::default();
    for (id, version) in tagged {
        let (Some(dir), Some(v)) = (dirs.get(id), Semver::parse(version)) else {
            continue;
        };
        let pj_path = root.join(dir).join("package.json");
        if let Some(src) = edits.load(&pj_path) {
            let Ok(pj) = serde_json::from_str::<Value>(src.trim_start_matches('\u{feff}')) else {
                continue;
            };
            if let Some(name) = pj["name"].as_str() {
                npm_names.insert(name.to_string(), v.clone());
            }
            // a package without a version (an app, a private package) stays without one
            if pj["version"].as_str().is_some_and(|old| old != version) {
                let edited = jsonc::set_string(&src, &["version"], version)?;
                edits.set(&pj_path, edited);
            }
        } else if let Some(t) = crate::toolchain::Toolchain::of_dir(&root.join(dir)) {
            by_env
                .entry(t)
                .or_default()
                .push((id.clone(), dir.clone(), v, version.clone()));
        }
    }
    // a core env component whose manifest has no version bitx can read (one a build plugin sets, okhttp's) or none
    // that's semver (Jenkins' `2.593-SNAPSHOT`): its tag started from nothing, and isn't written back
    let mut unread: Vec<String> = Vec::new();
    let mut not_semver: Vec<String> = Vec::new();
    // (a Go module's version is a git tag, never a manifest's: its writer says when it has none)
    for (id, dir, _, _) in by_env
        .iter()
        .filter(|(t, _)| **t != crate::toolchain::Toolchain::Go)
        .flat_map(|(_, l)| l)
    {
        match read(root, dir) {
            None => unread.push(id.to_string()),
            Some(v) if Semver::parse(&v).is_none() => not_semver.push(format!("{id} ({v})")),
            Some(_) => {}
        }
    }
    let listed = |l: &[String]| {
        if l.len() > 4 {
            format!("{} +{} more", l[..4].join(", "), l.len() - 4)
        } else {
            l.join(", ")
        }
    };
    if !unread.is_empty() {
        out.notes.push(format!("no version in the manifest (a build plugin may set it): {} - versioned from 0.0.1, nothing written", listed(&unread)));
    }
    if !not_semver.is_empty() {
        out.notes.push(format!(
            "manifest version isn't semver: {} - versioned from 0.0.1",
            listed(&not_semver)
        ));
    }
    // each core env: its components' versions and the pins on them (in the order commands run them)
    for env in crate::core_envs::all() {
        let Some(mine) = by_env.remove(&env.toolchain()) else {
            continue;
        };
        env.write_versions(VersionWrite {
            root,
            bitmap,
            tagged: mine,
            dirs_all: &dirs_all,
            edits: &mut edits,
            notes: &mut out.notes,
        })?;
    }
    if !npm_names.is_empty() {
        for dir in &dirs_all {
            let p = root.join(dir).join("package.json");
            let Some(mut src) = edits.load(&p) else {
                continue;
            };
            let Ok(pj) = serde_json::from_str::<Value>(src.trim_start_matches('\u{feff}')) else {
                continue;
            };
            for section in NPM_DEP_SECTIONS {
                let Some(deps) = pj[*section].as_object() else {
                    continue;
                };
                for (name, range) in deps {
                    let (Some(v), Some(range)) = (npm_names.get(name), range.as_str()) else {
                        continue;
                    };
                    if let Some(new) = npm_range_for(range, v) {
                        src = jsonc::set_string(&src, &[section, name], &new)?;
                    }
                }
            }
            edits.set(&p, src);
        }
    }
    out.files = edits
        .files
        .into_iter()
        .filter(|(_, (a, b))| a != b)
        .map(|(p, (_, b))| (p, b))
        .collect();
    Ok(out)
}

/// Crates: each one's `[package] version` (a version inherited from `[workspace.package]` written there when every
/// crate inheriting it got the same one), and the requirements on them in every crate's (and the root's) Cargo.toml.
pub(crate) fn cargo_write(w: VersionWrite) -> Result<()> {
    let VersionWrite {
        root,
        bitmap,
        tagged,
        dirs_all,
        edits,
        notes,
    } = w;
    let mut crate_names: HashMap<String, Semver> = HashMap::new();
    // crates whose version is the workspace's: written there when they all get the same one
    let mut inherited: Vec<(String, String)> = Vec::new();
    // crate → its new version, for Cargo.lock
    let mut locked: Vec<(String, String)> = Vec::new();
    let mut inherited_names: Vec<String> = Vec::new();
    // (a vendored crate keeps upstream's version: never bumped in its Cargo.toml, nor in the requirements on it)
    let vendored = crate::cargo::vendored_dirs(root);
    for (id, dir, v, version) in &tagged {
        if vendored.contains(&crate::core_envs::normalize(dir)) {
            continue;
        }
        let version = version.clone();
        let cargo_path = root.join(dir).join("Cargo.toml");
        let Some(src) = edits.load(&cargo_path) else {
            continue;
        };
        let name = cargo_package_name(&src);
        if let Some(name) = &name {
            crate_names.insert(name.clone(), v.clone());
        }
        match cargo_package_version(&src) {
            Some(CargoVersion::Own(old, span)) if old != version => {
                edits.set(
                    &cargo_path,
                    format!("{}{version}{}", &src[..span.0], &src[span.1..]),
                );
                locked.extend(name.map(|n| (n, version.clone())));
            }
            Some(CargoVersion::Inherited) => {
                inherited.push((id.to_string(), version.clone()));
                inherited_names.extend(name);
            }
            _ => {}
        }
    }
    if !inherited.is_empty() {
        // every crate that inherits the workspace's version, tagged or not
        let inheriting: Vec<String> = bitmap
            .entries
            .iter()
            .filter(|e| {
                fs::read_to_string(root.join(e.root_dir()).join("Cargo.toml"))
                    .ok()
                    .and_then(|s| cargo_package_version(&s))
                    .is_some_and(|c| matches!(c, CargoVersion::Inherited))
            })
            .map(|e| e.id().to_string())
            .collect();
        let versions: std::collections::BTreeSet<&String> =
            inherited.iter().map(|(_, v)| v).collect();
        let all_tagged = inheriting
            .iter()
            .all(|i| inherited.iter().any(|(t, _)| t == i));
        let root_toml = root.join("Cargo.toml");
        match (versions.len(), all_tagged, edits.load(&root_toml)) {
            (1, true, Some(src)) => {
                let version = versions.into_iter().next().unwrap();
                if let Some((_, span)) = cargo_workspace_version(&src).filter(|(old, _)| old != version) {
                    edits.set(&root_toml, format!("{}{version}{}", &src[..span.0], &src[span.1..]));
                    locked.extend(inherited_names.iter().map(|n| (n.clone(), version.clone())));
                }
            }
            _ => notes.push(format!(
                "Cargo.toml [workspace.package] version not changed: {} inherit it, and the tag gave them different versions (set version in each crate's Cargo.toml to version them apart)",
                inheriting.join(", ")
            )),
        }
    }
    if !crate_names.is_empty() {
        for dir in dirs_all {
            let p = root.join(dir).join("Cargo.toml");
            let Some(src) = edits.load(&p) else { continue };
            edits.set(&p, cargo_dep_reqs(&src, &crate_names));
        }
    }
    // Cargo.lock follows (else `cargo --locked` fails on the workspace's own crates' versions)
    let lock = root.join("Cargo.lock");
    if !locked.is_empty() {
        if let Some(src) = edits.load(&lock) {
            edits.set(&lock, cargo_lock_versions(&src, &locked));
        }
    }
    Ok(())
}

/// Cargo.lock with the workspace's crates (`[[package]]`s without a `source`) at their new versions, and the
/// dependency entries naming one with its version (`"name 1.2.0"`, written when several versions are locked) too.
fn cargo_lock_versions(src: &str, locked: &[(String, String)]) -> String {
    let new_of = |n: &str| locked.iter().find(|(c, _)| c == n).map(|(_, v)| v.as_str());
    let mut renamed: Vec<(String, String, String)> = Vec::new();
    let mut out = String::with_capacity(src.len());
    for block in src.split_inclusive("[[package]]") {
        let field = |k: &str| {
            block.lines().find_map(|l| {
                l.strip_prefix(&format!("{k} = \""))
                    .and_then(|r| r.strip_suffix('"'))
                    .map(String::from)
            })
        };
        let (name, version, local) = (
            field("name"),
            field("version"),
            !block.lines().any(|l| l.starts_with("source = ")),
        );
        match (name, version) {
            (Some(n), Some(old)) if local && new_of(&n).is_some_and(|v| v != old) => {
                let new = new_of(&n).unwrap().to_string();
                out.push_str(&block.replacen(
                    &format!("version = \"{old}\""),
                    &format!("version = \"{new}\""),
                    1,
                ));
                renamed.push((n, old, new));
            }
            _ => out.push_str(block),
        }
    }
    for (n, old, new) in renamed {
        out = out.replace(&format!("\"{n} {old}\""), &format!("\"{n} {new}\""));
    }
    out
}

/// Python projects: each one's own version (a dynamic one stays its build backend's), and the `==` / `~=` / Poetry
/// pins on them in every project's (and the root's) pyproject.toml.
pub(crate) fn python_write(w: VersionWrite) -> Result<()> {
    let VersionWrite {
        root,
        tagged,
        dirs_all,
        edits,
        notes,
        ..
    } = w;
    let mut python_names: HashMap<String, Semver> = HashMap::new();
    let mut git_versioned: Vec<String> = Vec::new();
    for (_, dir, v, version) in &tagged {
        let version = version.clone();
        let pyproject_path = root.join(dir).join(crate::python::PYPROJECT);
        let Some(src) = edits.load(&pyproject_path) else {
            continue;
        };
        if let Some(name) = toml::from_str::<toml::Value>(&src)
            .ok()
            .as_ref()
            .and_then(crate::python::project_name)
        {
            python_names.insert(normalize_python_name(&name), v.clone());
        }
        if let Some((old, span)) = pyproject_version(&src) {
            // (one that isn't semver - dagster's `1!0+dev` placeholder its release sets, pinned by its other projects
            // as it is - stays: bitx's version is recorded, not written)
            if old != version && crate::semver::Semver::parse(&old).is_some() {
                edits.set(
                    &pyproject_path,
                    format!("{}{version}{}", &src[..span.0], &src[span.1..]),
                );
            }
            continue;
        }
        // a dynamic version: written where the build backend reads it (a module's `__version__`, a VERSION file);
        // one computed from git tags isn't written (the build gets it from bitx)
        let source = toml::from_str::<toml::Value>(&src)
            .ok()
            .and_then(|v| crate::python::version_source(&root.join(dir), &v));
        match source {
            Some(crate::python::VersionSource::File { path, assign }) => {
                let Some(file_src) = edits.load(&path) else {
                    continue;
                };
                let edited = if assign {
                    match crate::python::assigned_version_span(&file_src) {
                        Some((a, b)) if file_src[a..b] != version => {
                            format!("{}{version}{}", &file_src[..a], &file_src[b..])
                        }
                        _ => continue,
                    }
                } else {
                    format!("{version}\n")
                };
                edits.set(&path, edited);
            }
            Some(crate::python::VersionSource::Git(tool)) => {
                git_versioned.push(format!("{dir} ({tool})"))
            }
            None => {}
        }
    }
    if !git_versioned.is_empty() {
        notes.push(format!("version computed from git tags, recorded by bitx and handed to the build (no git tag is created): {}", git_versioned.join(", ")));
    }
    if !python_names.is_empty() {
        for dir in dirs_all {
            let p = root.join(dir).join(crate::python::PYPROJECT);
            let Some(src) = edits.load(&p) else { continue };
            edits.set(&p, python_dep_reqs(&src, &python_names));
        }
    }
    Ok(())
}

/// Java modules: a Maven module's own `<version>` (one inherited from its parent stays the parent's), a Gradle
/// module's build file or gradle.properties version (the root gradle.properties', shared, isn't rewritten per
/// module), and the literal `<version>` pins on them in every pom.xml.
pub(crate) fn java_write(w: VersionWrite) -> Result<()> {
    let VersionWrite {
        root,
        tagged,
        dirs_all,
        edits,
        notes,
        ..
    } = w;
    // Maven modules by artifactId
    let mut maven_names: HashMap<String, Semver> = HashMap::new();
    let mut gradle_shared: Vec<String> = Vec::new();
    let mut maven_inherited: Vec<String> = Vec::new();
    for (id, dir, v, version) in &tagged {
        let version = version.clone();
        let pom_path = root.join(dir).join(crate::java::POM);
        let gradle_path = crate::java::gradle_build_file(&root.join(dir));
        if let Some(src) = edits.load(&pom_path) {
            let Some(pom) = crate::java::parse_pom(&src) else {
                continue;
            };
            if let Some(a) = &pom.artifact_id {
                maven_names.insert(a.clone(), v.clone());
            }
            match pom.version.filter(|o| !o.value.contains("${")) {
                Some(own) if own.value != version => edits.set(
                    &pom_path,
                    format!("{}{version}{}", &src[..own.span.0], &src[own.span.1..]),
                ),
                Some(_) => {}
                None => maven_inherited.push(id.to_string()),
            }
        } else if let Some(build) = gradle_path.as_ref().and_then(|p| edits.load(p)) {
            let props_path = root.join(dir).join("gradle.properties");
            if let Some(own) = crate::java::gradle_version(&build) {
                if own.value != version {
                    edits.set(
                        gradle_path.as_ref().unwrap(),
                        format!("{}{version}{}", &build[..own.span.0], &build[own.span.1..]),
                    );
                }
            } else if let Some(props) = edits
                .load(&props_path)
                .filter(|p| properties_version(p).is_some())
            {
                let (old, span) = properties_version(&props).unwrap();
                if old != version {
                    edits.set(
                        &props_path,
                        format!("{}{version}{}", &props[..span.0], &props[span.1..]),
                    );
                }
            } else if fs::read_to_string(root.join("gradle.properties"))
                .ok()
                .as_deref()
                .and_then(properties_version)
                .is_some()
            {
                gradle_shared.push(id.to_string());
            }
        }
    }
    if !maven_inherited.is_empty() {
        notes.push(format!("pom.xml version not changed: {} take their parent's (give a module a <version> of its own to version it apart)", maven_inherited.join(", ")));
    }
    if !gradle_shared.is_empty() {
        notes.push(format!(
            "gradle.properties version not changed: {} take the root's (set version in each module's build file to version them apart)",
            gradle_shared.join(", ")
        ));
    }
    if !maven_names.is_empty() {
        for dir in dirs_all {
            let p = root.join(dir).join(crate::java::POM);
            let Some(src) = edits.load(&p) else { continue };
            let Some(pom) = crate::java::parse_pom(&src) else {
                continue;
            };
            // a literal <version> on a workspace module the tag moved (Maven pins exact versions)
            let mut changes: Vec<((usize, usize), String)> = pom
                .dependencies
                .iter()
                .filter_map(|(a, ver)| {
                    let (v, ver) = (maven_names.get(a)?, ver.as_ref()?);
                    (ver.value != v.to_string()).then(|| (ver.span, v.to_string()))
                })
                .collect();
            changes.sort_by(|a, b| b.0 .0.cmp(&a.0 .0));
            let mut edited = src.clone();
            for ((s, e), new) in changes {
                edited.replace_range(s..e, &new);
            }
            edits.set(&p, edited);
        }
    }
    Ok(())
}

/// Go modules: a module's version is its release's git tag (`libs/money/v1.2.0`), nothing in its go.mod to write.
/// The requires other modules have on it move to the new version where they resolve in the repository - a replace
/// pointing at its directory, or the workspace's go.work using both modules; one resolved from a release keeps it
/// until the new one is tagged. A v2+ version needs the module path's `/vN` suffix: not rewritten, said so.
pub(crate) fn go_write(w: VersionWrite) -> Result<()> {
    let VersionWrite {
        root,
        tagged,
        dirs_all,
        edits,
        notes,
        ..
    } = w;
    let norm = |d: &str| crate::core_envs::normalize(d);
    let work: Option<Vec<String>> =
        crate::go::read_go_work(root).map(|w| w.uses.iter().map(|u| norm(u)).collect());
    // module path → (new version, its directory)
    let mut moved: HashMap<String, (Semver, String)> = HashMap::new();
    let mut untagged: Vec<String> = Vec::new();
    let mut majors: Vec<String> = Vec::new();
    for (id, dir, v, _) in &tagged {
        let Some(path) = crate::go::read_go_mod(&root.join(dir)).and_then(|m| m.module) else {
            continue;
        };
        if crate::go::module_version(&root.join(dir)).is_none() {
            let prefix = crate::go::tag_prefix(&root.join(dir)).unwrap_or_default();
            untagged.push(format!("{id} ({prefix}v{v})"));
        }
        let fits = match crate::go::path_major(&path) {
            Some(m) => m == v.major,
            None => v.major < 2,
        };
        if !fits {
            majors.push(format!("{id} ({path} at v{v})"));
            continue;
        }
        moved.insert(path, (v.clone(), norm(dir)));
    }
    let listed = |l: &[String]| {
        if l.len() > 4 {
            format!("{} +{} more", l[..4].join(", "), l.len() - 4)
        } else {
            l.join(", ")
        }
    };
    if !untagged.is_empty() {
        notes.push(format!("Go modules are versioned by their release's git tag, which none has yet: {} - tag the release to version them as Go does", listed(&untagged)));
    }
    if !majors.is_empty() {
        notes.push(format!("a Go module at v2 or later needs its module path to end in its major version (/vN): {} - go.mod and the requires on it not changed", listed(&majors)));
    }
    if moved.is_empty() {
        return Ok(());
    }
    let mut waiting: Vec<String> = Vec::new();
    for dir in dirs_all {
        let p = root.join(dir).join(crate::go::GO_MOD);
        let Some(src) = edits.load(&p) else { continue };
        let m = crate::go::parse_go_mod(&src);
        let mut changes: Vec<((usize, usize), String)> = Vec::new();
        for r in &m.requires {
            let Some((v, dep_dir)) = moved.get(&r.path) else {
                continue;
            };
            let new = format!("v{v}");
            if r.version == new {
                continue;
            }
            let local = m.replaces.iter().any(|x| x.from == r.path && x.local())
                || work
                    .as_ref()
                    .is_some_and(|u| u.contains(&norm(dir)) && u.contains(dep_dir));
            if !local {
                waiting.push(format!("{} ({})", r.path, norm(dir)));
                continue;
            }
            changes.push((r.span, new));
        }
        changes.sort_by(|a, b| b.0 .0.cmp(&a.0 .0));
        let mut edited = src.clone();
        for ((s, e), new) in changes {
            edited.replace_range(s..e, &new);
        }
        edits.set(&p, edited);
    }
    if !waiting.is_empty() {
        notes.push(format!("go.mod requires resolved from a release not changed: {} - they move once the new version is tagged (go get)", listed(&waiting)));
    }
    Ok(())
}

/// `version=1.2.0` in a gradle.properties: the version and its span
fn properties_version(src: &str) -> Option<(String, (usize, usize))> {
    let mut off = 0;
    for line in src.split_inclusive('\n') {
        let at = off;
        off += line.len();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim() != "version" || line.trim_start().starts_with('#') {
            continue;
        }
        let value = v.trim();
        let start = at + k.len() + 1 + (v.len() - v.trim_start().len());
        return Some((value.to_string(), (start, start + value.len())));
    }
    None
}

/// PEP 503: `Acme_Money.core` → `acme-money-core`
fn normalize_python_name(n: &str) -> String {
    let mut out = String::new();
    for c in n.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// The project's own version in a pyproject.toml (`[project]`, `[tool.poetry]`) and its content's span
fn pyproject_version(src: &str) -> Option<(String, (usize, usize))> {
    toml_lines(src)
        .into_iter()
        .filter(|(t, _, _)| t == "project" || t == "tool.poetry")
        .find_map(|(_, off, line)| {
            string_value(line, "version").map(|(v, (s, e))| (v.to_string(), (off + s, off + e)))
        })
}

/// `src` with the requirements on workspace projects that their new versions leave, moved to them: PEP 508 ones
/// (`"acme-money==1.2.0"`, `"acme-money~=1.2"` in `[project]` dependencies, optional dependencies and dependency
/// groups) and Poetry's (`acme-money = "^1.2"`). Lower bounds (`>=`) still hold - a tag only goes up.
fn python_dep_reqs(src: &str, projects: &HashMap<String, Semver>) -> String {
    let mut edits: Vec<((usize, usize), String)> = Vec::new();
    for (table, off, line) in toml_lines(src) {
        let pep508 = table == "project"
            || table == "project.optional-dependencies"
            || table == "dependency-groups";
        let poetry = table.starts_with("tool.poetry") && table.ends_with("dependencies");
        if pep508 {
            // every quoted string on the line that's a requirement
            let mut i = 0;
            while let Some(q) = line[i..].find(['"', '\'']).map(|q| q + i) {
                let quote = line.as_bytes()[q] as char;
                let Some(len) = line[q + 1..].find(quote) else {
                    break;
                };
                let body = &line[q + 1..q + 1 + len];
                if let Some(((s, e), new)) = pep508_edit(body, projects) {
                    edits.push(((off + q + 1 + s, off + q + 1 + e), new));
                }
                i = q + len + 2;
            }
        } else if poetry {
            let Some((key, _)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim().trim_matches(['"', '\'']);
            let Some(v) = projects.get(&normalize_python_name(key)) else {
                continue;
            };
            if let Some((req, (s, e))) =
                string_value(line, key).or_else(|| string_value(line, &format!("\"{key}\"")))
            {
                if let Some(new) = cargo_req_for(req, v) {
                    edits.push(((off + s, off + e), new));
                }
            }
        }
    }
    let mut out = src.to_string();
    edits.sort_by(|a, b| b.0 .0.cmp(&a.0 .0));
    for ((s, e), new) in edits {
        out.replace_range(s..e, &new);
    }
    out
}

/// A PEP 508 requirement on a workspace project with one `==` or `~=` specifier the project's new version leaves:
/// the version's span in `req` and what to write there. (Several specifiers, wildcards, URLs: left as they are.)
fn pep508_edit(req: &str, projects: &HashMap<String, Semver>) -> Option<((usize, usize), String)> {
    let spec_end = req.find(';').unwrap_or(req.len());
    let spec = &req[..spec_end];
    let name_end = spec
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(spec.len());
    let v = projects.get(&normalize_python_name(&spec[..name_end]))?;
    let mut rest_at = name_end;
    let rest = &spec[rest_at..];
    // extras: `name[cli]`
    let trimmed = rest.trim_start();
    rest_at += rest.len() - trimmed.len();
    let rest = if let Some(after) = trimmed.strip_prefix('[') {
        let close = after.find(']')?;
        rest_at += close + 2;
        &spec[rest_at..]
    } else {
        trimmed
    };
    let trimmed = rest.trim_start();
    rest_at += rest.len() - trimmed.len();
    let op = if trimmed.starts_with("==") && !trimmed.starts_with("===") {
        "=="
    } else if trimmed.starts_with("~=") {
        "~="
    } else {
        return None;
    };
    let after_op = &trimmed[2..];
    let ver = after_op.trim();
    if ver.is_empty() || ver.contains([',', '*', ' ']) {
        return None;
    }
    let ver_start = rest_at + 2 + (after_op.len() - after_op.trim_start().len());
    let parts: Vec<u64> = ver
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let all = [v.major, v.minor, v.patch];
    let new = match op {
        "==" => {
            let same = parts.iter().enumerate().all(|(i, p)| all.get(i) == Some(p))
                && (parts.len() >= 3 || all[parts.len()..].iter().all(|x| *x == 0));
            if same {
                return None;
            }
            v.to_string()
        }
        _ => {
            // `~=1.2` is >=1.2, ==1.*; `~=1.2.3` is >=1.2.3, ==1.2.*
            if parts.len() < 2 || parts.len() > 3 {
                return None;
            }
            let lower = Semver {
                major: parts[0],
                minor: parts[1],
                patch: *parts.get(2).unwrap_or(&0),
                pre: vec![],
            };
            let prefix_ok = parts[..parts.len() - 1]
                .iter()
                .enumerate()
                .all(|(i, p)| all[i] == *p);
            if *v >= lower && prefix_ok {
                return None;
            }
            all[..parts.len()]
                .iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(".")
        }
    };
    Some(((ver_start, ver_start + ver.len()), new))
}

/// The range to write for `range` on a package now at `v`: None when it still matches, or isn't a version range
/// (`workspace:`, `file:`, a tag, `*`). The operator stays (`^1.4.2` → `^2.0.0`, `1.4.2` → `2.0.0`).
fn npm_range_for(range: &str, v: &Semver) -> Option<String> {
    let r = range.trim();
    let not_semver = r.is_empty()
        || r == "*"
        || r == "latest"
        || r.contains(':')
        || r.contains("||")
        || r.contains(' ')
        || r.contains('x')
        || r.contains('X');
    if not_semver {
        return None;
    }
    if Range::parse(r)?.satisfies(v) {
        return None;
    }
    let op: String = r
        .chars()
        .take_while(|c| matches!(c, '^' | '~' | '=' | '>' | '<'))
        .collect();
    // `>=1.0.0` style lower bounds: still a lower bound, at the new version
    Some(format!("{op}{v}"))
}

enum CargoVersion {
    /// the version, and the byte span of its string's content
    Own(String, (usize, usize)),
    Inherited,
}

/// Lines of a TOML file with the table each is in (`package`, `workspace.package`, `dependencies.foo`…) and
/// its byte offset
fn toml_lines(src: &str) -> Vec<(String, usize, &str)> {
    let mut table = String::new();
    let mut out = Vec::new();
    let mut off = 0;
    for line in src.split_inclusive('\n') {
        let t = line.trim();
        if t.starts_with('[') && !t.starts_with("[[") {
            table = t
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("")
                .trim()
                .replace(['"', '\'', ' '], "");
        } else if t.starts_with("[[") {
            table = format!(
                "[[{}",
                t.trim_start_matches('[').split(']').next().unwrap_or("")
            );
        }
        out.push((table.clone(), off, line));
        off += line.len();
    }
    out
}

/// `key = "value"` on a line: the value and its content's span within the line
fn string_value<'a>(line: &'a str, key: &str) -> Option<(&'a str, (usize, usize))> {
    let t = line.trim_start();
    let rest = t.strip_prefix(key)?;
    let rest_trim = rest.trim_start();
    let after_eq = rest_trim.strip_prefix('=')?.trim_start();
    let q = after_eq
        .chars()
        .next()
        .filter(|c| *c == '"' || *c == '\'')?;
    let body = &after_eq[1..];
    let end = body.find(q)?;
    let start = line.len() - after_eq.len() + 1;
    Some((&body[..end], (start, start + end)))
}

/// `key = "value"` inside an inline table (`{ path = "../a", version = "1" }`): the value and its span within
/// `s`. Only a key at a key's place counts: `version` inside another value (`path = "../version-utils"`) doesn't.
fn inline_value<'a>(s: &'a str, key: &str) -> Option<(&'a str, (usize, usize))> {
    s.match_indices(key).find_map(|(i, _)| {
        let before = s[..i].trim_end().chars().last();
        if !matches!(before, Some('{') | Some(',')) {
            return None;
        }
        string_value(&s[i..], key).map(|(v, (a, b))| (v, (i + a, i + b)))
    })
}

fn cargo_package_version(src: &str) -> Option<CargoVersion> {
    for (table, off, line) in toml_lines(src) {
        if table == "package.version" && line.trim_start().starts_with("workspace") {
            return Some(CargoVersion::Inherited);
        }
        if table != "package" {
            continue;
        }
        let t = line.trim_start();
        if t.starts_with("version.workspace")
            || (t.starts_with("version") && t.contains("workspace") && t.contains('{'))
        {
            return Some(CargoVersion::Inherited);
        }
        if let Some((v, (s, e))) = string_value(line, "version") {
            return Some(CargoVersion::Own(v.to_string(), (off + s, off + e)));
        }
    }
    None
}

fn cargo_workspace_version(src: &str) -> Option<(String, (usize, usize))> {
    toml_lines(src)
        .into_iter()
        .filter(|(t, _, _)| t == "workspace.package")
        .find_map(|(_, off, line)| {
            string_value(line, "version").map(|(v, (s, e))| (v.to_string(), (off + s, off + e)))
        })
}

fn cargo_package_name(src: &str) -> Option<String> {
    toml_lines(src)
        .into_iter()
        .filter(|(t, _, _)| t == "package")
        .find_map(|(_, _, line)| string_value(line, "name").map(|(v, _)| v.to_string()))
}

fn is_dep_table(t: &str) -> bool {
    let last = t.rsplit('.').next().unwrap_or(t);
    let base = t.strip_prefix("workspace.").unwrap_or(t);
    let base = if base.starts_with("target.") {
        base.rsplit_once('.').map_or(base, |(_, l)| l)
    } else {
        base
    };
    matches!(
        last,
        "dependencies" | "dev-dependencies" | "build-dependencies"
    ) && matches!(
        base,
        "dependencies" | "dev-dependencies" | "build-dependencies"
    )
}

/// `src` with the version requirements on workspace crates (path dependencies, inline `{ path, version }` or a
/// `[dependencies.<name>]` table) that the new versions leave, moved to them
fn cargo_dep_reqs(src: &str, crates: &HashMap<String, Semver>) -> String {
    let mut edits: Vec<((usize, usize), String)> = Vec::new();
    let lines = toml_lines(src);
    for (table, off, line) in &lines {
        // inline: `foo = { path = "../foo", version = "1.4" }` (or `package = "foo"` renaming it)
        if is_dep_table(table) && line.contains('{') && line.contains("path") {
            let Some((key, rest)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim().trim_matches('"');
            let name = inline_value(rest, "package")
                .map(|(v, _)| v.to_string())
                .unwrap_or_else(|| key.to_string());
            let Some(v) = crates.get(&name) else { continue };
            if let Some((req, (s, e))) = inline_value(rest, "version") {
                if let Some(new) = cargo_req_for(req, v) {
                    let base = off + line.len() - rest.len();
                    edits.push(((base + s, base + e), new));
                }
            }
        }
        // a table: `[dependencies.foo]` … `version = "1.4"` (with a `path`)
        if let Some((parent, name)) = table.rsplit_once('.') {
            if is_dep_table(parent) {
                let Some(v) = crates.get(name).or_else(|| {
                    lines
                        .iter()
                        .filter(|(t, _, _)| t == table)
                        .find_map(|(_, _, l)| {
                            string_value(l, "package").and_then(|(p, _)| crates.get(p))
                        })
                }) else {
                    continue;
                };
                let has_path = lines
                    .iter()
                    .any(|(t, _, l)| t == table && l.trim_start().starts_with("path"));
                if let (true, Some((req, (s, e)))) = (has_path, string_value(line, "version")) {
                    if let Some(new) = cargo_req_for(req, v) {
                        edits.push(((off + s, off + e), new));
                    }
                }
            }
        }
    }
    let mut out = src.to_string();
    edits.sort_by(|a, b| b.0 .0.cmp(&a.0 .0));
    for ((s, e), new) in edits {
        out.replace_range(s..e, &new);
    }
    out
}

/// The requirement to write for Cargo `req` on a crate now at `v`, None while it still matches (or isn't one
/// this reads: comparisons, several, wildcards). Keeps the operator and the precision (`1.4` → `2.0`).
fn cargo_req_for(req: &str, v: &Semver) -> Option<String> {
    let r = req.trim();
    if r.is_empty() || r.contains([',', '*', '>', '<', ' ']) || r.contains('-') {
        return None;
    }
    let (op, rest) = match r.chars().next()? {
        c @ ('^' | '~' | '=') => (c.to_string(), &r[1..]),
        _ => (String::new(), r),
    };
    let parts: Vec<u64> = rest
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let lower = Semver {
        major: parts[0],
        minor: *parts.get(1).unwrap_or(&0),
        patch: *parts.get(2).unwrap_or(&0),
        pre: vec![],
    };
    let ok = *v >= lower
        && match op.as_str() {
            // `=1.2` is 1.2.*, `=1` 1.*
            "=" => {
                v.major == parts[0]
                    && parts.get(1).is_none_or(|m| v.minor == *m)
                    && parts.get(2).is_none_or(|p| v.patch == *p)
            }
            "~" => v.major == parts[0] && (parts.len() < 2 || v.minor == parts[1]),
            // caret, the default: the leftmost non-zero part given stays
            _ => {
                if parts[0] > 0 || parts.len() == 1 {
                    v.major == parts[0]
                } else if parts.len() == 2 || parts[1] > 0 {
                    v.major == 0 && v.minor == parts[1]
                } else {
                    v.major == 0 && v.minor == 0 && v.patch == parts[2]
                }
            }
        };
    if ok {
        return None;
    }
    let all = [v.major, v.minor, v.patch];
    Some(format!(
        "{op}{}",
        all[..parts.len()]
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(".")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sv(s: &str) -> Semver {
        Semver::parse(s).unwrap()
    }

    #[test]
    fn npm_ranges_move_only_when_left() {
        assert_eq!(npm_range_for("^1.4.2", &sv("1.5.0")), None);
        assert_eq!(
            npm_range_for("^1.4.2", &sv("2.0.0")).as_deref(),
            Some("^2.0.0")
        );
        assert_eq!(
            npm_range_for("~1.4.2", &sv("1.5.0")).as_deref(),
            Some("~1.5.0")
        );
        assert_eq!(
            npm_range_for("1.4.2", &sv("1.4.3")).as_deref(),
            Some("1.4.3")
        );
        assert_eq!(
            npm_range_for("^0.3.1", &sv("0.4.0")).as_deref(),
            Some("^0.4.0")
        );
        for r in [
            "workspace:*",
            "workspace:^1.0.0",
            "file:../a",
            "*",
            "latest",
            "1.x",
            "^1 || ^2",
            "npm:other@1",
        ] {
            assert_eq!(npm_range_for(r, &sv("9.0.0")), None, "{r}");
        }
    }

    #[test]
    fn python_requirements_follow_exact_and_compatible_releases() {
        let projects: HashMap<String, Semver> = [("acme-money".to_string(), sv("2.0.0"))].into();
        let src = "[project]\nname = \"pay\"\nversion = \"1.0.0\"\ndependencies = [\n  \"Acme_Money[fx]==1.2.0 ; python_version >= '3.9'\",\n  \"requests>=2\",\n  'acme-money~=1.2',\n]\n\n[project.optional-dependencies]\ndev = [\"acme-money>=1.0\"]\n\n[tool.poetry.dependencies]\nacme-money = \"^1.2\"\n";
        let out = python_dep_reqs(src, &projects);
        assert!(
            out.contains("\"Acme_Money[fx]==2.0.0 ; python_version >= '3.9'\""),
            "{out}"
        );
        assert!(out.contains("'acme-money~=2.0'"), "{out}");
        assert!(out.contains("\"acme-money>=1.0\""), "{out}");
        assert!(out.contains("acme-money = \"^2.0\""), "{out}");
        assert!(
            out.contains("\"requests>=2\"") && out.contains("version = \"1.0.0\""),
            "{out}"
        );
        // still matching: unchanged
        let projects: HashMap<String, Semver> = [("acme-money".to_string(), sv("1.2.0"))].into();
        assert_eq!(
            python_dep_reqs(
                "[project]\ndependencies = [\"acme-money==1.2\", \"acme-money~=1.1\"]\n",
                &projects
            ),
            "[project]\ndependencies = [\"acme-money==1.2\", \"acme-money~=1.1\"]\n"
        );
    }

    #[test]
    fn a_pyproject_version_is_its_projects() {
        let src = "[tool.ruff]\nversion = \"9\"\n[project]\nname = \"x\"\nversion = \"0.3.1\" # release\n";
        let (v, (s, e)) = pyproject_version(src).unwrap();
        assert_eq!((v.as_str(), &src[s..e]), ("0.3.1", "0.3.1"));
        assert_eq!(
            pyproject_version("[project]\nname = \"x\"\ndynamic = [\"version\"]\n"),
            None
        );
    }

    #[test]
    fn cargo_reqs_follow_caret_tilde_and_exact() {
        assert_eq!(cargo_req_for("1.4", &sv("1.5.0")), None);
        assert_eq!(cargo_req_for("1.4", &sv("2.0.0")).as_deref(), Some("2.0"));
        assert_eq!(
            cargo_req_for("1.4.2", &sv("2.0.0")).as_deref(),
            Some("2.0.0")
        );
        assert_eq!(cargo_req_for("0.3", &sv("0.3.9")), None);
        assert_eq!(cargo_req_for("0.3", &sv("0.4.0")).as_deref(), Some("0.4"));
        assert_eq!(cargo_req_for("~1.4", &sv("1.5.0")).as_deref(), Some("~1.5"));
        assert_eq!(
            cargo_req_for("=1.4.2", &sv("1.4.3")).as_deref(),
            Some("=1.4.3")
        );
        assert_eq!(cargo_req_for(">=1, <3", &sv("9.0.0")), None);
    }

    #[test]
    fn cargo_versions_read_and_edit_in_place() {
        let tricky = "[dependencies]\nvu = { path = \"../version-utils\", version = \"1.0\" }\n";
        let vu: HashMap<String, Semver> = [("vu".to_string(), sv("2.0.0"))].into_iter().collect();
        assert_eq!(
            cargo_dep_reqs(tricky, &vu),
            "[dependencies]\nvu = { path = \"../version-utils\", version = \"2.0\" }\n"
        );
        let src = "[package]\nname = \"foo\" # the crate\nversion = \"1.4.2\"   # keep me\nedition = \"2021\"\n\n[dependencies]\nbar = { path = \"../bar\", version = \"0.3\" }\nbaz = { version = \"1\", path = \"../baz\", features = [\"x\"] }\nserde = \"1\"\n\n[dependencies.qux]\npath = \"../qux\"\nversion = \"2.1\"\n";
        let Some(CargoVersion::Own(v, (s, e))) = cargo_package_version(src) else {
            panic!()
        };
        assert_eq!(v, "1.4.2");
        assert_eq!(&src[s..e], "1.4.2");
        assert_eq!(cargo_package_name(src).as_deref(), Some("foo"));
        let crates: HashMap<String, Semver> = [
            ("bar", "0.4.0"),
            ("baz", "1.9.0"),
            ("qux", "3.0.0"),
            ("serde", "9.0.0"),
        ]
        .iter()
        .map(|(n, v)| (n.to_string(), sv(v)))
        .collect();
        let out = cargo_dep_reqs(src, &crates);
        assert!(
            out.contains("bar = { path = \"../bar\", version = \"0.4\" }"),
            "{out}"
        );
        assert!(
            out.contains("baz = { version = \"1\", path = \"../baz\", features = [\"x\"] }"),
            "{out}"
        );
        assert!(
            out.contains("serde = \"1\""),
            "a registry dependency isn't the workspace's crate: {out}"
        );
        assert!(
            out.contains("[dependencies.qux]\npath = \"../qux\"\nversion = \"3.0\""),
            "{out}"
        );
        assert!(out.contains("version = \"1.4.2\"   # keep me"), "{out}");
    }

    #[test]
    fn cargo_inherited_versions() {
        assert!(matches!(
            cargo_package_version("[package]\nname = \"a\"\nversion.workspace = true\n"),
            Some(CargoVersion::Inherited)
        ));
        assert!(matches!(
            cargo_package_version("[package]\nname = \"a\"\nversion = { workspace = true }\n"),
            Some(CargoVersion::Inherited)
        ));
        let root = "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nversion = \"0.2.0\"\n";
        assert_eq!(
            cargo_workspace_version(root).map(|(v, _)| v).as_deref(),
            Some("0.2.0")
        );
        let lock = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.2.0\"\n\n[[package]]\nname = \"a\"\nversion = \"0.2.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"b\"\nversion = \"1.0.0\"\ndependencies = [\n \"a 0.2.0\",\n \"a 0.2.0 (registry+https://github.com/rust-lang/crates.io-index)\",\n]\n";
        let got = cargo_lock_versions(lock, &[("a".into(), "0.3.0".into())]);
        assert!(
            got.contains("name = \"a\"\nversion = \"0.3.0\"\n\n")
                && got.contains("version = \"0.2.0\"\nsource")
                && got.contains("\"a 0.3.0\",")
                && got.contains("\"a 0.2.0 (registry"),
            "{got}"
        );
        let ws_deps = "[workspace.dependencies]\na = { path = \"a\", version = \"0.2.0\" }\n";
        let crates: HashMap<String, Semver> =
            [("a".to_string(), sv("0.3.0"))].into_iter().collect();
        assert_eq!(
            cargo_dep_reqs(ws_deps, &crates),
            "[workspace.dependencies]\na = { path = \"a\", version = \"0.3.0\" }\n"
        );
    }
}
