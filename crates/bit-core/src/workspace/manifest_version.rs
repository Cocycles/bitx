//! A manifest-mode workspace's versions live in its manifests: the `version` of each package.json, Cargo.toml,
//! pyproject.toml, pom.xml and Gradle build. `bitx tag` starts a package's first tag from it, and writes every tag back into it (and into the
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

const NPM_DEP_SECTIONS: &[&str] = &["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"];

/// The version a package's manifest declares: package.json `version`, else its core env's (a crate's, a Python
/// project's, a Java module's). None without one.
pub fn read(root: &Path, dir: &str) -> Option<String> {
    let d = root.join(dir);
    if let Ok(src) = fs::read_to_string(d.join("package.json")) {
        let pj: Value = serde_json::from_str(src.trim_start_matches('\u{feff}')).ok()?;
        let own = pj["version"].as_str().filter(|v| !v.is_empty()).map(String::from);
        // (a Java build's root with a package.json of no version - the workspace's, not a package's: its build's)
        if own.is_none() && java_build_root(root, dir) {
            return crate::core_envs::of(crate::toolchain::Toolchain::Java).read_version(root, &d);
        }
        return own;
    }
    toolchain_of(root, dir).and_then(|t| crate::core_envs::of(t).read_version(root, &d))
}

/// The workspace root as a Java build's root component (an aggregator pom, Gradle settings including projects: its
/// main file the root build file, as discovery makes it) beside a package.json that has no version: the package.json
/// is the workspace's (bitx's own, a JS tool's), the component's version its build's.
fn java_build_root(root: &Path, dir: &str) -> bool {
    if crate::core_envs::normalize(dir) != "." || !crate::java::is_aggregator_root(root) {
        return false;
    }
    fs::read_to_string(root.join("package.json")).ok().and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok()).is_some_and(|pj| pj["version"].as_str().is_none_or(|v| v.is_empty()))
}

/// The Maven lockstep groups among `tagged`: each component whose pom has its own version, with the components
/// taking their version from it (no `<version>` of their own, their `<parent>` it at that version) - when every one
/// of those is tagged too. Parent first.
pub fn maven_lockstep_groups(root: &Path, bitmap: &BitMap, tagged: &[ComponentId]) -> Vec<Vec<ComponentId>> {
    let poms: Vec<(ComponentId, crate::java::Pom)> = bitmap.entries.iter().filter_map(|e| Some((e.id(), crate::java::read_pom(&root.join(e.root_dir()))?))).collect();
    let mut out = Vec::new();
    for (id, pom) in poms.iter().filter(|(id, _)| tagged.contains(id)) {
        let (Some(group), Some(artifact), Some(own)) = (pom.group_id.as_deref(), pom.artifact_id.as_deref(), pom.version.as_ref().filter(|v| !v.value.contains("${"))) else { continue };
        let children: Vec<&ComponentId> = poms
            .iter()
            .filter(|(c, p)| c != id && p.version.is_none() && p.parent_group_id.as_deref() == Some(group) && p.parent_artifact_id.as_deref() == Some(artifact) && p.parent_version.as_deref() == Some(own.value.as_str()))
            .map(|(c, _)| c)
            .collect();
        if !children.is_empty() && children.iter().all(|c| tagged.contains(c)) {
            out.push(std::iter::once(id.clone()).chain(children.into_iter().cloned()).collect());
        }
    }
    out
}

/// The core env toolchain of the package at `dir`: its own, or - a Maven aggregator (a parent pom between the root and
/// its modules), the workspace root of a Java build that isn't a module itself (a Maven parent pom, a Gradle root
/// including projects) - Java's: its version is its build's.
fn toolchain_of(root: &Path, dir: &str) -> Option<crate::toolchain::Toolchain> {
    let d = root.join(dir);
    let java_build = !d.join("package.json").is_file() && (d.join(crate::java::POM).is_file() || (crate::core_envs::normalize(dir) == "." && crate::java::root_tool(&d).is_some()));
    crate::toolchain::Toolchain::of_dir(&d).or_else(|| java_build.then_some(crate::toolchain::Toolchain::Java))
}

/// Cargo.toml `[package] version` (`version.workspace = true` read from the root's `[workspace.package]`)
pub(crate) fn cargo_read(root: &Path, dir: &Path) -> Option<String> {
    let src = fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    match cargo_package_version(&src)? {
        CargoVersion::Own(v, _) => Some(v),
        CargoVersion::Inherited => cargo_workspace_version(&fs::read_to_string(root.join("Cargo.toml")).ok()?).map(|(v, _)| v),
    }
}

/// Each component's manifest version, where it's a valid one: what its first tag is bumped from
pub fn bases(root: &Path, bitmap: &BitMap) -> HashMap<ComponentId, Semver> {
    bitmap.entries.iter().filter_map(|e| Some((e.id(), Semver::parse(&read(root, e.root_dir())?)?))).collect()
}

#[derive(Debug, Default)]
pub struct Written {
    /// absolute path → new content, for the files that change
    pub files: Vec<(PathBuf, String)>,
    /// absolute path → content before, for the same files (what `bitx reset` puts back)
    pub before: Vec<(PathBuf, String)>,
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
    write_over(root, bitmap, tagged, &BTreeMap::new())
}

