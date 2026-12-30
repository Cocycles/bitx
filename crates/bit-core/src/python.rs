//! Python projects as components: until a Python env exists, their install and build are Python's own. A project is
//! a directory whose `pyproject.toml` declares one (`[project]`, or Poetry's `[tool.poetry]`); a uv workspace
//! (`[tool.uv.workspace] members`) declares several. Install puts every project, editable, into the workspace's
//! `.venv` (`uv sync` in a uv workspace, else `uv pip` or pip); compile byte-compiles their sources (syntax errors
//! fail it); an isolated build is a wheel. Bit's own settings for a project go in `[tool.bit]` (`name`, `scope`,
//! `kind`), as a crate's go in `[package.metadata.bit]`.

use std::path::{Path, PathBuf};
use crate::program::BIT;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

use crate::toolchain::Installed;

pub const PYPROJECT: &str = "pyproject.toml";
/// the workspace's virtual environment, as uv and Poetry create it
pub const VENV: &str = ".venv";
/// what the last install put into the venv (skips the next one when nothing changed)
const INSTALL_STAMP: &str = ".bitx-install";

/// Directories Python and its tools generate (never a project's files): bytecode, venvs, tool caches, the
/// metadata an editable install writes.
pub fn generated_dir(name: &str) -> bool {
    matches!(name, "__pycache__" | ".venv" | "venv" | ".tox" | ".nox" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache" | ".pytype" | ".hypothesis" | ".eggs")
        || name.ends_with(".egg-info")
        || name.ends_with(".dist-info")
}

/// A file (relative to its project) Python or its build generated: bytecode, and the build output at the project's
/// root (`build/`, `dist/`).
pub fn generated_file(rel: &str) -> bool {
    rel.ends_with(".pyc") || rel.ends_with(".pyo") || rel.starts_with("build/") || rel.starts_with("dist/") || rel.split('/').any(generated_dir)
}

pub fn read_pyproject(dir: &Path) -> Option<toml::Value> {
    toml::from_str(&std::fs::read_to_string(dir.join(PYPROJECT)).ok()?).ok()
}

/// The project's table: PEP 621's `[project]`, else Poetry's `[tool.poetry]`.
fn project_table(v: &toml::Value) -> Option<&toml::Value> {
    v.get("project").or_else(|| v.get("tool")?.get("poetry")).filter(|p| p.get("name").and_then(|n| n.as_str()).is_some_and(|n| !n.is_empty()))
}

/// `dir` holds a Python project (a pyproject.toml that declares one: a uv workspace's virtual root, or a file of
/// tool settings only, isn't).
pub fn is_project(dir: &Path) -> bool {
    read_pyproject(dir).as_ref().and_then(project_table).is_some()
}

/// The project's name (its distribution name, as published).
pub fn project_name(v: &toml::Value) -> Option<String> {
    project_table(v)?.get("name")?.as_str().map(String::from)
}

/// What the project says about itself (`description`, `keywords` of `[project]` / `[tool.poetry]`): its doc props.
pub fn project_about(v: &toml::Value) -> crate::core_envs::About {
    let Some(t) = project_table(v) else { return Default::default() };
    crate::core_envs::About::new(t.get("description").and_then(|d| d.as_str()), crate::core_envs::toml_strings(t.get("keywords")))
}

/// The version the project declares (`[project] version`, `[tool.poetry] version`); None when it's dynamic (set by
/// its build backend from git or a file) or missing.
pub fn project_version(v: &toml::Value) -> Option<String> {
    project_table(v)?.get("version")?.as_str().filter(|s| !s.is_empty()).map(String::from)
}

/// Where a project's version lives when `[project]` doesn't write it (`dynamic = ["version"]`).
#[derive(Debug, Clone, PartialEq)]
pub enum VersionSource {
    /// a file the build backend reads: `__version__ = "1.2.0"` in a module (`assign`), else the whole file (`VERSION`)
    File { path: PathBuf, assign: bool },
    /// computed from git tags at build time (hatch-vcs, setuptools-scm, uv-dynamic-versioning, pdm's scm,
    /// poetry-dynamic-versioning): the tool's name
    Git(&'static str),
}

/// The dynamic version's source of the project at `dir` (`v`: its pyproject.toml), as its build backend reads it:
/// hatch's `[tool.hatch.version]`, pdm's `[tool.pdm.version]`, setuptools' `[tool.setuptools.dynamic] version`,
/// setuptools-scm, flit's module `__version__`, poetry-dynamic-versioning. None when the version is static (or unknown).
pub fn version_source(dir: &Path, v: &toml::Value) -> Option<VersionSource> {
    let tool = |path: &[&str]| -> Option<&toml::Value> {
        let mut cur = v.get("tool")?;
        for k in path {
            cur = cur.get(*k)?;
        }
        Some(cur)
    };
    let dynamic = v.get("project").and_then(|p| p.get("dynamic")).and_then(|d| d.as_array()).is_some_and(|d| d.iter().any(|x| x.as_str() == Some("version")));
    if let Some(pd) = tool(&["poetry-dynamic-versioning"]).filter(|t| t.get("enable").and_then(|e| e.as_bool()) == Some(true)) {
        let _ = pd;
        return Some(VersionSource::Git("poetry-dynamic-versioning"));
    }
    if !dynamic {
        return None;
    }
    let file = |rel: &str, assign: bool| Some(VersionSource::File { path: dir.join(rel), assign });
    // hatch
    if let Some(h) = tool(&["hatch", "version"]) {
        if let Some(path) = h.get("path").and_then(|p| p.as_str()) {
            return file(path, true);
        }
        match h.get("source").and_then(|s| s.as_str()) {
            Some("vcs") => return Some(VersionSource::Git("hatch-vcs")),
            Some("uv-dynamic-versioning") => return Some(VersionSource::Git("uv-dynamic-versioning")),
            Some("versioningit") => return Some(VersionSource::Git("versioningit")),
            _ => {}
        }
    }
    // pdm
    if let Some(p) = tool(&["pdm", "version"]) {
        match p.get("source").and_then(|s| s.as_str()) {
            Some("file") => {
                if let Some(path) = p.get("path").and_then(|p| p.as_str()) {
                    return file(path, true);
                }
            }
            Some("scm") => return Some(VersionSource::Git("pdm-scm")),
            _ => {}
        }
    }
    // setuptools: `version = { attr = "pkg.__version__" }` or `{ file = "VERSION" }`
    if let Some(sv) = tool(&["setuptools", "dynamic", "version"]) {
        if let Some(attr) = sv.get("attr").and_then(|a| a.as_str()) {
            let module = attr.rsplit_once('.').map(|(m, _)| m).unwrap_or(attr).replace('.', "/");
            let candidates = [format!("src/{module}/__init__.py"), format!("src/{module}.py"), format!("{module}/__init__.py"), format!("{module}.py")];
            if let Some(c) = candidates.iter().find(|c| dir.join(c).is_file()) {
                return file(c, true);
            }
        }
        let f = sv.get("file").and_then(|f| f.as_str().map(String::from).or_else(|| f.as_array()?.first()?.as_str().map(String::from)));
        if let Some(f) = f {
            return file(&f, false);
        }
    }
    // setuptools-scm (its table, or the build's requirement)
    let requires: Vec<String> = v.get("build-system").and_then(|b| b.get("requires")).and_then(|r| r.as_array()).into_iter().flatten().filter_map(|r| r.as_str().map(|s| normalize_name(s.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == '.')).next().unwrap_or("")))).collect();
    if tool(&["setuptools_scm"]).is_some() || requires.iter().any(|r| r == "setuptools-scm") {
        return Some(VersionSource::Git("setuptools-scm"));
    }
    // flit: the module's `__version__`
    let backend = v.get("build-system").and_then(|b| b.get("build-backend")).and_then(|b| b.as_str()).unwrap_or_default();
    if backend.starts_with("flit_core") {
        let module = tool(&["flit", "module", "name"]).and_then(|n| n.as_str()).map(String::from).or_else(|| project_name(v).map(|n| normalize_name(&n).replace('-', "_")))?;
        let candidates = [format!("src/{module}/__init__.py"), format!("{module}/__init__.py"), format!("src/{module}.py"), format!("{module}.py")];
        if let Some(c) = candidates.iter().find(|c| dir.join(c).is_file()) {
            return file(c, true);
        }
    }
    None
}

/// The byte span of the version in a module's `__version__ = "1.2.0"` (or `VERSION = …`, `__version__: str = …`,
/// a leading `v` left out).
pub fn assigned_version_span(src: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let t = line.trim_start();
        let indent = line.len() - t.len();
        for name in ["__version__", "VERSION", "version"] {
            let Some(rest) = t.strip_prefix(name) else { continue };
            let rest_trim = rest.trim_start();
            let rest_trim = match rest_trim.strip_prefix(':') {
                Some(r) => r.trim_start().strip_prefix("str").unwrap_or(r).trim_start(),
                None => rest_trim,
            };
            let Some(after_eq) = rest_trim.strip_prefix('=') else { continue };
            let value = after_eq.trim_start();
            let Some(q) = value.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
            let body = &value[1..];
            let Some(end) = body.find(q) else { continue };
            let start_in_line = indent + (t.len() - value.len()) + 1;
            let mut start = offset + start_in_line;
            let mut len = end;
            if body.starts_with('v') {
                start += 1;
                len -= 1;
            }
            return Some((start, start + len));
        }
        offset += line.len();
    }
    None
}

/// The version a dynamic source holds now: a file's, else the newest version tag reachable from HEAD (`v1.2.0`,
/// `pkg-1.2.0` → `1.2.0`; tags that aren't versions skipped).
pub fn read_version_source(dir: &Path, source: &VersionSource) -> Option<String> {
    match source {
        VersionSource::File { path, assign: true } => {
            let src = std::fs::read_to_string(path).ok()?;
            assigned_version_span(&src).map(|(a, b)| src[a..b].to_string())
        }
        VersionSource::File { path, assign: false } => std::fs::read_to_string(path).ok().map(|s| s.trim().trim_start_matches('v').to_string()).filter(|s| !s.is_empty()),
        VersionSource::Git(_) => {
            // the newest tag reachable from HEAD that is a version (`clai2-bleeding` isn't one; `v2.75.0` is)
            let out = Command::new("git").args(["tag", "--merged", "HEAD", "--sort=-v:refname"]).current_dir(dir).output().ok().filter(|o| o.status.success())?;
            String::from_utf8_lossy(&out.stdout).lines().find_map(|tag| {
                let at = tag.find(|c: char| c.is_ascii_digit())?;
                let v = &tag[at..];
                crate::semver::Semver::parse(v).is_some().then(|| v.to_string())
            })
        }
    }
}

/// The environment a build backend computing the version from git takes it from instead (a build from a version,
/// with no git history): each tool's own override, all set to `version`.
pub fn git_version_overrides(version: &str) -> Vec<(&'static str, String)> {
    ["SETUPTOOLS_SCM_PRETEND_VERSION", "UV_DYNAMIC_VERSIONING_BYPASS", "POETRY_DYNAMIC_VERSIONING_BYPASS", "PDM_BUILD_SCM_VERSION"].into_iter().map(|k| (k, version.to_string())).collect()
}

/// The projects of a repository with no workspace: every `pyproject.toml` git tracks or would (untracked, not ignored:
/// a project just created) with a project table (git's list; none where there's no git), relative to `root` - none
/// under tests, fixtures, templates or generated folders.
pub fn independent_projects(root: &Path) -> Vec<String> {
    let skip = |rel: &str| {
        rel.split('/').any(|seg| matches!(seg, "tests" | "test" | "testing" | "fixtures" | "testdata" | "test_data" | "templates" | "template" | "node_modules" | "site-packages") || seg.starts_with('.') || seg.contains("{{") || generated_dir(seg))
    };
    let files: Vec<String> = match Command::new("git").args(["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*pyproject.toml", "pyproject.toml"]).current_dir(root).output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).split('\0').filter(|f| !f.is_empty()).map(String::from).collect(),
        // no git: none. The projects of a repository are git's list; outside one (a command run in /tmp or a home
        // folder) a walk for pyproject.toml files read the whole tree, minutes before anything ran
        _ => return Vec::new(),
    };
    let mut dirs: Vec<String> = files
        .iter()
        .filter_map(|f| f.strip_suffix(PYPROJECT).map(|d| d.trim_end_matches('/').to_string()))
        // (a folder with a package.json is a JS project's: its pyproject.toml is tooling - tox, a docs build)
        .filter(|d| !d.is_empty() && !skip(d) && is_project(&root.join(d)) && !root.join(d).join("package.json").is_file())
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

/// The directory whose `uv.lock` resolves the project at `dir`: the nearest one up to `root` that has a uv.lock, else
/// `root` (a uv workspace's single lock).
pub fn lock_root(root: &Path, dir: &Path) -> PathBuf {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.join("uv.lock").is_file() {
            return d.to_path_buf();
        }
        if d == root {
            break;
        }
        cur = d.parent().filter(|p| p.starts_with(root));
    }
    root.to_path_buf()
}

/// The `.gitignore` rules of the folders above a project (up to `root`) that apply anywhere below them - a name or a
/// glob without a `/` before its end (`tags`, `*.pyc`, `build/`): what its build backend sees in the repository and
/// doesn't when the project is built on its own. None without any.
pub fn inherited_ignores(root: &Path, dir: &Path) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = dir.parent();
    while let Some(d) = cur.filter(|d| d.starts_with(root)) {
        for line in std::fs::read_to_string(d.join(".gitignore")).unwrap_or_default().lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') || l.trim_end_matches('/').contains('/') {
                continue;
            }
            if !out.iter().any(|x| x == l) {
                out.push(l.to_string());
            }
        }
        if d == root {
            break;
        }
        cur = d.parent();
    }
    (!out.is_empty()).then(|| out.join("\n") + "\n")
}

