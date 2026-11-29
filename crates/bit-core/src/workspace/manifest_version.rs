//! A manifest-mode workspace's versions live in its manifests: the `version` of each package.json and
//! Cargo.toml. `bitx tag` starts a package's first tag from it, and writes every tag back into it (and into the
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

/// The version a package's manifest declares: package.json `version`, else Cargo.toml `[package] version`
/// (`version.workspace = true` read from the root's `[workspace.package]`). None without one.
pub fn read(root: &Path, dir: &str) -> Option<String> {
    let d = root.join(dir);
    if let Ok(src) = fs::read_to_string(d.join("package.json")) {
        let pj: Value = serde_json::from_str(src.trim_start_matches('\u{feff}')).ok()?;
        return pj["version"].as_str().filter(|v| !v.is_empty()).map(String::from);
    }
    let src = fs::read_to_string(d.join("Cargo.toml")).ok()?;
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
    /// what wasn't written, and why
    pub notes: Vec<String>,
}

/// The manifest edits for `tagged` (component → its new version): each one's own version, and the ranges the
/// workspace's packages have on it that the new version leaves (`workspace:` and path-only references follow
/// on their own).
pub fn write(root: &Path, bitmap: &BitMap, tagged: &[(ComponentId, String)]) -> Result<Written> {
    let mut out = Written::default();
    let dirs: HashMap<ComponentId, String> = bitmap.entries.iter().map(|e| (e.id(), e.root_dir().to_string())).collect();
    let mut files: BTreeMap<PathBuf, (String, String)> = BTreeMap::new(); // path → (original, edited)
    let load = |p: &Path, files: &mut BTreeMap<PathBuf, (String, String)>| -> Option<String> {
        if let Some((_, e)) = files.get(p) {
            return Some(e.clone());
        }
        let s = fs::read_to_string(p).ok()?;
        files.insert(p.to_path_buf(), (s.clone(), s.clone()));
        Some(s)
    };
    let mut npm_names: HashMap<String, Semver> = HashMap::new();
    let mut crate_names: HashMap<String, Semver> = HashMap::new();
    // crates whose version is the workspace's: written there when they all get the same one
    let mut inherited: Vec<(String, String)> = Vec::new();
    for (id, version) in tagged {
        let (Some(dir), Some(v)) = (dirs.get(id), Semver::parse(version)) else { continue };
        let pj_path = root.join(dir).join("package.json");
        let cargo_path = root.join(dir).join("Cargo.toml");
        if let Some(src) = load(&pj_path, &mut files) {
            let Ok(pj) = serde_json::from_str::<Value>(src.trim_start_matches('\u{feff}')) else { continue };
            if let Some(name) = pj["name"].as_str() {
                npm_names.insert(name.to_string(), v.clone());
            }
            // a package without a version (an app, a private package) stays without one
            if pj["version"].as_str().is_some_and(|old| old != version) {
                let edited = jsonc::set_string(&src, &["version"], version)?;
                files.get_mut(&pj_path).unwrap().1 = edited;
            }
        } else if let Some(src) = load(&cargo_path, &mut files) {
            if let Some(name) = cargo_package_name(&src) {
                crate_names.insert(name, v.clone());
            }
            match cargo_package_version(&src) {
                Some(CargoVersion::Own(old, span)) if old != *version => {
                    files.get_mut(&cargo_path).unwrap().1 = format!("{}{version}{}", &src[..span.0], &src[span.1..]);
                }
                Some(CargoVersion::Inherited) => inherited.push((id.to_string(), version.clone())),
                _ => {}
            }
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
        match (versions.len(), all_tagged, load(&root_toml, &mut files)) {
            (1, true, Some(src)) => {
                let version = versions.into_iter().next().unwrap();
                if let Some((_, span)) = cargo_workspace_version(&src).filter(|(old, _)| old != version) {
                    files.get_mut(&root_toml).unwrap().1 = format!("{}{version}{}", &src[..span.0], &src[span.1..]);
                }
            }
            _ => out.notes.push(format!(
                "Cargo.toml [workspace.package] version not changed: {} inherit it, and the tag gave them different versions (set version in each crate's Cargo.toml to version them apart)",
                inheriting.join(", ")
            )),
        }
    }
    // the ranges the workspace's packages (and its root) have on what was tagged
    let mut dirs_all: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    dirs_all.push(".".into());
    dirs_all.sort();
    dirs_all.dedup();
    if !npm_names.is_empty() {
        for dir in &dirs_all {
            let p = root.join(dir).join("package.json");
            let Some(mut src) = load(&p, &mut files) else { continue };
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
            files.get_mut(&p).unwrap().1 = src;
        }
    }
    if !crate_names.is_empty() {
        for dir in &dirs_all {
            let p = root.join(dir).join("Cargo.toml");
            let Some(src) = load(&p, &mut files) else { continue };
            let edited = cargo_dep_reqs(&src, &crate_names);
            files.get_mut(&p).unwrap().1 = edited;
        }
    }
    out.files = files.into_iter().filter(|(_, (a, b))| a != b).map(|(p, (_, b))| (p, b)).collect();
    Ok(out)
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
        let ws_deps = "[workspace.dependencies]\na = { path = \"a\", version = \"0.2.0\" }\n";
        let crates: HashMap<String, Semver> = [("a".to_string(), sv("0.3.0"))].into_iter().collect();
        assert_eq!(cargo_dep_reqs(ws_deps, &crates), "[workspace.dependencies]\na = { path = \"a\", version = \"0.3.0\" }\n");
    }
}