/// [`write`] on the files as `overlay` has them (absolute path → content; the others as on disk): what `bitx reset`
/// computes before writing anything. `Written.before` is the overlay's content where it has the file.
pub fn write_over(root: &Path, bitmap: &BitMap, tagged: &[(ComponentId, String)], overlay: &BTreeMap<PathBuf, String>) -> Result<Written> {
    let mut out = Written::default();
    let dirs: HashMap<ComponentId, String> = bitmap.entries.iter().map(|e| (e.id(), e.root_dir().to_string())).collect();
    let mut edits = Edits::default();
    for (p, c) in overlay {
        edits.files.insert(p.clone(), (c.clone(), c.clone()));
    }
    // the directories whose packages (and the root's) may pin what was tagged
    let mut dirs_all: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    dirs_all.push(".".into());
    dirs_all.sort();
    dirs_all.dedup();
    let mut npm_names: HashMap<String, Semver> = HashMap::new();
    let mut by_env: std::collections::BTreeMap<crate::toolchain::Toolchain, Vec<(ComponentId, String, Semver, String)>> = Default::default();
    for (id, version) in tagged {
        let (Some(dir), Some(v)) = (dirs.get(id), Semver::parse(version)) else { continue };
        let pj_path = root.join(dir).join("package.json");
        if java_build_root(root, dir) {
            // (its version is its build's: the package.json stays without one)
            by_env.entry(crate::toolchain::Toolchain::Java).or_default().push((id.clone(), dir.clone(), v, version.clone()));
        } else if let Some(src) = edits.load(&pj_path) {
            let Ok(pj) = serde_json::from_str::<Value>(src.trim_start_matches('\u{feff}')) else { continue };
            if let Some(name) = pj["name"].as_str() {
                npm_names.insert(name.to_string(), v.clone());
            }
            // a package without a version (an app, a private package) stays without one
            if pj["version"].as_str().is_some_and(|old| old != version) {
                let edited = jsonc::set_string(&src, &["version"], version)?;
                edits.set(&pj_path, edited);
            }
        } else if let Some(t) = toolchain_of(root, dir) {
            by_env.entry(t).or_default().push((id.clone(), dir.clone(), v, version.clone()));
        }
    }
    // a core env component whose manifest has no version bitx can read (one a build plugin sets, okhttp's) or none
    // that's semver (Jenkins' `2.593-SNAPSHOT`): its tag started from nothing, and isn't written back
    let mut unread: Vec<String> = Vec::new();
    let mut not_semver: Vec<String> = Vec::new();
    for (id, dir, _, _) in by_env.values().flatten() {
        match read(root, dir) {
            None => unread.push(id.to_string()),
            Some(v) if Semver::parse(&v).is_none() => not_semver.push(format!("{id} ({v})")),
            Some(_) => {}
        }
    }
    let listed = |l: &[String]| if l.len() > 4 { format!("{} +{} more", l[..4].join(", "), l.len() - 4) } else { l.join(", ") };
    if !unread.is_empty() {
        out.notes.push(format!("no version in the manifest (a build plugin may set it): {} - versioned from 0.0.1, nothing written", listed(&unread)));
    }
    if !not_semver.is_empty() {
        out.notes.push(format!("manifest version isn't semver: {} - versioned from 0.0.1", listed(&not_semver)));
    }
    // each core env: its components' versions and the pins on them (in the order commands run them)
    for env in crate::core_envs::all() {
        let Some(mine) = by_env.remove(&env.toolchain()) else { continue };
        env.write_versions(VersionWrite { root, bitmap, tagged: mine, dirs_all: &dirs_all, edits: &mut edits, notes: &mut out.notes })?;
    }
    if !npm_names.is_empty() {
        for dir in &dirs_all {
            let p = root.join(dir).join("package.json");
            let Some(mut src) = edits.load(&p) else { continue };
            let Ok(pj) = serde_json::from_str::<Value>(src.trim_start_matches('\u{feff}')) else { continue };
            for section in NPM_DEP_SECTIONS {
                let Some(deps) = pj[*section].as_object() else { continue };
                for (name, range) in deps {
                    let (Some(v), Some(range)) = (npm_names.get(name), range.as_str()) else { continue };
                    if let Some(new) = npm_range_for(range, v) {
                        src = jsonc::set_string(&src, &[section, name], &new)?;
                    }
                }
            }
            edits.set(&p, src);
        }
    }
    let changed: Vec<(PathBuf, (String, String))> = edits.files.into_iter().filter(|(_, (a, b))| a != b).collect();
    out.before = changed.iter().map(|(p, (a, _))| (p.clone(), a.clone())).collect();
    out.files = changed.into_iter().map(|(p, (_, b))| (p, b)).collect();
    Ok(out)
}