/// `src` (a pyproject.toml) with its requirements on `pins`' projects (normalized name → version) at exactly those
/// versions - `acme-money` and `acme-money>=1.0 ; python_version >= '3.10'` become `acme-money==1.2.1` (extras and
/// markers kept) - in `[project] dependencies` and its optional dependencies. None when none changes.
pub fn pinned_pyproject(src: &str, pins: &std::collections::HashMap<String, String>) -> Option<String> {
    if pins.is_empty() {
        return None;
    }
    let v: toml::Value = toml::from_str(src).ok()?;
    let project = v.get("project")?;
    let mut reqs: Vec<String> = project.get("dependencies").and_then(|d| d.as_array()).into_iter().flatten().filter_map(|r| r.as_str().map(String::from)).collect();
    for (_, list) in project.get("optional-dependencies").and_then(|o| o.as_table()).into_iter().flatten() {
        reqs.extend(list.as_array().into_iter().flatten().filter_map(|r| r.as_str().map(String::from)));
    }
    let mut out = src.to_string();
    let mut changed = false;
    for req in reqs {
        let (body, marker) = match req.split_once(';') {
            Some((b, m)) => (b.trim(), Some(m.trim())),
            None => (req.trim(), None),
        };
        let name_end = body.find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == '.')).unwrap_or(body.len());
        let name = &body[..name_end];
        let Some(version) = pins.get(&normalize_name(name)) else { continue };
        let rest = &body[name_end..];
        let extras = rest.trim_start().strip_prefix('[').and_then(|r| r.split_once(']')).map(|(e, _)| format!("[{e}]")).unwrap_or_default();
        let pinned = format!("{name}{extras}=={version}{}", marker.map(|m| format!(" ; {m}")).unwrap_or_default());
        if pinned == req {
            continue;
        }
        for q in ['"', '\''] {
            let from = format!("{q}{req}{q}");
            if out.contains(&from) {
                out = out.replace(&from, &format!("{q}{pinned}{q}"));
                changed = true;
            }
        }
    }
    changed.then_some(out)
}

/// PEP 503: `Acme_Money.core` → `acme-money-core`
pub fn normalize_name(n: &str) -> String {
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

/// The distributions a project requires, normalized: its `[project]` dependencies, optional dependencies and
/// dependency groups (PEP 508 requirements), and Poetry's dependency tables.
pub fn requirement_names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = requirements(dir).into_iter().map(|(n, _)| n).collect();
    out.dedup();
    out
}

/// The project's requirements by normalized name, sorted, and whether optional - only for development (a dependency
/// group, Poetry's dev dependencies and groups other than `main`) or an extra.
pub fn requirements(dir: &Path) -> Vec<(String, bool)> {
    let Some(v) = read_pyproject(dir) else { return Vec::new() };
    let pep508 = |r: &str| normalize_name(r.trim().split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))).next().unwrap_or(""));
    let strings = |a: Option<&toml::Value>| -> Vec<String> { a.and_then(|a| a.as_array()).into_iter().flatten().filter_map(|r| r.as_str()).map(pep508).collect() };
    let project = v.get("project");
    let mut out: Vec<(String, bool)> = strings(project.and_then(|p| p.get("dependencies"))).into_iter().map(|n| (n, false)).collect();
    // (an extra installs only when asked for: `pydantic-ai-slim[evals]` on a project that depends back on it is
    // pip's allowed cycle)
    for list in project.and_then(|p| p.get("optional-dependencies")).and_then(|o| o.as_table()).into_iter().flat_map(|t| t.values()) {
        out.extend(strings(Some(list)).into_iter().map(|n| (n, true)));
    }
    for list in v.get("dependency-groups").and_then(|g| g.as_table()).into_iter().flat_map(|t| t.values()) {
        out.extend(strings(Some(list)).into_iter().map(|n| (n, true)));
    }
    let poetry = v.get("tool").and_then(|t| t.get("poetry"));
    let mut poetry_tables: Vec<(&toml::Value, bool)> = ["dependencies", "dev-dependencies"].iter().filter_map(|k| poetry?.get(*k).map(|t| (t, *k != "dependencies"))).collect();
    poetry_tables.extend(poetry.and_then(|p| p.get("group")).and_then(|g| g.as_table()).into_iter().flatten().filter_map(|(name, g)| g.get("dependencies").map(|d| (d, name != "main"))));
    out.extend(poetry_tables.iter().filter_map(|(t, dev)| t.as_table().map(|t| (t, *dev))).flat_map(|(t, dev)| t.keys().filter(|k| *k != "python").map(move |k| (normalize_name(k), dev))));
    out.retain(|(n, _)| !n.is_empty());
    // a name both a runtime and a dev requirement is a runtime one
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    out.dedup_by(|b, a| a.0 == b.0);
    out
}

/// `[tool.bit]`: Bit's settings for the project (`name`, `scope`, `kind`).
pub fn bit_settings(v: &toml::Value) -> Option<&toml::Value> {
    v.get("tool")?.get("bit")
}

/// The name a distribution is imported by: `my-pkg.core` → `my_pkg_core` (PEP 503 normalized, as `_`).
pub fn import_name(dist: &str) -> String {
    dist.to_ascii_lowercase().chars().map(|c| if c == '-' || c == '.' { '_' } else { c }).collect()
}

/// The project's entry file: its import package's `__init__.py` (src layout, then flat), its single module, else
/// the first package or module it has, a script last.
pub fn main_file(dir: &Path, v: &toml::Value) -> String {
    let imp = project_name(v).map(|n| import_name(&n));
    let is_file = |rel: &str| dir.join(rel).is_file();
    let (roots, packages) = source_layout(v);
    // the packages its build backend names (hatch's `packages`, Poetry's), then its import name under each source
    // root (maturin's `python-source`, setuptools' `package-dir`, `src/`, the project's own directory)
    let mut cands: Vec<String> = packages.iter().flat_map(|p| [format!("{p}/__init__.py"), format!("{p}/__main__.py")]).collect();
    if let Some(imp) = &imp {
        for r in &roots {
            let pre = if r.is_empty() { String::new() } else { format!("{r}/") };
            cands.extend([format!("{pre}{imp}/__init__.py"), format!("{pre}{imp}.py"), format!("{pre}{imp}/__main__.py")]);
        }
    }
    if let Some(c) = cands.into_iter().find(|c| is_file(c)) {
        return c;
    }
    const SKIP: &[&str] = &["tests", "test", "docs", "examples", "scripts", "build", "dist", "venv", "node_modules"];
    let sorted = |d: &Path| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| !n.starts_with('.')).collect();
        names.sort();
        names
    };
    // a namespace package (no __init__.py) named for it, or one its backend names: its first module
    let named: Vec<String> = packages.iter().cloned().chain(imp.iter().flat_map(|i| roots.iter().map(move |r| if r.is_empty() { i.clone() } else { format!("{r}/{i}") }))).collect();
    for p in named {
        if let Some(m) = sorted(&dir.join(&p)).into_iter().find(|n| n.ends_with(".py")) {
            return format!("{p}/{m}");
        }
    }
    // the first package (a directory with an __init__.py), under the source roots
    for base in &roots {
        let d = if base.is_empty() { dir.to_path_buf() } else { dir.join(base) };
        for n in sorted(&d) {
            if SKIP.contains(&n.as_str()) {
                continue;
            }
            let rel = if base.is_empty() { format!("{n}/__init__.py") } else { format!("{base}/{n}/__init__.py") };
            if is_file(&rel) {
                return rel;
            }
        }
    }
    for cand in ["main.py", "app.py", "__main__.py", "src/main.py", "src/app.py"] {
        if is_file(cand) {
            return cand.to_string();
        }
    }
    for base in &roots {
        let d = if base.is_empty() { dir.to_path_buf() } else { dir.join(base) };
        let module = sorted(&d).into_iter().find(|n| n.ends_with(".py") && n != "setup.py" && n != "conftest.py" && !n.starts_with("test_"));
        if let Some(m) = module {
            return if base.is_empty() { m } else { format!("{base}/{m}") };
        }
    }
    // no Python code of its own (a uv workspace's virtual root): its manifest
    PYPROJECT.to_string()
}

/// What uv.lock says the workspace project `name` (normalized) requires, by normalized name, and whether optional
/// (its extras and dev dependency groups): a project whose dependencies are dynamic (a build hook computes them)
/// declares them nowhere else. Parsed once per lock and change.
pub fn lock_requirements(root: &Path, name: &str) -> Vec<(String, bool)> {
    type Reqs = std::collections::HashMap<String, Vec<(String, bool)>>;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, (Option<std::time::SystemTime>, std::sync::Arc<Reqs>)>>> = std::sync::OnceLock::new();
    let file = root.join("uv.lock");
    let mtime = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
    if mtime.is_none() {
        return Vec::new();
    }
    let reqs = {
        let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
        match cache.get(root).filter(|(t, _)| *t == mtime) {
            Some((_, r)) => r.clone(),
            None => {
                let mut r: Reqs = Default::default();
                let lock: Option<toml::Value> = std::fs::read_to_string(&file).ok().and_then(|s| toml::from_str(&s).ok());
                for p in lock.as_ref().and_then(|l| l.get("package")?.as_array()).into_iter().flatten() {
                    let Some(n) = p.get("name").and_then(|x| x.as_str()) else { continue };
                    let names = |list: &toml::Value| -> Vec<String> { list.as_array().into_iter().flatten().filter_map(|d| d.get("name")?.as_str().map(normalize_name)).collect() };
                    let mut out: Vec<(String, bool)> = p.get("dependencies").map(names).unwrap_or_default().into_iter().map(|d| (d, false)).collect();
                    for (_, list) in p.get("optional-dependencies").and_then(|o| o.as_table()).into_iter().flatten() {
                        out.extend(names(list).into_iter().map(|d| (d, true)));
                    }
                    for (_, list) in p.get("dev-dependencies").and_then(|o| o.as_table()).into_iter().flatten() {
                        out.extend(names(list).into_iter().map(|d| (d, true)));
                    }
                    r.insert(normalize_name(n), out);
                }
                let r = std::sync::Arc::new(r);
                cache.insert(root.to_path_buf(), (mtime, r.clone()));
                r
            }
        }
    };
    reqs.get(name).cloned().unwrap_or_default()
}

/// Where a project keeps its code, from its build backend's settings: (source roots, most specific first - maturin's
/// `python-source`, setuptools' `package-dir` root and `packages.find.where`, Poetry's `from`, then `src` and the
/// project's own directory ""; the package directories hatch's wheel `packages` and Poetry's `packages` name).
pub fn source_layout(v: &toml::Value) -> (Vec<String>, Vec<String>) {
    let tool = v.get("tool");
    let get = |path: &[&str]| path.iter().try_fold(tool?, |t, k| t.get(*k));
    let strs = |x: Option<&toml::Value>| -> Vec<String> { x.and_then(|a| a.as_array()).into_iter().flatten().filter_map(|s| s.as_str()).map(|s| s.trim_matches('/').to_string()).collect() };
    let mut roots: Vec<String> = Vec::new();
    roots.extend(get(&["maturin", "python-source"]).and_then(|s| s.as_str()).map(|s| s.trim_matches('/').to_string()));
    roots.extend(get(&["setuptools", "package-dir"]).and_then(|t| t.get("")).and_then(|s| s.as_str()).map(|s| s.trim_matches('/').to_string()));
    roots.extend(strs(get(&["setuptools", "packages", "find", "where"])));
    let mut packages = strs(get(&["hatch", "build", "targets", "wheel", "packages"]));
    for p in get(&["poetry", "packages"]).and_then(|a| a.as_array()).into_iter().flatten() {
        let Some(include) = p.get("include").and_then(|i| i.as_str()).filter(|i| !i.contains('*')) else { continue };
        match p.get("from").and_then(|f| f.as_str()) {
            Some(from) => packages.push(format!("{}/{include}", from.trim_matches('/'))),
            None => packages.push(include.to_string()),
        }
    }
    roots.extend(["src".to_string(), String::new()]);
    roots.retain(|r| r != ".");
    let mut seen = std::collections::HashSet::new();
    roots.retain(|r| seen.insert(r.clone()));
    (roots, packages)
}

/// The top-level modules a project provides for import: its packages (directories with an `__init__.py`) and
/// modules, under `src/` (src layout) else at its root - not its tests, docs or scripts.
pub fn top_level_modules(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = source_paths(dir).iter().filter_map(|p| p.rsplit('/').next()).map(|n| n.strip_suffix(".py").unwrap_or(n).to_string()).collect();
    out.sort();
    out.dedup();
    out
}

/// Where a project's top-level modules are (`top_level_modules`), relative to it: `src/acme`, `acme`, `cli.py`.
pub fn source_paths(dir: &Path) -> Vec<String> {
    const SKIP: &[&str] = &["tests", "test", "docs", "examples", "scripts", "build", "dist", "venv", ".venv", "node_modules"];
    let v = read_pyproject(dir);
    let (roots, packages) = v.as_ref().map(source_layout).unwrap_or_else(|| (vec!["src".into(), String::new()], Vec::new()));
    let imp = v.as_ref().and_then(project_name).map(|n| import_name(&n));
    // the packages its backend names; else the first source root that exists (a declared one, `src/`, its directory)
    let mut out: Vec<String> = packages.clone();
    let base_rel = roots.iter().find(|r| if r.is_empty() { dir.is_dir() } else { dir.join(r).is_dir() }).cloned().unwrap_or_default();
    let base = if base_rel.is_empty() { dir.to_path_buf() } else { dir.join(&base_rel) };
    let rel = |name: &str| if base_rel.is_empty() { name.to_string() } else { format!("{base_rel}/{name}") };
    for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name.starts_with('_') || SKIP.contains(&name.as_str()) {
            continue;
        }
        let p = e.path();
        // (a namespace package - no __init__.py - when it's the project's import name)
        if p.is_dir() && (p.join("__init__.py").is_file() || imp.as_deref() == Some(name.as_str())) {
            out.push(rel(&name));
        } else if name.strip_suffix(".py").is_some_and(|m| !matches!(m, "setup" | "conftest" | "noxfile" | "manage") && !m.starts_with("test_")) {
            out.push(rel(&name));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The top-level modules a Python file imports (`import a.b, c as d` → a, c; `from a.b import x` → a), not its
/// relative imports (`from . import x`).
pub fn imported_modules(src: &str) -> Vec<String> {
    modules_imported(src, false)
}

/// The modules a source requires: its module-level imports only - one indented under `if TYPE_CHECKING:`, in a
/// `try:` (an optional dependency: `except ImportError`) or in a function (loaded when that runs) isn't required.
pub fn required_modules(src: &str) -> Vec<String> {
    modules_imported(src, true)
}

fn modules_imported(src: &str, module_level_only: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |m: &str| {
        let top = m.trim().split('.').next().unwrap_or("").trim();
        if !top.is_empty() && top.chars().all(|c| c.is_alphanumeric() || c == '_') && !out.iter().any(|x| x == top) {
            out.push(top.to_string());
        }
    };
    // (not in a docstring or other triple-quoted string: an example's `from x import y` isn't an import)
    let mut in_string: Option<&str> = None;
    for line in src.lines() {
        let t = line.trim_start();
        let started_in_string = in_string.is_some();
        let mut rest = line;
        loop {
            let next = match in_string {
                Some(q) => rest.find(q).map(|i| (i, q)),
                None => [r#"""""#, "'''"].iter().filter_map(|q| rest.find(q).map(|i| (i, *q))).min_by_key(|(i, _)| *i),
            };
            let Some((i, q)) = next else { break };
            in_string = if in_string.is_some() { None } else { Some(q) };
            rest = &rest[i + 3..];
        }
        if started_in_string {
            continue;
        }
        if module_level_only && t.len() != line.len() {
            continue;
        }
        if let Some(rest) = t.strip_prefix("import ") {
            for part in rest.split('#').next().unwrap_or("").split(',') {
                add(part.split(" as ").next().unwrap_or(""));
            }
        } else if let Some(rest) = t.strip_prefix("from ") {
            let module = rest.split(" import").next().unwrap_or("").trim();
            if !module.starts_with('.') {
                add(module);
            }
        }
    }
    out
}

/// A uv workspace's `members` and `exclude` globs (the root pyproject.toml's `[tool.uv.workspace]`).
pub fn uv_workspace(root: &Path) -> Option<(Vec<String>, Vec<String>)> {
    let v = read_pyproject(root)?;
    let ws = v.get("tool")?.get("uv")?.get("workspace")?;
    let list = |k: &str| ws.get(k).and_then(|l| l.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    Some((list("members"), list("exclude")))
}

/// A uv workspace's virtual root (`[tool.uv] package = false` beside `[tool.uv.workspace]`): no wheel, nothing to
/// install of its own - only its members and groups. A project on its own with `package = false` isn't: it's
/// installed and built as any other.
pub fn is_virtual(dir: &Path) -> bool {
    let Some(v) = read_pyproject(dir) else { return false };
    let uv = v.get("tool").and_then(|t| t.get("uv"));
    uv.and_then(|u| u.get("package")).and_then(|p| p.as_bool()) == Some(false) && uv.and_then(|u| u.get("workspace")).is_some()
}

/// Whether the project resolves a dependency through its uv workspace (`[tool.uv.sources] x = { workspace = true }`):
/// uv refuses to build it outside a uv workspace that has `x` as a member.
pub fn uses_workspace_sources(dir: &Path) -> bool {
    let Some(v) = read_pyproject(dir) else { return false };
    let Some(sources) = v.get("tool").and_then(|t| t.get("uv")).and_then(|u| u.get("sources")).and_then(|s| s.as_table()) else { return false };
    sources.values().any(|s| s.get("workspace").and_then(|w| w.as_bool()) == Some(true))
}

// ---- the toolchain ---------------------------------------------------------------------------------------------

fn uv() -> Option<PathBuf> {
    crate::platform::which("uv")
}

/// The workspace venv's interpreter, when the venv exists.
fn venv_python(root: &Path) -> Option<PathBuf> {
    let p = if cfg!(windows) { root.join(VENV).join("Scripts").join("python.exe") } else { root.join(VENV).join("bin").join("python") };
    p.is_file().then_some(p)
}

/// The machine's Python (to create the venv, or when there's none). On Windows `python` first: a Python install
/// puts python.exe on PATH, and `python3` there is often only the Microsoft Store's stub.
fn system_python() -> Result<PathBuf> {
    let order = if cfg!(windows) { ["python", "python3"] } else { ["python3", "python"] };
    order.iter().find_map(|n| crate::platform::which(n)).ok_or_else(|| anyhow::anyhow!(crate::tools::missing(crate::tools::Tool::Python, "building and testing Python projects")))
}

/// What a venv's interpreter must be for the projects it serves: a `.python-version` pin (a project's folder, else the
/// workspace root - as uv reads it) and every project's `requires-python`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PythonRequest {
    /// `.python-version`'s request (`3.14`), and the file it's from
    pin: Option<(String, String)>,
    /// each project's `requires-python` (`>=3.14,<4.0`), with its project folder
    specs: Vec<(String, String)>,
}

impl PythonRequest {
    /// The request of the projects at `dirs` (workspace-relative) in `root`
    pub fn of(root: &Path, dirs: &[String]) -> PythonRequest {
        let pin_in = |d: &Path| -> Option<String> {
            let text = std::fs::read_to_string(d.join(".python-version")).ok()?;
            text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).map(String::from)
        };
        let pin = dirs.iter().filter(|d| d.as_str() != ".").find_map(|d| pin_in(&root.join(d)).map(|p| (p, format!("{d}/.python-version")))).or_else(|| pin_in(root).map(|p| (p, ".python-version".to_string())));
        let mut specs: Vec<(String, String)> = Vec::new();
        for d in dirs {
            let Some(spec) = read_pyproject(&root.join(d)).and_then(|v| v.get("project")?.get("requires-python")?.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()) else { continue };
            if !specs.iter().any(|(s, _)| *s == spec) {
                specs.push((spec, d.clone()));
            }
        }
        PythonRequest { pin, specs }
    }

    fn is_empty(&self) -> bool {
        self.pin.is_none() && self.specs.is_empty()
    }

    /// The pin as a version (`3.14` of `3.14`, `cpython@3.14`, `cpython-3.14.2`), when it names one
    fn pin_version(&self) -> Option<&str> {
        let (p, _) = self.pin.as_ref()?;
        let v = p.rsplit(['@', '-']).next().unwrap_or(p);
        let v = v.strip_prefix("python").unwrap_or(v);
        (!v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.')).then_some(v)
    }

    /// Whether the interpreter at `version` (`3.14.2`) serves the projects
    pub fn holds(&self, version: &str) -> bool {
        let pinned = self.pin_version().is_none_or(|p| version == p || version.starts_with(&format!("{p}.")));
        pinned && self.specs.iter().all(|(s, _)| version_satisfies(s, version))
    }

    /// `uv venv --python`'s request: the pin (uv's own pick), else the projects' specifiers together
    fn uv_request(&self) -> Option<String> {
        if let Some((p, _)) = &self.pin {
            return Some(p.clone());
        }
        (!self.specs.is_empty()).then(|| self.specs.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>().join(","))
    }

    /// `Python >=3.14,<4.0 (requires-python of backend)`, for errors
    fn describe(&self) -> String {
        let mut parts: Vec<String> = self.specs.iter().map(|(s, d)| format!("{s} (requires-python of {d})")).collect();
        if let Some((p, file)) = &self.pin {
            parts.push(format!("{p} ({file})"));
        }
        format!("Python {}", parts.join(" and "))
    }
}

/// Whether `version` (`3.13.7`) satisfies a PEP 440 specifier set (`>=3.10,<4`, `~=3.11`, `==3.12.*`, `!=3.13.*`)
pub fn version_satisfies(spec: &str, version: &str) -> bool {
    let parse = |x: &str| -> Vec<u64> { x.trim().split('.').map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)).collect() };
    let cmp = |a: &[u64], b: &[u64]| -> std::cmp::Ordering {
        let n = a.len().max(b.len());
        let (mut a, mut b) = (a.to_vec(), b.to_vec());
        a.resize(n, 0);
        b.resize(n, 0);
        a.cmp(&b)
    };
    // `version` in `prefix.*`
    let in_series = |v: &[u64], prefix: &[u64]| -> bool {
        let mut head: Vec<u64> = v.iter().take(prefix.len()).copied().collect();
        head.resize(prefix.len(), 0);
        head == prefix
    };
    let v = parse(version);
    spec.split(',').map(str::trim).filter(|c| !c.is_empty()).all(|clause| {
        const OPS: [&str; 8] = ["===", "~=", "==", "!=", "<=", ">=", "<", ">"];
        let (op, rhs) = match OPS.iter().find(|o| clause.starts_with(**o)) {
            Some(o) => (*o, clause[o.len()..].trim()),
            None => ("==", clause),
        };
        use std::cmp::Ordering::*;
        if let Some(prefix) = rhs.strip_suffix(".*") {
            let p = parse(prefix);
            return match op {
                "==" => in_series(&v, &p),
                "!=" => !in_series(&v, &p),
                _ => false,
            };
        }
        let r = parse(rhs);
        match op {
            "===" => version.trim() == rhs,
            "==" => cmp(&v, &r) == Equal,
            "!=" => cmp(&v, &r) != Equal,
            "<=" => cmp(&v, &r) != Greater,
            ">=" => cmp(&v, &r) != Less,
            "<" => cmp(&v, &r) == Less,
            ">" => cmp(&v, &r) == Greater,
            // (`~=3.11`: `>=3.11, ==3.*`)
            "~=" => r.len() >= 2 && cmp(&v, &r) != Less && in_series(&v, &r[..r.len() - 1]),
            _ => false,
        }
    })
}

/// An interpreter's version (`3.13.7`)
fn interpreter_version(python: &Path) -> Option<String> {
    let out = Command::new(python).arg("--version").stdin(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    let v = text.split_whitespace().nth(1)?.to_string();
    v.starts_with(|c: char| c.is_ascii_digit()).then_some(v)
}

/// The machine's interpreters on PATH (`python3.14`, `python3`, `python`), each once, newest first
fn interpreters() -> Vec<(PathBuf, String)> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut found: Vec<(PathBuf, String)> = Vec::new();
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut names: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
        names.sort();
        for name in names {
            let stem = if cfg!(windows) { name.strip_suffix(".exe").unwrap_or("") } else { name.as_str() };
            let versioned = stem.strip_prefix("python3.").is_some_and(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_digit()));
            if !(versioned || stem == "python3" || stem == "python") {
                continue;
            }
            let path = dir.join(&name);
            let real = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !path.is_file() || seen.contains(&real) {
                continue;
            }
            seen.push(real);
            if let Some(v) = interpreter_version(&path) {
                found.push((path, v));
            }
        }
    }
    let parse = |x: &str| -> Vec<u64> { x.split('.').map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)).collect() };
    found.sort_by(|a, b| parse(&b.1).cmp(&parse(&a.1)));
    found
}

/// The interpreter a venv for `request` is made with: the machine's Python when it serves the projects, else the
/// newest on PATH that does; none: an error naming what the projects require.
fn venv_creator(request: &PythonRequest) -> Result<PathBuf> {
    let default = system_python()?;
    if request.is_empty() || interpreter_version(&default).is_some_and(|v| request.holds(&v)) {
        return Ok(default);
    }
    let all = interpreters();
    if let Some((p, _)) = all.iter().find(|(_, v)| request.holds(v)) {
        return Ok(p.clone());
    }
    let mut versions: Vec<&str> = all.iter().map(|(_, v)| v.as_str()).collect();
    versions.dedup();
    anyhow::bail!(
        "these projects require {}, and no Python on PATH has it (found {}): install one, or install uv to fetch it",
        request.describe(),
        if versions.is_empty() { "none".to_string() } else { versions.join(", ") }
    )
}

/// Whether the workspace venv's interpreter serves `request` (`pyvenv.cfg`'s version; unknown: it does)
fn venv_holds(root: &Path, request: &PythonRequest) -> bool {
    let Ok(cfg) = std::fs::read_to_string(root.join(VENV).join("pyvenv.cfg")) else { return true };
    let version = cfg.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| matches!(k.trim(), "version" | "version_info")).map(|(_, v)| v.trim().to_string());
    version.is_none_or(|v| request.holds(&v))
}

/// Create the workspace venv with an interpreter serving `request`: uv's `--python` (it finds, or fetches, one), else
/// `venv_creator`'s `python -m venv`. `Ok(false)`: the command failed (its output above).
fn create_venv(root: &Path, request: &PythonRequest, uv: Option<&Path>) -> Result<bool> {
    match uv {
        Some(uv) => {
            let mut cmd = Command::new(uv);
            cmd.args(["venv", "--quiet"]);
            if let Some(r) = request.uv_request() {
                cmd.arg("--python").arg(r);
            }
            cmd.arg(VENV);
            run(&mut cmd, root, "uv venv")
        }
        None => run(Command::new(venv_creator(request)?).args(["-m", "venv", VENV]), root, "python -m venv"),
    }
}

/// The interpreter a project's commands run with: the workspace venv's, else the machine's.
pub fn python(root: &Path) -> Result<PathBuf> {
    venv_python(root).map(Ok).unwrap_or_else(system_python)
}

/// Run a command in `cwd`, its output on the terminal (stderr: bitx's stdout stays its own); `Ok(false)` when it
/// failed.
fn run(cmd: &mut Command, cwd: &Path, what: &str) -> Result<bool> {
    let status = cmd.current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::from(std::io::stderr())).stderr(Stdio::inherit()).status().with_context(|| format!("running {what}"))?;
    Ok(status.success())
}

/// What decides the venv's contents: the projects, their manifests, the workspace's root manifest and lock, and
/// which installer (`v2`: the `test` / `tests` groups installed too).
fn install_fingerprint(root: &Path, dirs: &[String], with_uv: bool) -> String {
    let mut dirs = dirs.to_vec();
    dirs.sort();
    let mut buf = format!("v2 uv={with_uv}\n");
    for f in [PYPROJECT, "uv.lock", ".python-version"].iter().map(|f| root.join(f)).chain(dirs.iter().flat_map(|d| [root.join(d).join(PYPROJECT), root.join(d).join(".python-version")])) {
        buf.push_str(&f.to_string_lossy());
        buf.push('\n');
        buf.push_str(&std::fs::read_to_string(&f).unwrap_or_default());
    }
    crate::hash::sha1_hex(buf.as_bytes())
}