/// Crates: each one's `[package] version` (a version inherited from `[workspace.package]` written there when every
/// crate inheriting it got the same one), and the requirements on them in every crate's (and the root's) Cargo.toml.
pub(crate) fn cargo_write(w: VersionWrite) -> Result<()> {
    let VersionWrite { root, bitmap, tagged, dirs_all, edits, notes } = w;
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
        let Some(src) = edits.load(&cargo_path) else { continue };
        let name = cargo_package_name(&src);
        if let Some(name) = &name {
            crate_names.insert(name.clone(), v.clone());
        }
        match cargo_package_version(&src) {
            // (Cargo.lock follows even when the Cargo.toml already says it: a reset puts back a Cargo.toml whole,
            // then the lock entry in a Cargo.lock edited since)
            Some(CargoVersion::Own(old, span)) => {
                if old != version {
                    edits.set(&cargo_path, format!("{}{version}{}", &src[..span.0], &src[span.1..]));
                }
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
            .filter(|e| fs::read_to_string(root.join(e.root_dir()).join("Cargo.toml")).ok().and_then(|s| cargo_package_version(&s)).is_some_and(|c| matches!(c, CargoVersion::Inherited)))
            .map(|e| e.id().to_string())
            .collect();
        let versions: std::collections::BTreeSet<&String> = inherited.iter().map(|(_, v)| v).collect();
        let all_tagged = inheriting.iter().all(|i| inherited.iter().any(|(t, _)| t == i));
        let root_toml = root.join("Cargo.toml");
        match (versions.len(), all_tagged, edits.load(&root_toml)) {
            (1, true, Some(src)) => {
                let version = versions.into_iter().next().unwrap();
                if let Some((_, span)) = cargo_workspace_version(&src).filter(|(old, _)| old != version) {
                    edits.set(&root_toml, format!("{}{version}{}", &src[..span.0], &src[span.1..]));
                }
                locked.extend(inherited_names.iter().map(|n| (n.clone(), version.clone())));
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
        let field = |k: &str| block.lines().find_map(|l| l.strip_prefix(&format!("{k} = \"")).and_then(|r| r.strip_suffix('"')).map(String::from));
        let (name, version, local) = (field("name"), field("version"), !block.lines().any(|l| l.starts_with("source = ")));
        match (name, version) {
            (Some(n), Some(old)) if local && new_of(&n).is_some_and(|v| v != old) => {
                let new = new_of(&n).unwrap().to_string();
                out.push_str(&block.replacen(&format!("version = \"{old}\""), &format!("version = \"{new}\""), 1));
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
    let VersionWrite { root, tagged, dirs_all, edits, notes, .. } = w;
    let mut python_names: HashMap<String, Semver> = HashMap::new();
    let mut git_versioned: Vec<String> = Vec::new();
    for (_, dir, v, version) in &tagged {
        let version = version.clone();
        let pyproject_path = root.join(dir).join(crate::python::PYPROJECT);
        let Some(src) = edits.load(&pyproject_path) else { continue };
        if let Some(name) = toml::from_str::<toml::Value>(&src).ok().as_ref().and_then(crate::python::project_name) {
            python_names.insert(normalize_python_name(&name), v.clone());
        }
        if let Some((old, span)) = pyproject_version(&src) {
            // (one that isn't semver, or PEP 440 said in it - dagster's `1!0+dev` placeholder its release sets, pinned
            // by its other projects as it is - stays: bitx's version is recorded, not written)
            if !same_python_version(&old, &version) && crate::semver::Semver::parse(&crate::pep440::to_semver(&old).unwrap_or_else(|| old.clone())).is_some() {
                edits.set(&pyproject_path, format!("{}{version}{}", &src[..span.0], &src[span.1..]));
            }
            continue;
        }
        // a dynamic version: written where the build backend reads it (a module's `__version__`, a VERSION file);
        // one computed from git tags isn't written (the build gets it from bitx)
        let source = toml::from_str::<toml::Value>(&src).ok().and_then(|v| crate::python::version_source(&root.join(dir), &v));
        match source {
            Some(crate::python::VersionSource::File { path, assign }) => {
                let Some(file_src) = edits.load(&path) else { continue };
                let edited = if assign {
                    match crate::python::assigned_version_span(&file_src) {
                        // (compared as semver: `1.0rc1` stays when the tag is `1.0.0-rc.1`)
                        Some((a, b)) if !same_python_version(&file_src[a..b], &version) => format!("{}{version}{}", &file_src[..a], &file_src[b..]),
                        _ => continue,
                    }
                } else if same_python_version(file_src.trim(), &version) {
                    continue;
                } else {
                    format!("{version}\n")
                };
                edits.set(&path, edited);
            }
            Some(crate::python::VersionSource::Git(tool)) => git_versioned.push(format!("{dir} ({tool})")),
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

/// A Python version as written (PEP 440: `1.0rc1`) and a tag's semver (`1.0.0-rc.1`) name the same version
fn same_python_version(written: &str, version: &str) -> bool {
    written == version || crate::pep440::to_semver(written).as_deref() == Some(version)
}

/// Java modules: a Maven module's own `<version>` (one inherited from its parent stays the parent's), a Gradle
/// module's build file or gradle.properties version (the root gradle.properties', shared, isn't rewritten per
/// module), and the literal `<version>` pins on them in every pom.xml.
pub(crate) fn java_write(w: VersionWrite) -> Result<()> {
    let VersionWrite { root, bitmap, tagged, dirs_all, edits, notes } = w;
    let component_dirs: Vec<String> = bitmap.entries.iter().map(|e| crate::core_envs::normalize(e.root_dir())).collect();
    // Maven modules by their coordinates (groupId - their parent's when they have none -, artifactId)
    let mut maven_names: HashMap<(String, String), Semver> = HashMap::new();
    let mut gradle_shared: Vec<(String, String, String)> = Vec::new();
    // (modules taking the version the root build file sets - at its top, or in allprojects / subprojects)
    let mut gradle_root_build: Vec<String> = Vec::new();
    let mut maven_inherited: Vec<String> = Vec::new();
    // Maven poms whose own version the tag moves: (id, pom, (groupId, artifactId), old, new)
    let mut maven_moved: Vec<(String, PathBuf, (String, String), String, String)> = Vec::new();
    for (id, dir, v, version) in &tagged {
        let version = version.clone();
        let pom_path = root.join(dir).join(crate::java::POM);
        let gradle_path = crate::java::gradle_build_file(&root.join(dir));
        if let Some(src) = edits.load(&pom_path) {
            let Some(pom) = crate::java::parse_pom(&src) else { continue };
            let coords = (pom.group_id.clone().unwrap_or_default(), pom.artifact_id.clone().unwrap_or_default());
            if pom.artifact_id.is_some() {
                maven_names.insert(coords.clone(), v.clone());
            }
            match pom.version.filter(|o| !o.value.contains("${")) {
                Some(own) if own.value != version => maven_moved.push((id.to_string(), pom_path.clone(), coords, own.value.clone(), version.clone())),
                Some(_) => {}
                None => maven_inherited.push(id.to_string()),
            }
        } else if let Some(build) = gradle_path.as_ref().and_then(|p| edits.load(p)).filter(|_| !((crate::core_envs::normalize(dir) == ".") && gradle_root_with_modules(root))) {
            // (not the root of a build including modules: the root gradle.properties' version is its modules', below -
            // a single-project build's root is its one project)
            let props_path = root.join(dir).join("gradle.properties");
            if let Some(own) = crate::java::gradle_version(&build) {
                if own.value != version {
                    edits.set(gradle_path.as_ref().unwrap(), format!("{}{version}{}", &build[..own.span.0], &build[own.span.1..]));
                }
            } else if let Some(props) = edits.load(&props_path).filter(|p| properties_version(p).is_some()) {
                if let Some(edited) = with_properties_version(&props, &version) {
                    edits.set(&props_path, edited);
                }
            } else if fs::read_to_string(root.join("gradle.properties")).ok().as_deref().and_then(properties_version).is_some() {
                gradle_shared.push((id.to_string(), dir.clone(), version.clone()));
            } else if crate::java::gradle_build_file(root).and_then(|p| fs::read_to_string(p).ok()).is_some_and(|b| crate::java::gradle_version(&b).is_some() || crate::java::gradle_shared_version(&b).is_some()) {
                gradle_root_build.push(id.to_string());
            }
        }
    }
    // the root gradle.properties' version (`version=`, `VERSION_NAME=`), shared by the modules with none of their own:
    // moved when the tag moves every one of them to the same version (a lockstep build), else left as it was
    if !gradle_shared.is_empty() {
        let props_path = root.join("gradle.properties");
        let sharing: Vec<&String> = dirs_all
            .iter()
            .filter(|d| {
                let dir = root.join(d);
                if dir.join(crate::java::POM).is_file() {
                    return false;
                }
                let own_build = crate::java::gradle_build_file(&dir).and_then(|p| fs::read_to_string(p).ok()).is_some_and(|b| crate::java::gradle_version(&b).is_some());
                let own_props = fs::read_to_string(dir.join("gradle.properties")).ok().as_deref().and_then(properties_version).is_some();
                crate::core_envs::normalize(d) != "." && crate::java::gradle_build_file(&dir).is_some() && !own_build && !own_props
            })
            .collect();
        let first = gradle_shared[0].2.clone();
        let lockstep = gradle_shared.iter().all(|(_, _, v)| *v == first) && sharing.iter().all(|d| gradle_shared.iter().any(|(_, t, _)| crate::core_envs::normalize(t) == crate::core_envs::normalize(d)));
        if let (true, Some(props)) = (lockstep, edits.load(&props_path)) {
            if let Some(edited) = with_properties_version(&props, &first) {
                edits.set(&props_path, edited);
            }
            gradle_shared.clear();
        }
    }
    let gradle_shared: Vec<String> = gradle_shared.into_iter().map(|(id, _, _)| id).collect();
    // each pom whose version moves, and the poms naming it as their <parent> at its old version (Maven resolves a
    // parent by its version) - and theirs in turn when they take that version from it (an aggregator between the root
    // and its modules): moved together when every module taking its version from it, at any depth, moves to that same
    // version (a lockstep build - jackson's parent pom and its modules), else none of it moved
    let tagged_dir_version: HashMap<String, String> = tagged.iter().map(|(_, d, _, v)| (crate::core_envs::normalize(d), v.clone())).collect();
    let poms = reactor_poms(root, dirs_all, edits);
    let mut parent_held: Vec<String> = Vec::new();
    // (modules no component tracks that take their version from a moved pom: their version moves too - said)
    let mut untracked_moved: Vec<String> = Vec::new();
    for (id, pom_path, coords, old, new) in &maven_moved {
        // (pom, whether it takes its version from its parent, its folder): the parent's children, then an inheriting
        // child's own, ...
        let mut members: Vec<(String, String)> = vec![coords.clone()];
        let mut children: Vec<(PathBuf, bool, String)> = Vec::new();
        let mut i = 0;
        while i < members.len() {
            let (g, a) = members[i].clone();
            i += 1;
            for (p, d, c) in &poms {
                if p == pom_path || children.iter().any(|(x, _, _)| x == p) {
                    continue;
                }
                let parent_group = c.parent_group_id.clone().unwrap_or_default();
                if parent_group == g && c.parent_artifact_id.as_deref() == Some(a.as_str()) && c.parent_version.as_deref() == Some(old.as_str()) {
                    let inherits = c.version.is_none();
                    children.push((p.clone(), inherits, d.clone()));
                    if inherits {
                        if let Some(ca) = &c.artifact_id {
                            members.push((c.group_id.clone().unwrap_or_default(), ca.clone()));
                        }
                    }
                }
            }
        }
        // (a component taking its version from it, not tagged to the same one: it would change version untagged - an
        // aggregator that isn't a component moves with it, as its pom does)
        let behind: Vec<String> = children.iter().filter(|(_, inherits, d)| *inherits && component_dirs.contains(d) && tagged_dir_version.get(d) != Some(new)).map(|(_, _, d)| d.clone()).collect();
        if !behind.is_empty() {
            parent_held.push(format!("{id} (not tagged to {new}: {})", behind.join(", ")));
            continue;
        }
        if let Some(src) = edits.load(pom_path) {
            if let Some(own) = crate::java::parse_pom(&src).and_then(|p| p.version) {
                edits.set(pom_path, format!("{}{new}{}", &src[..own.span.0], &src[own.span.1..]));
            }
        }
        for (p, _, d) in &children {
            let Some(src) = edits.load(p) else { continue };
            if let Some(span) = crate::java::parse_pom(&src).and_then(|c| c.parent_version_span) {
                edits.set(p, format!("{}{new}{}", &src[..span.span.0], &src[span.span.1..]));
            }
            if children.iter().any(|(x, inherits, _)| x == p && *inherits) && !component_dirs.contains(d) {
                let shown = if d.is_empty() { ".".to_string() } else { d.clone() };
                let line = format!("{shown} ({new})");
                if !untracked_moved.contains(&line) {
                    untracked_moved.push(line);
                }
            }
            // (a module taking its version from it moved with it)
            maven_inherited.retain(|i| tagged.iter().find(|(t, ..)| t.to_string() == *i).is_none_or(|(_, td, _, _)| crate::core_envs::normalize(td) != *d));
        }
    }
    if !untracked_moved.is_empty() {
        notes.push(format!("also moved: {} - modules no component tracks, taking their version from a pom the tag moved", untracked_moved.join(", ")));
    }
    if !parent_held.is_empty() {
        notes.push(format!("pom.xml version not changed: {} - the modules taking their version from it move with it (tag them together)", parent_held.join("; ")));
    }
    if !maven_inherited.is_empty() {
        notes.push(format!("pom.xml version not changed: {} take their parent's (give a module a <version> of its own to version it apart)", maven_inherited.join(", ")));
    }
    if !gradle_root_build.is_empty() {
        notes.push(format!("Gradle version not changed: {} take the root build file's (set version in each module's build file to version them apart)", gradle_root_build.join(", ")));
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
            // a literal <version> on a workspace module the tag moved (Maven pins exact versions), by its groupId and
            // artifactId (another group's artifact of the same name isn't it)
            let mut changes: Vec<((usize, usize), String)> = crate::java::pom_dependency_versions(&src)
                .into_iter()
                .filter_map(|(g, a, ver)| {
                    let v = maven_names.get(&(g, a))?;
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

/// The poms of the Maven build: the components' (`dirs_all`) and every module the poms list in turn from the root's
/// (an aggregator that isn't a component too): (path, folder, the pom as edited so far).
fn reactor_poms(root: &Path, dirs_all: &[String], edits: &mut Edits) -> Vec<(PathBuf, String, crate::java::Pom)> {
    let mut dirs: Vec<String> = dirs_all.iter().map(|d| crate::core_envs::normalize(d)).collect();
    let mut i = 0;
    let mut out: Vec<(PathBuf, String, crate::java::Pom)> = Vec::new();
    if !dirs.contains(&".".to_string()) {
        dirs.push(".".into());
    }
    while i < dirs.len() && i < 4096 {
        let d = dirs[i].clone();
        i += 1;
        let p = root.join(&d).join(crate::java::POM);
        let Some(pom) = edits.load(&p).and_then(|s| crate::java::parse_pom(&s)) else { continue };
        for m in &pom.modules {
            let md = crate::core_envs::normalize(&format!("{d}/{m}"));
            if !md.starts_with("..") && !dirs.contains(&md) {
                dirs.push(md);
            }
        }
        if !out.iter().any(|(x, _, _)| *x == p) {
            out.push((p, d, pom));
        }
    }
    out
}

/// Whether the workspace root is a Gradle build including modules (its settings include projects): its root is not a
/// project of its own versions are written to.
fn gradle_root_with_modules(root: &Path) -> bool {
    ["settings.gradle.kts", "settings.gradle"].iter().filter_map(|f| fs::read_to_string(root.join(f)).ok()).any(|s| !crate::java::gradle_includes(&s).is_empty())
}

/// The version entries of a gradle.properties - `version=1.2.0`, `VERSION_NAME=1.2.0` (what the common Gradle
/// publishing plugin reads, and builds set their version from) - each with its value's span.
fn properties_versions(src: &str) -> Vec<(&'static str, String, (usize, usize))> {
    let mut out = Vec::new();
    let mut off = 0;
    for line in src.split_inclusive('\n') {
        let at = off;
        off += line.len();
        let Some((k, v)) = line.split_once('=') else { continue };
        if line.trim_start().starts_with('#') || line.trim_start().starts_with('!') {
            continue;
        }
        let key = match k.trim() {
            "version" => "version",
            "VERSION_NAME" => "VERSION_NAME",
            _ => continue,
        };
        let value = v.trim();
        let start = at + k.len() + 1 + (v.len() - v.trim_start().len());
        out.push((key, value.to_string(), (start, start + value.len())));
    }
    out
}

/// The version a gradle.properties gives: its `version`, else its `VERSION_NAME`; with its span.
fn properties_version(src: &str) -> Option<(String, (usize, usize))> {
    let all = properties_versions(src);
    all.iter().find(|(k, _, _)| *k == "version").or_else(|| all.first()).map(|(_, v, span)| (v.clone(), *span))
}

/// A gradle.properties with every version entry ([`properties_versions`]) set to `version`; None when none changes.
fn with_properties_version(src: &str, version: &str) -> Option<String> {
    let mut out = src.to_string();
    let mut changed = false;
    for (_, old, (s, e)) in properties_versions(src).into_iter().rev() {
        if old != version {
            out.replace_range(s..e, version);
            changed = true;
        }
    }
    changed.then_some(out)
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
    toml_lines(src).into_iter().filter(|(t, _, _)| t == "project" || t == "tool.poetry").find_map(|(_, off, line)| string_value(line, "version").map(|(v, (s, e))| (v.to_string(), (off + s, off + e))))
}

/// `src` with the requirements on workspace projects that their new versions leave, moved to them: PEP 508 ones
/// (`"acme-money==1.2.0"`, `"acme-money~=1.2"` in `[project]` dependencies, optional dependencies and dependency
/// groups) and Poetry's (`acme-money = "^1.2"`). Lower bounds (`>=`) still hold - a tag only goes up.
fn python_dep_reqs(src: &str, projects: &HashMap<String, Semver>) -> String {
    let mut edits: Vec<((usize, usize), String)> = Vec::new();
    for (table, off, line) in toml_lines(src) {
        let pep508 = table == "project" || table == "project.optional-dependencies" || table == "dependency-groups";
        let poetry = table.starts_with("tool.poetry") && table.ends_with("dependencies");
        if pep508 {
            // every quoted string on the line that's a requirement
            let mut i = 0;
            while let Some(q) = line[i..].find(['"', '\'']).map(|q| q + i) {
                let quote = line.as_bytes()[q] as char;
                let Some(len) = line[q + 1..].find(quote) else { break };
                let body = &line[q + 1..q + 1 + len];
                if let Some(((s, e), new)) = pep508_edit(body, projects) {
                    edits.push(((off + q + 1 + s, off + q + 1 + e), new));
                }
                i = q + len + 2;
            }
        } else if poetry {
            let Some((key, _)) = line.split_once('=') else { continue };
            let key = key.trim().trim_matches(['"', '\'']);
            let Some(v) = projects.get(&normalize_python_name(key)) else { continue };
            if let Some((req, (s, e))) = string_value(line, key).or_else(|| string_value(line, &format!("\"{key}\""))) {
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
    let name_end = spec.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))).unwrap_or(spec.len());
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
    let op = if trimmed.starts_with("==") && !trimmed.starts_with("===") { "==" } else if trimmed.starts_with("~=") { "~=" } else { return None };
    let after_op = &trimmed[2..];
    let ver = after_op.trim();
    if ver.is_empty() || ver.contains([',', '*', ' ']) {
        return None;
    }
    let ver_start = rest_at + 2 + (after_op.len() - after_op.trim_start().len());
    let parts: Vec<u64> = ver.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let all = [v.major, v.minor, v.patch];
    let new = match op {
        "==" => {
            let same = parts.iter().enumerate().all(|(i, p)| all.get(i) == Some(p)) && (parts.len() >= 3 || all[parts.len()..].iter().all(|x| *x == 0));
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
            let lower = Semver { major: parts[0], minor: parts[1], patch: *parts.get(2).unwrap_or(&0), pre: vec![] };
            let prefix_ok = parts[..parts.len() - 1].iter().enumerate().all(|(i, p)| all[i] == *p);
            if *v >= lower && prefix_ok {
                return None;
            }
            all[..parts.len()].iter().map(|x| x.to_string()).collect::<Vec<_>>().join(".")
        }
    };
    Some(((ver_start, ver_start + ver.len()), new))
}

/// The range to write for `range` on a package now at `v`: None when it still matches, or isn't a version range
/// (`workspace:`, `file:`, a tag, `*`). The operator stays (`^1.4.2` → `^2.0.0`, `1.4.2` → `2.0.0`).
fn npm_range_for(range: &str, v: &Semver) -> Option<String> {
    let r = range.trim();
    let not_semver = r.is_empty() || r == "*" || r == "latest" || r.contains(':') || r.contains("||") || r.contains(' ') || r.contains('x') || r.contains('X');
    if not_semver {
        return None;
    }
    if Range::parse(r)?.satisfies(v) {
        return None;
    }
    let op: String = r.chars().take_while(|c| matches!(c, '^' | '~' | '=' | '>' | '<')).collect();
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
            table = t.trim_start_matches('[').split(']').next().unwrap_or("").trim().replace(['"', '\'', ' '], "");
        } else if t.starts_with("[[") {
            table = format!("[[{}", t.trim_start_matches('[').split(']').next().unwrap_or(""));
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
    let q = after_eq.chars().next().filter(|c| *c == '"' || *c == '\'')?;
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
        if t.starts_with("version.workspace") || (t.starts_with("version") && t.contains("workspace") && t.contains('{')) {
            return Some(CargoVersion::Inherited);
        }
        if let Some((v, (s, e))) = string_value(line, "version") {
            return Some(CargoVersion::Own(v.to_string(), (off + s, off + e)));
        }
    }
    None
}

fn cargo_workspace_version(src: &str) -> Option<(String, (usize, usize))> {
    toml_lines(src).into_iter().filter(|(t, _, _)| t == "workspace.package").find_map(|(_, off, line)| string_value(line, "version").map(|(v, (s, e))| (v.to_string(), (off + s, off + e))))
}

fn cargo_package_name(src: &str) -> Option<String> {
    toml_lines(src).into_iter().filter(|(t, _, _)| t == "package").find_map(|(_, _, line)| string_value(line, "name").map(|(v, _)| v.to_string()))
}

fn is_dep_table(t: &str) -> bool {
    let last = t.rsplit('.').next().unwrap_or(t);
    let base = t.strip_prefix("workspace.").unwrap_or(t);
    let base = if base.starts_with("target.") { base.rsplit_once('.').map_or(base, |(_, l)| l) } else { base };
    matches!(last, "dependencies" | "dev-dependencies" | "build-dependencies") && matches!(base, "dependencies" | "dev-dependencies" | "build-dependencies")
}

/// `src` with the version requirements on workspace crates (path dependencies, inline `{ path, version }` or a
/// `[dependencies.<name>]` table) that the new versions leave, moved to them
fn cargo_dep_reqs(src: &str, crates: &HashMap<String, Semver>) -> String {
    let mut edits: Vec<((usize, usize), String)> = Vec::new();
    let lines = toml_lines(src);
    for (table, off, line) in &lines {
        // inline: `foo = { path = "../foo", version = "1.4" }` (or `package = "foo"` renaming it)
        if is_dep_table(table) && line.contains('{') && line.contains("path") {
            let Some((key, rest)) = line.split_once('=') else { continue };
            let key = key.trim().trim_matches('"');
            let name = inline_value(rest, "package").map(|(v, _)| v.to_string()).unwrap_or_else(|| key.to_string());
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
                    lines.iter().filter(|(t, _, _)| t == table).find_map(|(_, _, l)| string_value(l, "package").and_then(|(p, _)| crates.get(p)))
                }) else {
                    continue;
                };
                let has_path = lines.iter().any(|(t, _, l)| t == table && l.trim_start().starts_with("path"));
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
    let parts: Vec<u64> = rest.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let lower = Semver { major: parts[0], minor: *parts.get(1).unwrap_or(&0), patch: *parts.get(2).unwrap_or(&0), pre: vec![] };
    let ok = *v >= lower
        && match op.as_str() {
            // `=1.2` is 1.2.*, `=1` 1.*
            "=" => v.major == parts[0] && parts.get(1).is_none_or(|m| v.minor == *m) && parts.get(2).is_none_or(|p| v.patch == *p),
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
    Some(format!("{op}{}", all[..parts.len()].iter().map(|n| n.to_string()).collect::<Vec<_>>().join(".")))
}

#[cfg(test)]
mod tests {
    fn maven_case(files: &[(&str, &str)]) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-maven-write-{}", uuid::Uuid::new_v4().simple()));
        for (p, s) in files {
            let f = d.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        }
        d
    }

    #[test]
    fn a_java_roots_version_is_its_builds_beside_a_package_json_without_one() {
        let pom = "<project><groupId>g</groupId><artifactId>p</artifactId><version>2.19.0</version><packaging>pom</packaging><modules><module>m</module></modules></project>";
        let d = maven_case(&[("pom.xml", pom), ("package.json", "{\"name\": \"ws\"}"), ("m/pom.xml", "<project><artifactId>m</artifactId></project>"), ("m/package.json", "{\"name\": \"m\"}")]);
        assert_eq!(super::read(&d, ".").as_deref(), Some("2.19.0"));
        // (a pom beside a versionless package.json below the root: not the build's root - the package.json's, none)
        std::fs::write(d.join("m/pom.xml"), "<project><artifactId>m</artifactId><version>3.0.0</version></project>").unwrap();
        assert_eq!(super::read(&d, "m"), None);
        // a package.json with a version: the package's
        std::fs::write(d.join("package.json"), "{\"name\": \"ws\", \"version\": \"1.0.0\"}").unwrap();
        assert_eq!(super::read(&d, ".").as_deref(), Some("1.0.0"));
        std::fs::remove_dir_all(&d).ok();
        // a JS root without a version and no Java build: none
        let d = maven_case(&[("package.json", "{\"name\": \"ws\"}")]);
        assert_eq!(super::read(&d, "."), None);
        std::fs::remove_dir_all(&d).ok();
        // a Gradle root: its build's version
        let d = maven_case(&[("settings.gradle.kts", "include(\":a\")\n"), ("gradle.properties", "VERSION_NAME=1.16.0\n"), ("package.json", "{}")]);
        assert_eq!(super::read(&d, ".").as_deref(), Some("1.16.0"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn maven_lockstep_moves_an_aggregator_between_the_root_and_its_modules() {
        let d = maven_case(&[
            ("pom.xml", "<project><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version><packaging>pom</packaging><modules><module>mid</module></modules></project>"),
            ("mid/pom.xml", "<project><parent><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version></parent><artifactId>mid</artifactId><packaging>pom</packaging><modules><module>leaf</module></modules></project>"),
            ("mid/leaf/pom.xml", "<project><parent><groupId>g</groupId><artifactId>mid</artifactId><version>1.0.0</version></parent><artifactId>leaf</artifactId></project>"),
        ]);
        // (the aggregator `mid` is no component: a `packaging=pom` pom isn't a module)
        let bm = BitMap::parse(r#"{"s/root":{"name":"root","scope":"s","version":"1.0.0","rootDir":"."},"s/leaf":{"name":"leaf","scope":"s","version":"1.0.0","rootDir":"mid/leaf"}}"#).unwrap();
        let ids: Vec<(ComponentId, String)> = bm.entries.iter().map(|e| (e.id(), "2.0.0".to_string())).collect();
        let w = write(&d, &bm, &ids).unwrap();
        let file = |p: &str| w.files.iter().find(|(f, _)| f.ends_with(p)).map(|(_, c)| c.clone()).unwrap_or_else(|| panic!("{p} not written: {:?} {:?}", w.files, w.notes));
        assert!(file("mid/leaf/pom.xml").contains("<artifactId>mid</artifactId><version>2.0.0</version></parent>"));
        assert!(file("mid/pom.xml").contains("<artifactId>root</artifactId><version>2.0.0</version></parent>"));
        assert!(w.files.iter().any(|(f, c)| f == &d.join("pom.xml") && c.contains("<artifactId>root</artifactId><version>2.0.0</version>")));
        assert!(!w.notes.iter().any(|n| n.contains("not changed")), "{:?}", w.notes);
        // (the aggregator no component tracks moved too: said)
        assert!(w.notes.iter().any(|n| n.starts_with("also moved: mid (2.0.0)")), "{:?}", w.notes);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_maven_pin_on_another_groups_artifact_of_the_same_name_stays() {
        let d = maven_case(&[
            ("pom.xml", "<project><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version><packaging>pom</packaging><modules><module>core</module><module>app</module></modules></project>"),
            ("core/pom.xml", "<project><parent><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version></parent><artifactId>core</artifactId><version>1.0.0</version></project>"),
            ("app/pom.xml", "<project><parent><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version></parent><artifactId>app</artifactId><version>1.0.0</version><dependencies><dependency><groupId>com.other</groupId><artifactId>core</artifactId><version>9.9.9</version></dependency><dependency><groupId>g</groupId><artifactId>core</artifactId><version>1.0.0</version></dependency></dependencies></project>"),
        ]);
        let bm = BitMap::parse(r#"{"s/core":{"name":"core","scope":"s","version":"1.0.0","rootDir":"core"},"s/app":{"name":"app","scope":"s","version":"1.0.0","rootDir":"app"}}"#).unwrap();
        let core = bm.entries.iter().find(|e| e.root_dir() == "core").unwrap().id();
        let w = write(&d, &bm, &[(core, "1.0.1".into())]).unwrap();
        let app = w.files.iter().find(|(f, _)| f.ends_with("app/pom.xml")).map(|(_, c)| c.clone()).unwrap();
        assert!(app.contains("<groupId>com.other</groupId><artifactId>core</artifactId><version>9.9.9</version>") && app.contains("<groupId>g</groupId><artifactId>core</artifactId><version>1.0.1</version>"), "{app}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_gradle_properties_version_is_written_wherever_it_is() {
        let src = "group=x\nversion=1.0.0\nVERSION_NAME=1.0.0\n";
        assert_eq!(super::properties_version(src).map(|(v, _)| v).as_deref(), Some("1.0.0"));
        assert_eq!(super::with_properties_version(src, "1.1.0").as_deref(), Some("group=x\nversion=1.1.0\nVERSION_NAME=1.1.0\n"));
        assert_eq!(super::with_properties_version("VERSION_NAME=2.0.0\n", "2.0.0"), None);
    }

    use super::*;

    fn sv(s: &str) -> Semver {
        Semver::parse(s).unwrap()
    }

    #[test]
    fn npm_ranges_move_only_when_left() {
        assert_eq!(npm_range_for("^1.4.2", &sv("1.5.0")), None);
        assert_eq!(npm_range_for("^1.4.2", &sv("2.0.0")).as_deref(), Some("^2.0.0"));
        assert_eq!(npm_range_for("~1.4.2", &sv("1.5.0")).as_deref(), Some("~1.5.0"));
        assert_eq!(npm_range_for("1.4.2", &sv("1.4.3")).as_deref(), Some("1.4.3"));
        assert_eq!(npm_range_for("^0.3.1", &sv("0.4.0")).as_deref(), Some("^0.4.0"));
        for r in ["workspace:*", "workspace:^1.0.0", "file:../a", "*", "latest", "1.x", "^1 || ^2", "npm:other@1"] {
            assert_eq!(npm_range_for(r, &sv("9.0.0")), None, "{r}");
        }
    }

    #[test]
    fn python_requirements_follow_exact_and_compatible_releases() {
        let projects: HashMap<String, Semver> = [("acme-money".to_string(), sv("2.0.0"))].into();
        let src = "[project]\nname = \"pay\"\nversion = \"1.0.0\"\ndependencies = [\n  \"Acme_Money[fx]==1.2.0 ; python_version >= '3.9'\",\n  \"requests>=2\",\n  'acme-money~=1.2',\n]\n\n[project.optional-dependencies]\ndev = [\"acme-money>=1.0\"]\n\n[tool.poetry.dependencies]\nacme-money = \"^1.2\"\n";
        let out = python_dep_reqs(src, &projects);
        assert!(out.contains("\"Acme_Money[fx]==2.0.0 ; python_version >= '3.9'\""), "{out}");
        assert!(out.contains("'acme-money~=2.0'"), "{out}");
        assert!(out.contains("\"acme-money>=1.0\""), "{out}");
        assert!(out.contains("acme-money = \"^2.0\""), "{out}");
        assert!(out.contains("\"requests>=2\"") && out.contains("version = \"1.0.0\""), "{out}");
        // still matching: unchanged
        let projects: HashMap<String, Semver> = [("acme-money".to_string(), sv("1.2.0"))].into();
        assert_eq!(python_dep_reqs("[project]\ndependencies = [\"acme-money==1.2\", \"acme-money~=1.1\"]\n", &projects), "[project]\ndependencies = [\"acme-money==1.2\", \"acme-money~=1.1\"]\n");
    }

    #[test]
    fn a_pep440_version_and_its_semver_are_the_same_version() {
        // (a dynamic `__version__ = "1.0rc1"` isn't rewritten as `1.0.0-rc.1` by a tag that keeps it)
        assert!(same_python_version("1.0rc1", "1.0.0-rc.1"));
        assert!(same_python_version("9.0.0.dev", "9.0.0-dev"));
        assert!(same_python_version("1.2.0", "1.2.0"));
        assert!(!same_python_version("1.0rc1", "1.0.0"));
        assert!(!same_python_version("1!0+dev", "0.0.0"));
    }

    #[test]
    fn a_pyproject_version_is_its_projects() {
        let src = "[tool.ruff]\nversion = \"9\"\n[project]\nname = \"x\"\nversion = \"0.3.1\" # release\n";
        let (v, (s, e)) = pyproject_version(src).unwrap();
        assert_eq!((v.as_str(), &src[s..e]), ("0.3.1", "0.3.1"));
        assert_eq!(pyproject_version("[project]\nname = \"x\"\ndynamic = [\"version\"]\n"), None);
    }

    #[test]
    fn cargo_reqs_follow_caret_tilde_and_exact() {
        assert_eq!(cargo_req_for("1.4", &sv("1.5.0")), None);
        assert_eq!(cargo_req_for("1.4", &sv("2.0.0")).as_deref(), Some("2.0"));
        assert_eq!(cargo_req_for("1.4.2", &sv("2.0.0")).as_deref(), Some("2.0.0"));
        assert_eq!(cargo_req_for("0.3", &sv("0.3.9")), None);
        assert_eq!(cargo_req_for("0.3", &sv("0.4.0")).as_deref(), Some("0.4"));
        assert_eq!(cargo_req_for("~1.4", &sv("1.5.0")).as_deref(), Some("~1.5"));
        assert_eq!(cargo_req_for("=1.4.2", &sv("1.4.3")).as_deref(), Some("=1.4.3"));
        assert_eq!(cargo_req_for(">=1, <3", &sv("9.0.0")), None);
    }

    #[test]
    fn cargo_versions_read_and_edit_in_place() {
        let tricky = "[dependencies]\nvu = { path = \"../version-utils\", version = \"1.0\" }\n";
        let vu: HashMap<String, Semver> = [("vu".to_string(), sv("2.0.0"))].into_iter().collect();
        assert_eq!(cargo_dep_reqs(tricky, &vu), "[dependencies]\nvu = { path = \"../version-utils\", version = \"2.0\" }\n");
        let src = "[package]\nname = \"foo\" # the crate\nversion = \"1.4.2\"   # keep me\nedition = \"2021\"\n\n[dependencies]\nbar = { path = \"../bar\", version = \"0.3\" }\nbaz = { version = \"1\", path = \"../baz\", features = [\"x\"] }\nserde = \"1\"\n\n[dependencies.qux]\npath = \"../qux\"\nversion = \"2.1\"\n";
        let Some(CargoVersion::Own(v, (s, e))) = cargo_package_version(src) else { panic!() };
        assert_eq!(v, "1.4.2");
        assert_eq!(&src[s..e], "1.4.2");
        assert_eq!(cargo_package_name(src).as_deref(), Some("foo"));
        let crates: HashMap<String, Semver> = [("bar", "0.4.0"), ("baz", "1.9.0"), ("qux", "3.0.0"), ("serde", "9.0.0")].iter().map(|(n, v)| (n.to_string(), sv(v))).collect();
        let out = cargo_dep_reqs(src, &crates);
        assert!(out.contains("bar = { path = \"../bar\", version = \"0.4\" }"), "{out}");
        assert!(out.contains("baz = { version = \"1\", path = \"../baz\", features = [\"x\"] }"), "{out}");
        assert!(out.contains("serde = \"1\""), "a registry dependency isn't the workspace's crate: {out}");
        assert!(out.contains("[dependencies.qux]\npath = \"../qux\"\nversion = \"3.0\""), "{out}");
        assert!(out.contains("version = \"1.4.2\"   # keep me"), "{out}");
    }

    #[test]
    fn cargo_inherited_versions() {
        assert!(matches!(cargo_package_version("[package]\nname = \"a\"\nversion.workspace = true\n"), Some(CargoVersion::Inherited)));
        assert!(matches!(cargo_package_version("[package]\nname = \"a\"\nversion = { workspace = true }\n"), Some(CargoVersion::Inherited)));
        let root = "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nversion = \"0.2.0\"\n";
        assert_eq!(cargo_workspace_version(root).map(|(v, _)| v).as_deref(), Some("0.2.0"));
        let lock = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.2.0\"\n\n[[package]]\nname = \"a\"\nversion = \"0.2.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"b\"\nversion = \"1.0.0\"\ndependencies = [\n \"a 0.2.0\",\n \"a 0.2.0 (registry+https://github.com/rust-lang/crates.io-index)\",\n]\n";
        let got = cargo_lock_versions(lock, &[("a".into(), "0.3.0".into())]);
        assert!(got.contains("name = \"a\"\nversion = \"0.3.0\"\n\n") && got.contains("version = \"0.2.0\"\nsource") && got.contains("\"a 0.3.0\",") && got.contains("\"a 0.2.0 (registry"), "{got}");
        let ws_deps = "[workspace.dependencies]\na = { path = \"a\", version = \"0.2.0\" }\n";
        let crates: HashMap<String, Semver> = [("a".to_string(), sv("0.3.0"))].into_iter().collect();
        assert_eq!(cargo_dep_reqs(ws_deps, &crates), "[workspace.dependencies]\na = { path = \"a\", version = \"0.3.0\" }\n");
    }
}