/// What a project develops and tests with: its `dev` / `test` / `tests` dependency groups (`uv sync` installs `dev`;
/// many projects keep pytest in a `tests` group) and extras (optional dependencies) - (extras, groups).
fn dev_dependencies(dir: &Path) -> (Vec<&'static str>, Vec<&'static str>) {
    let Some(v) = read_pyproject(dir) else { return (Vec::new(), Vec::new()) };
    let named = |t: Option<&toml::Value>| -> Vec<&'static str> {
        let t = t.and_then(|t| t.as_table());
        ["dev", "test", "tests"].into_iter().filter(|e| t.is_some_and(|t| t.contains_key(*e))).collect()
    };
    (named(v.get("project").and_then(|p| p.get("optional-dependencies"))), named(v.get("dependency-groups")))
}

/// `uv sync`'s arguments for a uv workspace: every member, and the `test` / `tests` dependency groups and `dev` /
/// `test` / `tests` extras the projects (or the root) define - `uv sync` installs only the `dev` group by itself, and
/// refuses a group or extra no project defines.
fn uv_sync_args(root: &Path, dirs: &[String]) -> Vec<String> {
    let mut groups: Vec<&'static str> = Vec::new();
    let mut extras: Vec<&'static str> = Vec::new();
    for d in std::iter::once(".").chain(dirs.iter().map(String::as_str)) {
        let (e, g) = dev_dependencies(&root.join(d));
        groups.extend(g.into_iter().filter(|g| *g != "dev"));
        extras.extend(e);
    }
    let mut args = vec!["sync".to_string(), "--all-packages".to_string()];
    for (flag, names) in [("--group", groups), ("--extra", extras)] {
        let mut names = names;
        names.sort();
        names.dedup();
        for n in names {
            args.push(flag.to_string());
            args.push(n.to_string());
        }
    }
    args
}

/// pip installs dependency groups (`--group`) from 25.1
fn pip_has_groups(python: &Path) -> bool {
    let Ok(out) = Command::new(python).args(["-m", "pip", "--version"]).output() else { return false };
    let v = String::from_utf8_lossy(&out.stdout);
    let mut parts = v.split_whitespace().nth(1).unwrap_or("").split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    (major, minor) >= (25, 1)
}

/// Install the projects at `dirs` (workspace-relative) and their dependencies into the workspace's `.venv`, each
/// editable (an edit is live, no reinstall), with what it develops with (its `dev` group, `dev`/`test` extras):
/// `uv sync --all-packages` in a uv workspace (its uv.lock), else `uv pip install -e …`, else pip. `force`
/// installs even when nothing changed.
pub fn install(root: &Path, dirs: &[String], force: bool) -> Result<Installed> {
    let uv = uv();
    let stamp = root.join(VENV).join(INSTALL_STAMP);
    let fingerprint = install_fingerprint(root, dirs, uv.is_some());
    let request = PythonRequest::of(root, dirs);
    // (a venv on an interpreter the projects don't take - made before they asked for another: made again)
    if venv_python(root).is_some() && !venv_holds(root, &request) {
        let _ = std::fs::remove_dir_all(root.join(VENV));
    }
    if !force && venv_python(root).is_some() && std::fs::read_to_string(&stamp).is_ok_and(|s| s.trim() == fingerprint) {
        return Ok(Installed::UpToDate);
    }
    let editables = |cmd: &mut Command, groups: bool| {
        for d in dirs {
            let path = if d == "." { ".".to_string() } else { format!("./{d}") };
            let (extras, dev_groups) = dev_dependencies(&root.join(d));
            // (a virtual project: its groups, nothing of its own to install)
            if !is_virtual(&root.join(d)) {
                cmd.arg("-e").arg(if extras.is_empty() { path.clone() } else { format!("{path}[{}]", extras.join(",")) });
            }
            for g in dev_groups.iter().filter(|_| groups) {
                cmd.arg("--group").arg(format!("{path}/{PYPROJECT}:{g}"));
            }
        }
    };
    let ok = match &uv {
        Some(uv) if uv_workspace(root).is_some() => run(Command::new(uv).args(uv_sync_args(root, dirs)), root, "uv sync")?,
        Some(uv) => {
            let created = venv_python(root).is_some() || create_venv(root, &request, Some(uv))?;
            let mut cmd = Command::new(uv);
            cmd.args(["pip", "install", "--quiet", "--python"]).arg(python(root)?);
            editables(&mut cmd, true);
            created && run(&mut cmd, root, "uv pip install")?
        }
        // (a uv workspace's members resolve each other through `[tool.uv.sources]`, which pip can't read)
        None if uv_workspace(root).is_some() => anyhow::bail!(crate::tools::missing(crate::tools::Tool::Uv, "installing this uv workspace's projects")),
        None => {
            let created = venv_python(root).is_some() || create_venv(root, &request, None)?;
            if !created {
                false
            } else {
                let python = python(root)?;
                let mut cmd = Command::new(&python);
                cmd.args(["-m", "pip", "install", "--quiet", "--disable-pip-version-check"]);
                editables(&mut cmd, pip_has_groups(&python));
                run(&mut cmd, root, "pip install")?
            }
        }
    };
    if !ok {
        return Ok(Installed::Failed);
    }
    let _ = std::fs::write(&stamp, &fingerprint);
    Ok(Installed::Done)
}

/// A uv.lock git source (`https://github.com/o/r.git?rev=main#<commit>`, `?tag=v1`, `?branch=x`,
/// `?subdirectory=pkg`) as pip's requirement URL: `git+https://github.com/o/r.git@<commit>#subdirectory=pkg` - the
/// locked commit, never the moving ref.
pub fn pip_git_url(url: &str) -> String {
    let (rest, commit) = match url.split_once('#') {
        Some((r, c)) => (r, Some(c)),
        None => (url, None),
    };
    let (base, query) = match rest.split_once('?') {
        Some((b, q)) => (b, q),
        None => (rest, ""),
    };
    let param = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}=")));
    let reference = commit.or_else(|| param("rev")).or_else(|| param("tag")).or_else(|| param("branch"));
    let base = base.strip_prefix("git+").unwrap_or(base);
    let mut out = format!("git+{base}");
    if let Some(r) = reference {
        out.push('@');
        out.push_str(r);
    }
    if let Some(sub) = param("subdirectory") {
        out.push_str(&format!("#subdirectory={sub}"));
    }
    out
}

/// PEP 508 environment markers' values for an interpreter (`sys_platform`, `python_full_version`, …), read from it.
pub fn marker_environment(python: &Path) -> Option<std::collections::HashMap<String, String>> {
    let script = "import os,sys,platform,json\nv=sys.implementation.version\niv='{}.{}.{}'.format(v.major,v.minor,v.micro)\nprint(json.dumps({'os_name':os.name,'sys_platform':sys.platform,'platform_machine':platform.machine(),'platform_python_implementation':platform.python_implementation(),'platform_release':platform.release(),'platform_system':platform.system(),'platform_version':platform.version(),'python_version':'.'.join(platform.python_version_tuple()[:2]),'python_full_version':platform.python_version(),'implementation_name':sys.implementation.name,'implementation_version':iv}))";
    let out = Command::new(python).args(["-c", script]).output().ok().filter(|o| o.status.success())?;
    serde_json::from_slice(&out.stdout).ok()
}

/// Whether a PEP 508 marker (`python_full_version >= '3.12' and sys_platform == 'linux'`) holds in `env`, `extras`
/// being the extras requested of the package whose dependency it guards (`extra == 'cli'`). A marker it can't read
/// holds (installing too much beats leaving out a dependency).
pub fn marker_holds(marker: &str, env: &std::collections::HashMap<String, String>, extras: &[String]) -> bool {
    let tokens = marker_tokens(marker);
    let mut at = 0;
    match marker_or(&tokens, &mut at, env, extras) {
        Some(v) if at == tokens.len() => v,
        _ => true,
    }
}

#[derive(Debug, Clone, PartialEq)]
enum MarkerToken {
    Word(String),
    Str(String),
    Op(String),
    Open,
    Close,
}

fn marker_tokens(s: &str) -> Vec<MarkerToken> {
    let mut out = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '(' {
            out.push(MarkerToken::Open);
            i += 1;
        } else if c == ')' {
            out.push(MarkerToken::Close);
            i += 1;
        } else if c == '\'' || c == '"' {
            let end = chars[i + 1..].iter().position(|x| *x == c).map(|p| i + 1 + p).unwrap_or(chars.len());
            out.push(MarkerToken::Str(chars[i + 1..end.min(chars.len())].iter().collect()));
            i = end + 1;
        } else if "<>=!~".contains(c) {
            let mut op = String::new();
            while i < chars.len() && "<>=!~".contains(chars[i]) {
                op.push(chars[i]);
                i += 1;
            }
            out.push(MarkerToken::Op(op));
        } else {
            let mut w = String::new();
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '.') {
                w.push(chars[i]);
                i += 1;
            }
            if w.is_empty() {
                i += 1;
                continue;
            }
            out.push(MarkerToken::Word(w));
        }
    }
    out
}

type MarkerEnv = std::collections::HashMap<String, String>;

fn marker_or(t: &[MarkerToken], at: &mut usize, env: &MarkerEnv, extras: &[String]) -> Option<bool> {
    let mut v = marker_and(t, at, env, extras)?;
    while matches!(t.get(*at), Some(MarkerToken::Word(w)) if w == "or") {
        *at += 1;
        let r = marker_and(t, at, env, extras)?;
        v = v || r;
    }
    Some(v)
}

fn marker_and(t: &[MarkerToken], at: &mut usize, env: &MarkerEnv, extras: &[String]) -> Option<bool> {
    let mut v = marker_atom(t, at, env, extras)?;
    while matches!(t.get(*at), Some(MarkerToken::Word(w)) if w == "and") {
        *at += 1;
        let r = marker_atom(t, at, env, extras)?;
        v = v && r;
    }
    Some(v)
}

fn marker_atom(t: &[MarkerToken], at: &mut usize, env: &MarkerEnv, extras: &[String]) -> Option<bool> {
    if t.get(*at) == Some(&MarkerToken::Open) {
        *at += 1;
        let v = marker_or(t, at, env, extras)?;
        if t.get(*at) != Some(&MarkerToken::Close) {
            return None;
        }
        *at += 1;
        return Some(v);
    }
    // `lhs op rhs`: a variable or a string on either side; `in` / `not in` as words
    let side = |tok: Option<&MarkerToken>| -> Option<(bool, String)> {
        match tok? {
            MarkerToken::Word(w) => Some((true, w.clone())),
            MarkerToken::Str(s) => Some((false, s.clone())),
            _ => None,
        }
    };
    let (lvar, lhs) = side(t.get(*at))?;
    *at += 1;
    let op = match t.get(*at)? {
        MarkerToken::Op(o) => o.clone(),
        MarkerToken::Word(w) if w == "in" => "in".to_string(),
        MarkerToken::Word(w) if w == "not" && matches!(t.get(*at + 1), Some(MarkerToken::Word(x)) if x == "in") => {
            *at += 1;
            "not in".to_string()
        }
        _ => return None,
    };
    *at += 1;
    let (rvar, rhs) = side(t.get(*at))?;
    *at += 1;
    // `extra`: any requested extra satisfies it
    let var_name = if lvar { Some(lhs.as_str()) } else if rvar { Some(rhs.as_str()) } else { None };
    if var_name == Some("extra") {
        let value = if lvar { &rhs } else { &lhs };
        let has = extras.iter().any(|e| normalize_name(e) == normalize_name(value));
        return Some(match op.as_str() {
            "==" | "===" => has,
            "!=" => !has,
            _ => has,
        });
    }
    let resolve = |is_var: bool, v: &str| -> Option<String> { if is_var { env.get(v).cloned() } else { Some(v.to_string()) } };
    let (l, r) = (resolve(lvar, &lhs)?, resolve(rvar, &rhs)?);
    let versioned = var_name.is_some_and(|n| matches!(n, "python_version" | "python_full_version" | "implementation_version" | "platform_release"));
    let cmp = |a: &str, b: &str| -> std::cmp::Ordering {
        if versioned {
            let parse = |x: &str| -> Vec<u64> { x.split('.').map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)).collect() };
            let (mut pa, mut pb) = (parse(a), parse(b));
            let n = pa.len().max(pb.len());
            pa.resize(n, 0);
            pb.resize(n, 0);
            pa.cmp(&pb)
        } else {
            a.cmp(b)
        }
    };
    use std::cmp::Ordering::*;
    Some(match op.as_str() {
        "==" | "===" => {
            if versioned && r.ends_with(".*") {
                let prefix = r.trim_end_matches(".*");
                l == prefix || l.starts_with(&format!("{prefix}."))
            } else {
                cmp(&l, &r) == Equal
            }
        }
        "!=" => {
            if versioned && r.ends_with(".*") {
                let prefix = r.trim_end_matches(".*");
                !(l == prefix || l.starts_with(&format!("{prefix}.")))
            } else {
                cmp(&l, &r) != Equal
            }
        }
        "<" => cmp(&l, &r) == Less,
        "<=" => cmp(&l, &r) != Greater,
        ">" => cmp(&l, &r) == Greater,
        ">=" => cmp(&l, &r) != Less,
        "~=" => {
            // compatible release: >= r and the same prefix minus its last part
            let parts: Vec<&str> = r.split('.').collect();
            let prefix = parts[..parts.len().saturating_sub(1)].join(".");
            cmp(&l, &r) != Less && (prefix.is_empty() || l == prefix || l.starts_with(&format!("{prefix}.")))
        }
        "in" => r.contains(l.as_str()),
        "not in" => !r.contains(l.as_str()),
        _ => return None,
    })
}

/// The packages of `graphs` an install for `env` needs, as uv installs from its lock: from each graph's root (the
/// component - its dependencies, every optional one and every dependency group, for its build and tests), following
/// only edges whose markers hold, a package's optional dependencies only for the extras asked of it.
#[cfg(test)]
fn reachable_packages(graphs: &[serde_json::Value], env: &MarkerEnv) -> std::collections::HashSet<String> {
    reachable(graphs, env, true)
}

/// What a build of `graphs`' roots needs on this machine (`reachable_packages`; `with_dev`: their dependency groups
/// too, for their tests), by the default interpreter's markers. None when the interpreter can't be asked.
pub fn needed_packages(graphs: &[serde_json::Value], with_dev: bool) -> Option<std::collections::HashSet<String>> {
    let env = marker_environment(&system_python().ok()?)?;
    Some(reachable(graphs, &env, with_dev))
}

/// Whether two sets of needed packages pin one package at different versions (projects resolved by different locks:
/// they can't share an environment).
pub fn packages_conflict(a: &std::collections::HashSet<String>, b: &std::collections::HashSet<String>) -> bool {
    let name = |p: &str| p.rsplit_once('@').map(|(n, _)| n.to_string()).unwrap_or_else(|| p.to_string());
    let versions: std::collections::HashMap<String, &String> = a.iter().filter(|p| p.contains('@')).map(|p| (name(p), p)).collect();
    b.iter().filter(|p| p.contains('@')).any(|p| versions.get(&name(p)).is_some_and(|q| *q != p))
}

fn reachable(graphs: &[serde_json::Value], env: &MarkerEnv, with_dev: bool) -> std::collections::HashSet<String> {
    use std::collections::{HashMap, HashSet};
    let mut out: HashSet<String> = HashSet::new();
    for g in graphs {
        let Some(nodes) = g["packages"].as_object() else { continue };
        let Some(root) = g["root"].as_str() else { continue };
        // (package → the extras already walked for it)
        let mut done: HashMap<String, HashSet<String>> = HashMap::new();
        let mut todo: Vec<(String, Vec<String>, bool)> = vec![(root.to_string(), Vec::new(), true)];
        while let Some((id, extras, is_root)) = todo.pop() {
            // (walked already with these extras: nothing new)
            match done.get_mut(&id) {
                Some(walked) if extras.iter().all(|e| walked.contains(e)) => continue,
                Some(walked) => walked.extend(extras.iter().cloned()),
                None => {
                    done.insert(id.clone(), extras.iter().cloned().collect());
                }
            }
            out.insert(id.clone());
            let Some(node) = nodes.get(&id) else { continue };
            for e in node["dependencies"].as_array().into_iter().flatten() {
                let Some(dep) = e["id"].as_str() else { continue };
                let optional = e["optional"].as_bool().unwrap_or(false);
                let dev = e["kind"].as_str() == Some("dev");
                if dev && (!is_root || !with_dev) {
                    continue;
                }
                if !is_root {
                    if optional && !e["extra"].as_str().is_some_and(|x| extras.iter().any(|r| normalize_name(r) == x)) {
                        continue;
                    }
                }
                // (the root's optional dependencies: for its tests - a build of its wheel doesn't need them; airflow's
                // extras name every provider)
                if is_root && optional && !with_dev {
                    continue;
                }
                // (the root: all its extras asked, for markers naming them)
                let asked: Vec<String> = if is_root { node["dependencies"].as_array().into_iter().flatten().filter_map(|d| d["extra"].as_str().map(String::from)).collect() } else { extras.clone() };
                if let Some(m) = e["markers"].as_str() {
                    if !marker_holds(m, env, &asked) {
                        continue;
                    }
                }
                let wanted: Vec<String> = e["extras"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
                todo.push((dep.to_string(), wanted, false));
            }
        }
    }
    out
}

/// What a fresh `.venv` gets from recorded dependency graphs (a version's `dependenciesGraphRef`, bitx's schema):
/// every third-party package they reach on this interpreter (`reachable_packages`: markers evaluated along the way,
/// as uv installs from its lock), pinned with all its hashes (pip's `--require-hashes`) and installed without
/// resolving anything else (`--no-deps`), its markers kept (a package only some edges reach under a marker gets their
/// markers, or-ed), indexes other than PyPI's added; packages from git, a path or a URL apart (no hashes for those);
/// then `local` (the workspace projects of this build and those it depends on: folders, editable) and `wheels` (the
/// wheels of workspace dependencies built before), none resolving. Exactly what the snaps recorded.
/// `versions`: local projects' versions (dir → version), for those whose backend computes it from git.
pub fn install_from_graphs(root: &Path, graphs: &[serde_json::Value], local: &[String], wheels: &[PathBuf], versions: &std::collections::HashMap<String, String>, with_dev: bool) -> Result<Installed> {
    use std::collections::BTreeMap;
    // purl → (name, version, hashes, source); purl → the markers of the edges reaching it (None: one without)
    let mut packages: BTreeMap<String, (String, String, Vec<String>, serde_json::Value)> = BTreeMap::new();
    // purl → its forks' markers (uv's forked resolution: installed only where one holds)
    let mut forks: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut markers: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    for g in graphs {
        for (id, node) in g["packages"].as_object().into_iter().flatten() {
            for e in node["dependencies"].as_array().into_iter().flatten() {
                let Some(dep) = e["id"].as_str() else { continue };
                let entry = markers.entry(dep.to_string()).or_insert_with(|| Some(Vec::new()));
                match (entry.as_mut(), e["markers"].as_str()) {
                    (Some(list), Some(m)) => {
                        if !list.iter().any(|x| x == m) {
                            list.push(m.to_string());
                        }
                    }
                    (Some(_), None) => *entry = None,
                    (None, _) => {}
                }
            }
            // a workspace component (installed from its folder or wheel), or the graph's own root
            if node.get("component").is_some() || !id.contains('@') {
                continue;
            }
            let Some((name, version)) = id.strip_prefix("pkg:pypi/").and_then(|r| r.rsplit_once('@')) else { continue };
            let hashes: Vec<String> = node["hashes"].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(String::from)).collect();
            packages.insert(id.clone(), (name.to_string(), version.to_string(), hashes, node["source"].clone()));
            let f: Vec<String> = node["resolutionMarkers"].as_array().into_iter().flatten().filter_map(|m| m.as_str().map(String::from)).collect();
            if !f.is_empty() {
                forks.insert(id.clone(), f);
            }
        }
    }
    // a fresh venv: nothing from an earlier install
    let venv = root.join(VENV);
    if venv.exists() {
        let _ = std::fs::remove_dir_all(&venv);
    }
    let uv = uv();
    let created = create_venv(root, &PythonRequest::of(root, local), uv.as_deref())?;
    if !created {
        return Ok(Installed::Failed);
    }
    let python = python(root)?;
    // what this interpreter needs: the packages reached through edges whose markers hold here (uv's own walk of its
    // lock); markers can't be read: every package, each with its edges' markers
    let reached: Option<std::collections::HashSet<String>> = marker_environment(&python).map(|env| reachable(graphs, &env, with_dev));
    let mut hashed = String::new();
    let mut unhashed = String::new();
    let mut indexes: Vec<String> = Vec::new();
    for (id, (name, version, hashes, source)) in &packages {
        if reached.as_ref().is_some_and(|r| !r.contains(id)) {
            continue;
        }
        let any_of = |list: &[String]| if list.len() == 1 { list[0].clone() } else { list.iter().map(|m| format!("({m})")).collect::<Vec<_>>().join(" or ") };
        let edges = match markers.get(id) {
            Some(Some(list)) if !list.is_empty() => Some(any_of(list)),
            _ => None,
        };
        let fork = forks.get(id).map(|f| any_of(f));
        let (edges, fork) = if reached.is_some() { (None, None) } else { (edges, fork) };
        let marker = match (edges, fork) {
            (Some(e), Some(f)) => format!(" ; ({e}) and ({f})"),
            (Some(m), None) | (None, Some(m)) => format!(" ; {m}"),
            (None, None) => String::new(),
        };
        match source["type"].as_str() {
            Some("git") => unhashed.push_str(&format!("{name} @ {}{marker}\n", pip_git_url(source["url"].as_str().unwrap_or_default()))),
            Some("path") | Some("url") => unhashed.push_str(&format!("{name} @ {}{marker}\n", source["url"].as_str().unwrap_or_default())),
            Some("registry") => {
                if let Some(u) = source["url"].as_str().filter(|u| !indexes.iter().any(|x| x == u)) {
                    indexes.push(u.to_string());
                }
                hashed.push_str(&requirement_line(name, version, hashes, &marker));
            }
            _ => hashed.push_str(&requirement_line(name, version, hashes, &marker)),
        }
    }
    let pip_env = |args: &[&str], extra: &[std::ffi::OsString], env: &[(&'static str, String)]| -> Result<bool> {
        let mut cmd = match &uv {
            Some(uv) => {
                let mut c = Command::new(uv);
                // (never the projects' `[tool.uv.sources]`: nothing resolves here - every package is the graph's, the
                // workspace components its folders and wheels - and a `{ workspace = true }` source fails outside the
                // uv workspace it names, as a build's layout is: a dependency installed from its wheel is no member)
                c.args(["pip", "install", "--quiet", "--no-sources", "--python"]).arg(&python);
                c
            }
            None => {
                let mut c = Command::new(&python);
                c.args(["-m", "pip", "install", "--quiet", "--disable-pip-version-check"]);
                c
            }
        };
        cmd.args(args).args(extra).envs(env.iter().map(|(k, v)| (*k, v.as_str())));
        run(&mut cmd, root, "pip install")
    };
    let pip = |args: &[&str], extra: &[std::ffi::OsString]| pip_env(args, extra, &[]);
    let index_args: Vec<std::ffi::OsString> = indexes.iter().flat_map(|u| ["--extra-index-url".into(), u.into()]).collect();
    let tmp = root.join(".bitx-requirements");
    std::fs::create_dir_all(&tmp)?;
    if !hashed.is_empty() {
        let f = tmp.join("hashed.txt");
        std::fs::write(&f, &hashed)?;
        if !pip(&["--no-deps", "--require-hashes", "-r"], &[&[f.into_os_string()][..], &index_args[..]].concat())? {
            return Ok(Installed::Failed);
        }
    }
    if !unhashed.is_empty() {
        let f = tmp.join("unhashed.txt");
        std::fs::write(&f, &unhashed)?;
        if !pip(&["--no-deps", "-r"], &[f.into_os_string()])? {
            return Ok(Installed::Failed);
        }
    }
    // the local projects: those computing their version from git one by one, each given its own; the rest together
    let git_versioned = |d: &str| {
        let dir = root.join(d);
        read_pyproject(&dir).and_then(|v| version_source(&dir, &v)).is_some_and(|s| matches!(s, VersionSource::Git(_)))
    };
    let arg = |d: &str| -> std::ffi::OsString { if d == "." { ".".into() } else { format!("./{d}").into() } };
    let mut locals: Vec<std::ffi::OsString> = Vec::new();
    // (a virtual project - a uv workspace's root - has nothing of its own to install)
    for d in local.iter().filter(|d| !is_virtual(&root.join(d))) {
        match versions.get(d).filter(|_| git_versioned(d)) {
            Some(v) => {
                if !pip_env(&["--no-deps", "-e"], &[arg(d)], &git_version_overrides(v))? {
                    return Ok(Installed::Failed);
                }
            }
            None => {
                locals.push("-e".into());
                locals.push(arg(d));
            }
        }
    }
    locals.extend(wheels.iter().map(|w| w.clone().into_os_string()));
    if !locals.is_empty() && !pip(&["--no-deps"], &locals)? {
        return Ok(Installed::Failed);
    }
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(Installed::Done)
}

/// `fastapi==0.115.6 --hash=sha256:… ; marker`
fn requirement_line(name: &str, version: &str, hashes: &[String], marker: &str) -> String {
    // (pip reads the marker before the options)
    let mut line = format!("{name}=={version}{marker}");
    for h in hashes {
        line.push_str(&format!(" --hash={h}"));
    }
    line.push('\n');
    line
}

/// Byte-compile the projects' sources (`python -m compileall`, one run for all of them): the projects with a file
/// that doesn't compile (a syntax error), its output shown. The bytecode goes to `cache` (`PYTHONPYCACHEPREFIX`),
/// never into the sources.
pub fn compile(root: &Path, dirs: &[String], cache: &Path) -> Result<Vec<String>> {
    let mut cmd = Command::new(python(root)?);
    // (`-f`: compileall takes a file whose bytecode records the same modification second as up to date - an edit
    // within a second of the last compile, a syntax error included, passed unchecked)
    cmd.args(["-m", "compileall", "-q", "-f", "-x", r"[/\\](\.venv|venv|\.tox|\.nox|node_modules|build|dist)[/\\]"]);
    let args: Vec<String> = dirs.iter().flat_map(|d| if d == "." { root_compile_paths(root, dirs) } else { vec![d.clone()] }).collect();
    if args.is_empty() {
        return Ok(Vec::new());
    }
    cmd.args(&args);
    cmd.env("PYTHONPYCACHEPREFIX", cache);
    let out = cmd.current_dir(root).stdin(Stdio::null()).output().context("running python -m compileall")?;
    // (its report is on stdout: shown on stderr, bitx's stdout stays its own)
    eprint!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    // (in a build: its output log too)
    crate::build_output::log(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)));
    if out.status.success() {
        return Ok(Vec::new());
    }
    Ok(failed_projects(&String::from_utf8_lossy(&out.stdout), dirs))
}

/// What compile byte-compiles of a project at the workspace's root: its own modules (`source_paths`) - not the
/// whole repository, whose test fixtures, vendored or Python 2 files and other projects (`dirs`, compiled on their
/// own) aren't its code - nor what the repository ignores.
fn root_compile_paths(root: &Path, dirs: &[String]) -> Vec<String> {
    let ignore = crate::workspace::files::WorkspaceIgnore::new(root, false).ok();
    source_paths(root)
        .into_iter()
        .filter(|p| !dirs.iter().any(|d| d != "." && (p == d || p.starts_with(&format!("{d}/")) || d.starts_with(&format!("{p}/")))))
        // (a folder by a path inside it: a `generated/` pattern names folders only)
        .filter(|p| !ignore.as_ref().is_some_and(|i| if root.join(p).is_dir() { i.is_ignored(&format!("{p}/__init__.py")) } else { i.is_ignored(p) }))
        .collect()
}

/// The projects (of `dirs`) compileall's report names a file of (`*** Error compiling 'py/money/x.py'...`): the
/// deepest directory holding it. All of them when the report names none (it failed before compiling).
fn failed_projects(report: &str, dirs: &[String]) -> Vec<String> {
    let mut failed: Vec<String> = Vec::new();
    for line in report.lines() {
        let Some(rest) = line.strip_prefix("*** Error compiling '") else { continue };
        let file = rest.split('\'').next().unwrap_or(rest).replace('\\', "/");
        let file = file.trim_start_matches("./");
        let owner = dirs.iter().filter(|d| d.as_str() == "." || file.starts_with(&format!("{d}/"))).max_by_key(|d| if d.as_str() == "." { 0 } else { d.len() + 1 });
        if let Some(d) = owner.filter(|d| !failed.contains(d)) {
            failed.push(d.clone());
        }
    }
    if failed.is_empty() {
        return dirs.to_vec();
    }
    failed
}

/// pytest's test files (its default `python_files`)
pub const TEST_PATTERNS: &[&str] = bitx_env_python::TEST_PATTERNS;

/// The interpreter that runs the projects' tests, once pytest is installed there.
pub fn pytest(root: &Path) -> Result<PathBuf> {
    let python = python(root)?;
    let ok = Command::new(&python).args(["-c", "import pytest"]).current_dir(root).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if !ok {
        anyhow::bail!("pytest isn't installed in {}: add it to a project's dev dependencies (a `dev`, `test` or `tests` dependency group or extra), then {BIT} install", if venv_python(root).is_some() { VENV } else { "this machine's Python" });
    }
    Ok(python)
}

/// An isolated build: the project's wheel into `out`, built from its own directory by its own build backend (`uv
/// build`, else `pip wheel`), its dependencies not bundled.
/// `version`: the component's version, handed to a backend that computes it from git (there may be no git history
/// here: a build from a version).
/// `pins`: the workspace components it depends on, at the versions its own version recorded (normalized name →
/// version): the wheel requires exactly those (`acme-money==1.2.1`), as Bit writes component versions into a published
/// package.json - built from its pyproject.toml with them written in, restored after.
pub fn wheel(root: &Path, dir: &str, out: &Path, version: Option<&str>, pins: &std::collections::HashMap<String, String>) -> Result<bool> {
    std::fs::create_dir_all(out)?;
    let src = root.join(dir);
    let manifest = src.join(PYPROJECT);
    let original = std::fs::read_to_string(&manifest).ok();
    // (put back however the build ends)
    struct Restore(PathBuf, Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(s) = &self.1 {
                let _ = std::fs::write(&self.0, s);
            }
        }
    }
    let _restore = match original.as_deref().and_then(|o| pinned_pyproject(o, pins)) {
        Some(pinned) => {
            std::fs::write(&manifest, pinned)?;
            Some(Restore(manifest.clone(), original.clone()))
        }
        None => None,
    };
    let git_versioned = read_pyproject(&src).and_then(|v| version_source(&src, &v)).is_some_and(|s| matches!(s, VersionSource::Git(_)));
    let overrides = match version.filter(|_| git_versioned) {
        Some(v) => git_version_overrides(v),
        None => Vec::new(),
    };
    match uv() {
        Some(uv) => run(Command::new(uv).args(["build", "--wheel", "--quiet", "--out-dir"]).arg(out).arg(&src).envs(overrides), root, "uv build"),
        None => run(Command::new(python(root)?).args(["-m", "pip", "wheel", "--no-deps", "--quiet", "--disable-pip-version-check", "--wheel-dir"]).arg(out).arg(&src).envs(overrides), root, "pip wheel"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_projects_description_and_keywords() {
        let pep621: toml::Value = toml::from_str("[project]\nname = \"shop\"\ndescription = \"A shop CLI\"\nkeywords = [\"shop\", \"cli\"]\n").unwrap();
        let about = project_about(&pep621);
        assert_eq!((about.description.as_deref(), about.keywords), (Some("A shop CLI"), vec!["shop".to_string(), "cli".to_string()]));
        let poetry: toml::Value = toml::from_str("[tool.poetry]\nname = \"shop\"\ndescription = \"Poetry's\"\n").unwrap();
        assert_eq!(project_about(&poetry).description.as_deref(), Some("Poetry's"));
        let blank: toml::Value = toml::from_str("[project]\nname = \"shop\"\ndescription = \" \"\n").unwrap();
        assert_eq!(project_about(&blank), Default::default());
    }

    /// requires-python's specifiers, as pip and uv match an interpreter against them
    #[test]
    fn requires_python_is_matched_like_pip() {
        let holds = |spec: &str, v: &str| version_satisfies(spec, v);
        assert!(holds(">=3.14,<4.0", "3.14.0") && holds(">=3.14,<4.0", "3.14.2"));
        assert!(!holds(">=3.14,<4.0", "3.13.7") && !holds(">=3.14,<4.0", "4.0.0"));
        assert!(holds(">=3.10", "3.13.7") && holds(">= 3.10 , < 3.14", "3.13.7") && !holds(">=3.10,<3.13", "3.13.0"));
        assert!(holds("<=3.13", "3.13.0") && !holds("<=3.13", "3.13.1") && holds(">3.12", "3.12.1") && !holds(">3.12", "3.12"));
        assert!(holds("==3.13.*", "3.13.7") && !holds("==3.13.*", "3.14.0") && holds("!=3.13.*", "3.14.0") && !holds("!=3.13.*", "3.13.1"));
        assert!(holds("==3.13", "3.13.0") && !holds("==3.13", "3.13.7") && holds("!=3.12.0", "3.12.1"));
        assert!(holds("~=3.11", "3.13.7") && !holds("~=3.11", "4.0") && !holds("~=3.11", "3.10.9"));
        assert!(holds("~=3.11.2", "3.11.9") && !holds("~=3.11.2", "3.12.0") && !holds("~=3.11.2", "3.11.1"));
        assert!(holds("3.13.7", "3.13.7") && holds("", "3.9.0") && holds(">=3.14", "3.14.0rc1"));
    }

    /// A venv's interpreter: every project's requires-python, and `.python-version` - a project's folder first, then
    /// the workspace root's
    #[test]
    fn the_venv_request_is_the_projects_requirements_and_the_pin() {
        let d = tmp();
        let root = d.as_path();
        let project = |dir: &str, req: &str| {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join(PYPROJECT), format!("[project]\nname = \"{dir}\"\nversion = \"1.0.0\"\nrequires-python = \"{req}\"\n")).unwrap();
        };
        project("backend", ">=3.14,<4.0");
        project("lib", ">=3.10");
        let dirs = vec!["backend".to_string(), "lib".to_string()];
        let r = PythonRequest::of(root, &dirs);
        assert!(r.holds("3.14.2") && !r.holds("3.13.7"));
        assert_eq!(r.uv_request().as_deref(), Some(">=3.14,<4.0,>=3.10"));
        assert!(r.describe().contains(">=3.14,<4.0 (requires-python of backend)"), "{}", r.describe());
        // the workspace root's pin, then a project's own over it
        std::fs::write(root.join(".python-version"), "3.15\n").unwrap();
        let r = PythonRequest::of(root, &dirs);
        assert!(!r.holds("3.14.2") && r.holds("3.15.0") && r.uv_request().as_deref() == Some("3.15"));
        std::fs::write(root.join("backend").join(".python-version"), "# pinned\ncpython@3.14\n").unwrap();
        let r = PythonRequest::of(root, &dirs);
        assert!(r.holds("3.14.2") && !r.holds("3.15.0") && !r.holds("3.140.0"));
        assert_eq!(r.uv_request().as_deref(), Some("cpython@3.14"));
        // nothing asked: any interpreter
        let none = PythonRequest::of(&root.join("lib"), &[]);
        assert!(none.is_empty() && none.holds("3.9.1") && none.uv_request().is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-python-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn has_python() -> bool {
        system_python().is_ok_and(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
    }

    #[test]
    fn what_a_project_tests_with_comes_from_its_dev_and_test_groups_and_extras() {
        let d = tmp();
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"cli\"\n\n[project.optional-dependencies]\ntest = [\"pytest\"]\nfast = [\"uvloop\"]\n\n[dependency-groups]\ndev = [\"ruff\"]\ntests = [\"pytest\"]\ndocs = [\"sphinx\"]\n").unwrap();
        assert_eq!(dev_dependencies(&d), (vec!["test"], vec!["dev", "tests"]));
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"cli\"\n").unwrap();
        assert_eq!(dev_dependencies(&d), (vec![], vec![]));
    }

    #[test]
    fn a_uv_workspace_syncs_the_test_groups_and_extras_its_projects_define() {
        let d = tmp();
        std::fs::write(d.join(PYPROJECT), "[tool.uv.workspace]\nmembers = [\"libs/*\"]\n\n[dependency-groups]\ndev = [\"ruff\"]\n").unwrap();
        std::fs::create_dir_all(d.join("libs/money")).unwrap();
        std::fs::create_dir_all(d.join("libs/ledger")).unwrap();
        std::fs::write(d.join("libs/money/pyproject.toml"), "[project]\nname = \"money\"\n\n[project.optional-dependencies]\ntest = [\"hypothesis\"]\n\n[dependency-groups]\ntests = [\"pytest\"]\n").unwrap();
        std::fs::write(d.join("libs/ledger/pyproject.toml"), "[project]\nname = \"ledger\"\n\n[dependency-groups]\ntests = [\"pytest\"]\ntest = [\"pytest-mock\"]\n").unwrap();
        let dirs = vec!["libs/money".to_string(), "libs/ledger".to_string()];
        assert_eq!(uv_sync_args(&d, &dirs), ["sync", "--all-packages", "--group", "test", "--group", "tests", "--extra", "test"]);
        // (none defined: `uv sync` would refuse an undefined one)
        assert_eq!(uv_sync_args(&d, &[]), ["sync", "--all-packages"]);
    }

    #[test]
    fn a_root_project_compiles_its_own_modules_only() {
        let d = tmp();
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"acme-parser\"\n").unwrap();
        std::fs::write(d.join(".gitignore"), "generated/\n").unwrap();
        for f in ["src/acme_parser/__init__.py", "tests/fixtures/invalid.py", "services/api/api/__init__.py", "generated/__init__.py"] {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), "").unwrap();
        }
        std::fs::write(d.join("tests/fixtures/invalid.py"), "def broken(:\n").unwrap();
        let dirs = vec![".".to_string(), "services/api".to_string()];
        assert_eq!(root_compile_paths(&d, &dirs), ["src/acme_parser"]);
        // flat layout: its package and modules at the root, not the nested project nor what git ignores
        std::fs::remove_dir_all(d.join("src")).unwrap();
        std::fs::create_dir_all(d.join("acme_parser")).unwrap();
        std::fs::write(d.join("acme_parser/__init__.py"), "").unwrap();
        std::fs::write(d.join("cli.py"), "").unwrap();
        std::fs::create_dir_all(d.join("services/__init__.py").parent().unwrap()).unwrap();
        std::fs::write(d.join("services/__init__.py"), "").unwrap();
        assert_eq!(root_compile_paths(&d, &dirs), ["acme_parser", "cli.py"]);
        if has_python() {
            let failed = compile(&d, &dirs[..1], &d.join(".cache")).unwrap();
            assert!(failed.is_empty(), "the invalid fixture isn't compiled: {failed:?}");
        }
    }

    #[test]
    fn a_project_is_a_pyproject_that_declares_one() {
        let d = tmp();
        std::fs::write(d.join(PYPROJECT), "[tool.ruff]\nline-length = 100\n").unwrap();
        assert!(!is_project(&d));
        std::fs::write(d.join(PYPROJECT), "[tool.uv.workspace]\nmembers = [\"packages/*\"]\n").unwrap();
        assert!(!is_project(&d));
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"billing\"\nversion = \"1.0.0\"\n").unwrap();
        assert!(is_project(&d));
        std::fs::write(d.join(PYPROJECT), "[tool.poetry]\nname = \"billing\"\nversion = \"2.0.0\"\n").unwrap();
        assert!(is_project(&d));
        assert_eq!(project_version(&read_pyproject(&d).unwrap()).as_deref(), Some("2.0.0"));
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"billing\"\ndynamic = [\"version\"]\n").unwrap();
        assert_eq!(project_version(&read_pyproject(&d).unwrap()), None);
    }

    #[test]
    fn uv_lock_becomes_the_graph() {
        let d = tmp();
        std::fs::write(d.join("uv.lock"), r#"version = 1
requires-python = ">=3.11"

[[package]]
name = "acme-money"
version = "1.2.0"
source = { editable = "libs/money" }

[[package]]
name = "billing"
version = "0.4.0"
source = { editable = "services/billing" }
dependencies = [
    { name = "acme-money" },
    { name = "fastapi" },
    { name = "uvloop", marker = "sys_platform != 'win32'" },
]

[package.optional-dependencies]
cli = [{ name = "fastapi", extra = ["standard"] }]

[package.dev-dependencies]
dev = [{ name = "pytest" }]

[[package]]
name = "fastapi"
version = "0.115.6"
source = { registry = "https://pypi.org/simple" }
sdist = { url = "https://files.pythonhosted.org/fastapi-0.115.6.tar.gz", hash = "sha256:aaaa", size = 1 }
wheels = [{ url = "https://files.pythonhosted.org/fastapi-0.115.6-py3-none-any.whl", hash = "sha256:bbbb", size = 1 }]

[[package]]
name = "pytest"
version = "8.3.4"
source = { registry = "https://pypi.acme.internal/simple" }
wheels = [{ url = "https://pypi.acme.internal/pytest-8.3.4-py3-none-any.whl", hash = "sha256:cccc", size = 1 }]

[[package]]
name = "uvloop"
version = "0.21.0"
source = { registry = "https://pypi.org/simple" }
wheels = [{ url = "https://files.pythonhosted.org/uvloop.whl", hash = "sha256:dddd", size = 1 }]
"#).unwrap();
        let g = lock_graph(&d).unwrap();
        assert_eq!(g["roots"], serde_json::json!({ "acme-money": "pkg:pypi/acme-money@1.2.0", "billing": "pkg:pypi/billing@0.4.0" }));
        assert_eq!(
            g["packages"]["pkg:pypi/billing@0.4.0"],
            serde_json::json!({ "workspace": true, "dependencies": [
                { "id": "pkg:pypi/acme-money@1.2.0" },
                { "extra": "cli", "extras": ["standard"], "id": "pkg:pypi/fastapi@0.115.6", "optional": true },
                { "id": "pkg:pypi/fastapi@0.115.6" },
                { "id": "pkg:pypi/pytest@8.3.4", "kind": "dev" },
                { "id": "pkg:pypi/uvloop@0.21.0", "markers": "sys_platform != 'win32'" },
            ] })
        );
        assert_eq!(g["packages"]["pkg:pypi/fastapi@0.115.6"], serde_json::json!({ "hashes": ["sha256:aaaa", "sha256:bbbb"] }));
        assert_eq!(g["packages"]["pkg:pypi/pytest@8.3.4"]["source"], serde_json::json!({ "type": "registry", "url": "https://pypi.acme.internal/simple" }));
    }

    /// a uv workspace's members: the root's default dependency groups (`dev`, and `test` / `tests`) recorded as each
    /// member's dev edges - their test tooling, which `uv sync` installs for them - never a workspace project, nor a
    /// group uv doesn't install by default
    #[test]
    fn a_uv_workspace_members_graph_has_the_roots_dev_groups() {
        let d = tmp();
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"root\"\nversion = \"0.0.0\"\n\n[tool.uv]\npackage = false\n\n[tool.uv.workspace]\nmembers = [\"packages/*\"]\n").unwrap();
        std::fs::write(d.join("uv.lock"), r#"version = 1
requires-python = ">=3.10"

[manifest]
members = ["money", "root", "tax"]

[[package]]
name = "root"
version = "0.0.0"
source = { virtual = "." }
dependencies = [{ name = "tax" }]

[package.dev-dependencies]
dev = [{ name = "pytest" }, { name = "money" }]
docs = [{ name = "mkdocs" }]
tests = [{ name = "pytest-cov" }]

[[package]]
name = "money"
version = "1.0.0"
source = { editable = "packages/money" }

[[package]]
name = "tax"
version = "1.0.0"
source = { editable = "packages/tax" }
dependencies = [{ name = "money" }]

[[package]]
name = "pytest"
version = "8.3.4"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "pytest-cov"
version = "6.0.0"
source = { registry = "https://pypi.org/simple" }

[[package]]
name = "mkdocs"
version = "1.6.0"
source = { registry = "https://pypi.org/simple" }
"#).unwrap();
        let g = lock_graph(&d).unwrap();
        let dev = serde_json::json!([{ "group": "tests", "id": "pkg:pypi/pytest-cov@6.0.0", "kind": "dev" }, { "id": "pkg:pypi/pytest@8.3.4", "kind": "dev" }]);
        assert_eq!(g["packages"]["pkg:pypi/money@1.0.0"], serde_json::json!({ "workspace": true, "dependencies": dev }));
        let tax = g["packages"]["pkg:pypi/tax@1.0.0"]["dependencies"].as_array().unwrap();
        assert_eq!(tax.len(), 3, "{tax:?}");
        // the root as it is: its own groups, docs among them
        assert!(g["packages"]["pkg:pypi/root@0.0.0"]["dependencies"].as_array().unwrap().iter().any(|e| e["id"] == "pkg:pypi/mkdocs@1.6.0"));
        // default-groups naming others: those (and test / tests)
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"root\"\nversion = \"0.0.0\"\n\n[tool.uv]\ndefault-groups = [\"docs\"]\n\n[tool.uv.workspace]\nmembers = [\"packages/*\"]\n").unwrap();
        let g = lock_graph(&d).unwrap();
        let ids: Vec<&str> = g["packages"]["pkg:pypi/money@1.0.0"]["dependencies"].as_array().unwrap().iter().filter_map(|e| e["id"].as_str()).collect();
        assert_eq!(ids, vec!["pkg:pypi/mkdocs@1.6.0", "pkg:pypi/pytest-cov@6.0.0"]);
        // no uv workspace - a project whose editable path dependencies the lock has too: their nodes as they are
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"root\"\nversion = \"0.0.0\"\n\n[tool.uv.sources]\nmoney = { path = \"packages/money\", editable = true }\n").unwrap();
        let g = lock_graph(&d).unwrap();
        assert_eq!(g["packages"]["pkg:pypi/money@1.0.0"], serde_json::json!({ "workspace": true }));
        assert_eq!(g["packages"]["pkg:pypi/tax@1.0.0"]["dependencies"], serde_json::json!([{ "id": "pkg:pypi/money@1.0.0" }]));
    }

    /// only a uv workspace's root is virtual: a project on its own with `package = false` installs and builds
    #[test]
    fn only_a_uv_workspace_root_is_virtual() {
        let d = tmp();
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"app\"\nversion = \"1.0.0\"\n\n[tool.uv]\npackage = false\n").unwrap();
        assert!(!is_virtual(&d));
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"app\"\nversion = \"1.0.0\"\n\n[tool.uv]\npackage = false\n\n[tool.uv.workspace]\nmembers = [\"libs/*\"]\n").unwrap();
        assert!(is_virtual(&d));
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"app\"\nversion = \"1.0.0\"\n\n[tool.uv.workspace]\nmembers = [\"libs/*\"]\n").unwrap();
        assert!(!is_virtual(&d));
    }

    /// uv's forked resolution: a package locked at two versions, each for some Python versions - the graph keeps each
    /// one's forks (`resolutionMarkers`), so an install picks the one for its Python, not both
    #[test]
    fn a_forked_lock_keeps_each_versions_markers() {
        let d = tmp();
        std::fs::write(d.join("uv.lock"), r#"version = 1
requires-python = ">=3.11"
resolution-markers = ["python_full_version >= '3.14'", "python_full_version < '3.14'"]

[[package]]
name = "app"
version = "1.0.0"
source = { editable = "." }
dependencies = [
    { name = "hf-xet", version = "1.2.0", source = { registry = "https://pypi.org/simple" }, marker = "python_full_version >= '3.14'" },
    { name = "hf-xet", version = "1.4.3", source = { registry = "https://pypi.org/simple" }, marker = "python_full_version < '3.14'" },
]

[[package]]
name = "hf-xet"
version = "1.2.0"
source = { registry = "https://pypi.org/simple" }
resolution-markers = ["python_full_version >= '3.14'"]
wheels = [{ url = "https://files.pythonhosted.org/a.whl", hash = "sha256:aaaa", size = 1 }]

[[package]]
name = "hf-xet"
version = "1.4.3"
source = { registry = "https://pypi.org/simple" }
resolution-markers = ["python_full_version < '3.14'"]
wheels = [{ url = "https://files.pythonhosted.org/b.whl", hash = "sha256:bbbb", size = 1 }]
"#).unwrap();
        let g = lock_graph(&d).unwrap();
        assert_eq!(g["packages"]["pkg:pypi/hf-xet@1.2.0"]["resolutionMarkers"], serde_json::json!(["python_full_version >= '3.14'"]));
        assert_eq!(g["packages"]["pkg:pypi/hf-xet@1.4.3"]["resolutionMarkers"], serde_json::json!(["python_full_version < '3.14'"]));
    }

    /// a dynamic version, wherever its backend reads it (fastapi: pdm from `fastapi/__init__.py`; pydantic-ai: git)
    #[test]
    fn dynamic_versions_are_found_where_the_backend_reads_them() {
        let d = tmp();
        let src = |t: &str| toml::from_str::<toml::Value>(t).unwrap();
        std::fs::create_dir_all(d.join("fastapi")).unwrap();
        std::fs::write(d.join("fastapi/__init__.py"), "\"\"\"FastAPI\"\"\"\n\n__version__ = \"0.115.6\"\n").unwrap();
        let pdm = src("[project]\nname = \"fastapi\"\ndynamic = [\"version\"]\n[tool.pdm.version]\nsource = \"file\"\npath = \"fastapi/__init__.py\"\n");
        let s = version_source(&d, &pdm).unwrap();
        assert_eq!(s, VersionSource::File { path: d.join("fastapi/__init__.py"), assign: true });
        assert_eq!(read_version_source(&d, &s).as_deref(), Some("0.115.6"));
        let hatch_git = src("[project]\nname = \"x\"\ndynamic = [\"version\"]\n[tool.hatch.version]\nsource = \"uv-dynamic-versioning\"\n");
        assert_eq!(version_source(&d, &hatch_git), Some(VersionSource::Git("uv-dynamic-versioning")));
        let scm = src("[build-system]\nrequires = [\"setuptools>=64\", \"setuptools_scm>=8\"]\n[project]\nname = \"x\"\ndynamic = [\"version\"]\n");
        assert_eq!(version_source(&d, &scm), Some(VersionSource::Git("setuptools-scm")));
        std::fs::write(d.join("VERSION"), "2.0.1\n").unwrap();
        let st_file = src("[project]\nname = \"x\"\ndynamic = [\"version\"]\n[tool.setuptools.dynamic]\nversion = { file = \"VERSION\" }\n");
        assert_eq!(read_version_source(&d, &version_source(&d, &st_file).unwrap()).as_deref(), Some("2.0.1"));
        std::fs::create_dir_all(d.join("src/acme_flit")).unwrap();
        std::fs::write(d.join("src/acme_flit/__init__.py"), "__version__: str = 'v3.1.0'\n").unwrap();
        let flit = src("[build-system]\nbuild-backend = \"flit_core.buildapi\"\n[project]\nname = \"acme-flit\"\ndynamic = [\"version\", \"description\"]\n");
        assert_eq!(read_version_source(&d, &version_source(&d, &flit).unwrap()).as_deref(), Some("3.1.0"));
        // static: none
        assert_eq!(version_source(&d, &src("[project]\nname = \"x\"\nversion = \"1.0.0\"\n")), None);
        // the span is the version alone (written back in place)
        let m = "x = 1\n__version__ = \"0.1.0\"  # bumped by bitx\n";
        let (a, b) = assigned_version_span(m).unwrap();
        assert_eq!(&m[a..b], "0.1.0");
    }

    #[test]
    fn uv_git_sources_become_pip_urls_at_the_locked_commit() {
        assert_eq!(pip_git_url("https://github.com/pydantic/strict-no-cover.git?rev=6c64#6c644106"), "git+https://github.com/pydantic/strict-no-cover.git@6c644106");
        assert_eq!(pip_git_url("https://github.com/o/r?branch=main&subdirectory=pkg#abc"), "git+https://github.com/o/r@abc#subdirectory=pkg");
        assert_eq!(pip_git_url("https://github.com/o/r?tag=v1"), "git+https://github.com/o/r@v1");
    }

    /// a repository of independent projects (langchain's libs/*): each project, by git's list, none under tests or
    /// templates; each resolved by its own uv.lock
    #[test]
    fn independent_projects_and_their_locks() {
        let d = tmp();
        let proj = |rel: &str| {
            std::fs::create_dir_all(d.join(rel)).unwrap();
            std::fs::write(d.join(rel).join(PYPROJECT), format!("[project]\nname = \"{}\"\nversion = \"1.0.0\"\n", rel.replace('/', "-"))).unwrap();
        };
        proj("libs/core");
        proj("libs/partners/openai");
        proj("libs/core/tests/fixtures/sample");
        proj("templates/{{cookiecutter.name}}");
        std::fs::create_dir_all(d.join("tools")).unwrap();
        std::fs::write(d.join("tools").join(PYPROJECT), "[tool.ruff]\nline-length = 100\n").unwrap();
        std::fs::write(d.join("libs/core/uv.lock"), "version = 1\n").unwrap();
        let _ = Command::new("git").args(["init", "-q"]).current_dir(&d).status();
        let _ = Command::new("git").args(["add", "-A"]).current_dir(&d).status();
        assert_eq!(independent_projects(&d), vec!["libs/core", "libs/partners/openai"]);
        assert_eq!(lock_root(&d, &d.join("libs/core")), d.join("libs/core"));
        assert_eq!(lock_root(&d, &d.join("libs/partners/openai")), d);
    }

    /// without git, no tree is walked for projects: a folder outside any repository (/tmp, a home folder) isn't read
    /// to its bottom
    #[test]
    fn independent_projects_need_git() {
        let d = tmp();
        let proj = |rel: &str| {
            std::fs::create_dir_all(d.join(rel)).unwrap();
            std::fs::write(d.join(rel).join(PYPROJECT), "[project]\nname = \"p\"\nversion = \"1.0.0\"\n").unwrap();
        };
        proj("libs/partners/openai");
        proj("a/b/c/d/e/f/g/deep");
        assert!(!d.ancestors().any(|a| a.join(".git").exists()));
        assert!(independent_projects(&d).is_empty());
    }

    /// the ignore rules above a project that apply anywhere below (dagster's root ignores `tags`), not anchored ones
    #[test]
    fn inherited_ignore_rules() {
        let d = tmp();
        std::fs::create_dir_all(d.join("python_modules/dagster")).unwrap();
        std::fs::write(d.join(".gitignore"), "# ctags\ntags\n*.pyc\n/dist\ndocs/build\nnode_modules/\n").unwrap();
        std::fs::write(d.join("python_modules/.gitignore"), "*.egg-info\ntags\n").unwrap();
        assert_eq!(inherited_ignores(&d, &d.join("python_modules/dagster")).as_deref(), Some("*.egg-info\ntags\n*.pyc\nnode_modules/\n"));
        assert_eq!(inherited_ignores(&d, &d), None);
    }

    /// a published wheel requires the workspace components at the versions its version recorded
    #[test]
    fn workspace_requirements_are_pinned_for_the_wheel() {
        let src = "[project]\nname = \"billing\"\nversion = \"0.4.0\"\ndependencies = [\n    \"acme-money\",\n    \"fastapi>=0.110\",\n    'acme-core[fast]>=1.0 ; python_version >= \"3.10\"',\n]\n\n[project.optional-dependencies]\ncli = [\"acme-money[cli]\"]\n";
        let pins: std::collections::HashMap<String, String> = [("acme-money", "1.2.1"), ("acme-core", "2.0.0")].into_iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let out = pinned_pyproject(src, &pins).unwrap();
        assert!(out.contains("\"acme-money==1.2.1\"") && out.contains("\"fastapi>=0.110\""), "{out}");
        assert!(out.contains("'acme-core[fast]==2.0.0 ; python_version >= \"3.10\"'"), "{out}");
        assert!(out.contains("\"acme-money[cli]==1.2.1\""), "{out}");
        assert_eq!(pinned_pyproject(src, &Default::default()), None);
    }

    #[test]
    fn markers_are_evaluated_like_pip() {
        let env: std::collections::HashMap<String, String> = [("sys_platform", "darwin"), ("platform_machine", "arm64"), ("python_full_version", "3.13.7"), ("python_version", "3.13"), ("implementation_name", "cpython"), ("platform_system", "Darwin")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let holds = |m: &str| marker_holds(m, &env, &[]);
        assert!(holds("python_full_version >= '3.12' and sys_platform == 'darwin'"));
        assert!(!holds("sys_platform == 'linux'"));
        assert!(!holds("platform_machine == 'x86_64' and sys_platform == 'linux'"));
        assert!(holds("(python_full_version < '3.14' and platform_machine == 'arm64') or sys_platform == 'win32'"));
        assert!(!holds("python_full_version >= '3.14'"));
        assert!(holds("python_version == '3.13.*'") && holds("python_version != '3.12.*'"));
        assert!(holds("'darwin' in sys_platform") && holds("python_version ~= '3.10'"));
        assert!(!holds("extra == 'cli'"));
        assert!(marker_holds("extra == 'cli' and sys_platform != 'win32'", &env, &["cli".into()]));
        // one it can't read holds
        assert!(holds("platform_tag ?? 'x'"));
    }

    /// uv's walk of its lock: a package reached only through an edge whose marker fails isn't installed, nor what it
    /// requires (pydantic-ai on macOS: torch → nvidia-cublas only on Linux); optional dependencies only for extras asked
    #[test]
    fn an_install_takes_what_its_markers_reach() {
        let env: std::collections::HashMap<String, String> = [("sys_platform", "darwin"), ("python_full_version", "3.13.7")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let g = serde_json::json!({ "root": "pkg:pypi/app", "packages": {
            "pkg:pypi/app": { "dependencies": [
                { "id": "pkg:pypi/torch@2.0", "markers": "sys_platform == 'linux'" },
                { "id": "pkg:pypi/httpx@0.27", "extras": ["http2"] },
                { "id": "pkg:pypi/pytest@8", "kind": "dev" },
            ] },
            "pkg:pypi/torch@2.0": { "dependencies": [{ "id": "pkg:pypi/nvidia-cublas@13" }] },
            "pkg:pypi/nvidia-cublas@13": {},
            "pkg:pypi/httpx@0.27": { "dependencies": [
                { "id": "pkg:pypi/h2@4", "optional": true, "extra": "http2" },
                { "id": "pkg:pypi/brotli@1", "optional": true, "extra": "brotli" },
                { "id": "pkg:pypi/pytest-httpx@1", "kind": "dev" },
            ] },
            "pkg:pypi/h2@4": {}, "pkg:pypi/brotli@1": {}, "pkg:pypi/pytest@8": {}, "pkg:pypi/pytest-httpx@1": {},
        } });
        let mut got: Vec<String> = reachable_packages(&[g], &env).into_iter().collect();
        got.sort();
        assert_eq!(got, vec!["pkg:pypi/app", "pkg:pypi/h2@4", "pkg:pypi/httpx@0.27", "pkg:pypi/pytest@8"]);
    }

    #[test]
    fn only_module_level_imports_are_required() {
        let src = "import os\nfrom typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from dagster_snowflake import Conn\ntry:\n    import dagster_dbt\nexcept ImportError:\n    pass\ndef f():\n    from dagster_cloud import x\n";
        assert_eq!(required_modules(src), vec!["os", "typing"]);
        assert!(imported_modules(src).contains(&"dagster_dbt".to_string()));
    }

    #[test]
    fn imports_are_read_by_their_top_level_module() {
        let src = "import os, acme_money.fx as fx\nfrom billing.core import invoice  # comment\nfrom . import local\nfrom .sub import x\n    import json\nx = 'import nope'\n";
        assert_eq!(imported_modules(src), vec!["os", "acme_money", "billing", "json"]);
    }

    #[test]
    fn a_compile_error_fails_its_own_project() {
        let dirs: Vec<String> = ["py/money", "py/billing", "py/money-extra"].iter().map(|s| s.to_string()).collect();
        let report = "*** Error compiling 'py/money/src/acme_money/__init__.py'...\n  File \"py/money/src/acme_money/__init__.py\", line 1\nSyntaxError: expected ':'\n";
        assert_eq!(failed_projects(report, &dirs), vec!["py/money".to_string()]);
        assert_eq!(failed_projects("Traceback (most recent call last):\n", &dirs), dirs);
    }

    #[test]
    fn the_entry_is_the_import_package() {
        let d = tmp();
        std::fs::write(d.join(PYPROJECT), "[project]\nname = \"Acme-Money.Core\"\n").unwrap();
        let v = read_pyproject(&d).unwrap();
        // no code yet: its manifest
        assert_eq!(main_file(&d, &v), "pyproject.toml");
        std::fs::create_dir_all(d.join("tests")).unwrap();
        std::fs::write(d.join("tests/__init__.py"), "").unwrap();
        std::fs::write(d.join("cli.py"), "").unwrap();
        assert_eq!(main_file(&d, &v), "cli.py");
        std::fs::create_dir_all(d.join("other")).unwrap();
        std::fs::write(d.join("other/__init__.py"), "").unwrap();
        assert_eq!(main_file(&d, &v), "other/__init__.py");
        std::fs::write(d.join("acme_money_core.py"), "").unwrap();
        assert_eq!(main_file(&d, &v), "acme_money_core.py");
        std::fs::create_dir_all(d.join("src/acme_money_core")).unwrap();
        std::fs::write(d.join("src/acme_money_core/__init__.py"), "").unwrap();
        assert_eq!(main_file(&d, &v), "src/acme_money_core/__init__.py");
    }
}

/// The workspace's resolved packages from its `uv.lock`, by package URL: `roots` (each workspace project's normalized
/// name → its purl) and `packages` (purl → `hashes` (the sdist's and every wheel's), `source` (an index other than
/// PyPI's, git, a path or URL), `workspace: true` for the workspace's own projects, `resolutionMarkers` (a package
/// locked at several versions: the forks this one is for), `dependencies`: `{ id, markers?,
/// extras?, optional?, extra?, kind? }` - optional dependencies' edges `optional` (with the `extra` they belong to), dependency groups' `kind: "dev"` (with
/// `group` when it isn't `dev`)). None without a uv.lock.
pub fn lock_graph(root: &Path) -> Option<serde_json::Value> {
    use serde_json::json;
    let lock: toml::Value = toml::from_str(&std::fs::read_to_string(root.join("uv.lock")).ok()?).ok()?;
    let packages = lock.get("package")?.as_array()?;
    let purl = |n: &str, v: &str| format!("pkg:pypi/{}@{v}", normalize_name(n));
    // name → its versions (a dependency names its version only when several are locked)
    let mut versions: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for p in packages {
        if let (Some(n), Some(v)) = (p.get("name").and_then(|x| x.as_str()), p.get("version").and_then(|x| x.as_str())) {
            versions.entry(normalize_name(n)).or_default().push(v.to_string());
        }
    }
    // the workspace's own projects (a dynamic version locks none: "0", as their nodes)
    let workspace: std::collections::HashSet<String> = packages
        .iter()
        .filter(|p| p.get("source").and_then(|s| s.as_table()).is_some_and(|s| s.contains_key("editable") || s.contains_key("virtual") || s.contains_key("workspace")))
        .filter_map(|p| p.get("name")?.as_str().map(normalize_name))
        .collect();
    let edge = |d: &toml::Value, extra: serde_json::Map<String, serde_json::Value>| -> Option<serde_json::Value> {
        let n = normalize_name(d.get("name")?.as_str()?);
        let v = d
            .get("version")
            .and_then(|v| v.as_str())
            .map(String::from)
            .or_else(|| versions.get(&n).and_then(|vs| (vs.len() == 1).then(|| vs[0].clone())))
            .or_else(|| (workspace.contains(&n) && !versions.contains_key(&n)).then(|| "0".to_string()))?;
        let mut e = serde_json::Map::new();
        e.insert("id".into(), json!(format!("pkg:pypi/{n}@{v}")));
        if let Some(m) = d.get("marker").and_then(|m| m.as_str()) {
            e.insert("markers".into(), json!(m));
        }
        if let Some(x) = d.get("extra").and_then(|x| x.as_array()).filter(|x| !x.is_empty()) {
            let mut x: Vec<&str> = x.iter().filter_map(|v| v.as_str()).collect();
            x.sort();
            e.insert("extras".into(), json!(x));
        }
        e.extend(extra);
        Some(serde_json::Value::Object(e))
    };
    // a uv workspace's root project (its source `.`): the dependency groups `uv sync` installs for every member - uv's
    // default groups (`[tool.uv] default-groups`, else `dev`) and the `test` / `tests` groups bitx's install adds - are
    // the members' test tooling (pytest in the root's `dev`): each member's graph records them as its own dev edges,
    // so a member built on its own (a sign without the root) has them. Never a workspace project through them.
    let at_root = |p: &toml::Value| p.get("source").and_then(|s| s.as_table()).is_some_and(|s| ["editable", "virtual"].iter().any(|k| s.get(*k).and_then(|v| v.as_str()) == Some(".")));
    // (only a uv workspace's - its root pyproject.toml's `[tool.uv.workspace]` - and only for its members, uv.lock's
    // `[manifest] members`: never a project's editable path dependency)
    let members: std::collections::HashSet<String> = if uv_workspace(root).is_some() {
        lock.get("manifest").and_then(|m| m.get("members")).and_then(|m| m.as_array()).into_iter().flatten().filter_map(|m| m.as_str().map(normalize_name)).collect()
    } else {
        Default::default()
    };
    let root_project = packages.iter().find(|p| at_root(p));
    let mut shared_dev: Vec<serde_json::Value> = Vec::new();
    if let Some(rp) = root_project.filter(|_| !members.is_empty()) {
        let defaults = read_pyproject(root).and_then(|v| v.get("tool")?.get("uv")?.get("default-groups").cloned());
        let installed = |g: &str| match &defaults {
            Some(toml::Value::String(all)) if all == "all" => true,
            Some(toml::Value::Array(list)) => list.iter().any(|x| x.as_str() == Some(g)) || g == "test" || g == "tests",
            _ => matches!(g, "dev" | "test" | "tests"),
        };
        for (group, list) in rp.get("dev-dependencies").and_then(|o| o.as_table()).into_iter().flatten().filter(|(g, _)| installed(g)) {
            let mut extra: serde_json::Map<String, serde_json::Value> = [("kind".to_string(), json!("dev"))].into_iter().collect();
            if group != "dev" {
                extra.insert("group".into(), json!(group));
            }
            let tooling = list.as_array().into_iter().flatten().filter(|d| d.get("name").and_then(|n| n.as_str()).is_some_and(|n| !workspace.contains(&normalize_name(n))));
            shared_dev.extend(tooling.filter_map(|d| edge(d, extra.clone())));
        }
    }
    let mut out = serde_json::Map::new();
    let mut roots = serde_json::Map::new();
    for p in packages {
        let Some(name) = p.get("name").and_then(|x| x.as_str()) else { continue };
        let version = p.get("version").and_then(|x| x.as_str()).unwrap_or("0");
        let id = purl(name, version);
        let mut node = serde_json::Map::new();
        let source = p.get("source").and_then(|s| s.as_table());
        if source.is_some_and(|s| s.contains_key("editable") || s.contains_key("virtual") || s.contains_key("workspace")) {
            node.insert("workspace".into(), json!(true));
            roots.insert(normalize_name(name), json!(id));
        } else if let Some(s) = source {
            let kind = ["git", "path", "directory", "url"].into_iter().find(|k| s.contains_key(*k));
            match (kind, s.get("registry").and_then(|r| r.as_str())) {
                (Some(k), _) => {
                    node.insert("source".into(), json!({ "type": if k == "directory" { "path" } else { k }, "url": s.get(k).and_then(|u| u.as_str()).unwrap_or_default() }));
                }
                (None, Some(r)) if !r.starts_with("https://pypi.org/simple") => {
                    node.insert("source".into(), json!({ "type": "registry", "url": r }));
                }
                _ => {}
            }
        }
        let mut hashes: Vec<String> = p.get("sdist").and_then(|s| s.get("hash")).and_then(|h| h.as_str()).map(String::from).into_iter().collect();
        hashes.extend(p.get("wheels").and_then(|w| w.as_array()).into_iter().flatten().filter_map(|w| w.get("hash")?.as_str().map(String::from)));
        hashes.sort();
        hashes.dedup();
        if !hashes.is_empty() {
            node.insert("hashes".into(), json!(hashes));
        }
        // (uv's forked resolution: a package locked at several versions, each for some Python versions or platforms -
        // the markers of the forks this one is for)
        let forks: Vec<&str> = p.get("resolution-markers").and_then(|r| r.as_array()).into_iter().flatten().filter_map(|m| m.as_str()).collect();
        if !forks.is_empty() {
            node.insert("resolutionMarkers".into(), json!(forks));
        }
        let mut deps: Vec<serde_json::Value> = p.get("dependencies").and_then(|d| d.as_array()).into_iter().flatten().filter_map(|d| edge(d, Default::default())).collect();
        for (extra, list) in p.get("optional-dependencies").and_then(|o| o.as_table()).into_iter().flatten() {
            deps.extend(list.as_array().into_iter().flatten().filter_map(|d| edge(d, [("optional".to_string(), json!(true)), ("extra".to_string(), json!(normalize_name(extra)))].into_iter().collect())));
        }
        for (group, list) in p.get("dev-dependencies").and_then(|o| o.as_table()).into_iter().flatten() {
            let mut extra: serde_json::Map<String, serde_json::Value> = [("kind".to_string(), json!("dev"))].into_iter().collect();
            if group != "dev" {
                extra.insert("group".into(), json!(group));
            }
            deps.extend(list.as_array().into_iter().flatten().filter_map(|d| edge(d, extra.clone())));
        }
        if members.contains(&normalize_name(name)) && !at_root(p) {
            deps.extend(shared_dev.iter().cloned());
        }
        crate::toolchain::sort_edges(&mut deps);
        deps.dedup();
        if !deps.is_empty() {
            node.insert("dependencies".into(), json!(deps));
        }
        out.insert(id, serde_json::Value::Object(node));
    }
    Some(json!({ "roots": roots, "packages": out }))
}

/// The interpreter the workspace uses (`3.13.7`), when it runs.
pub fn python_version(root: &Path) -> Option<String> {
    // (asked once per workspace a run: every project's graph records it)
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, Option<String>>>> = std::sync::OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    cache
        .entry(root.to_path_buf())
        .or_insert_with(|| {
            let out = Command::new(python(root).ok()?).arg("--version").output().ok()?;
            let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
            text.split_whitespace().nth(1).map(String::from)
        })
        .clone()
}
