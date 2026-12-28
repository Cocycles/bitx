//! `bitx lint` for crates, Python projects and Java/Kotlin modules: each language's own linter, as its repository
//! configures it - never a linter bitx brings.
//!
//! - Rust: `cargo clippy` (its lints are warnings unless the repository's `[lints]` / clippy.toml deny them; a build
//!   error is an error), one run per Cargo workspace.
//! - Python: ruff, when the repository configures it (`[tool.ruff]`, `ruff.toml`) - its findings are errors - or
//!   when it's installed, its default rules as warnings.
//! - Java and Kotlin: what the module's build applies - Maven's checkstyle plugin, Gradle's checkstyle, ktlint or
//!   detekt plugin - through the build tool; a module whose build applies none isn't linted (and is said so).
//!
//! A linter that isn't installed is reported with how to get it; nothing is installed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

use crate::defender::ComponentResult;
use crate::models::ComponentId;
use crate::toolchain::Toolchain;
use crate::workspace::Workspace;

/// What lint did with the core env components it was given.
#[derive(Default)]
pub struct NativeLint {
    pub results: Vec<ComponentResult>,
    /// components no linter ran for, and why (no linter configured, a linter not installed)
    pub skipped: Vec<(ComponentId, String)>,
}

/// Lint the core env components among `ids` (crates, Python projects, Java modules) with their languages' linters.
/// `fix`: the linters' own fixes applied (ruff's `--fix`, clippy's `--fix`), what's left reported.
pub fn lint(ws: &Workspace, ids: &[ComponentId], fix: bool) -> NativeLint {
    let mut out = NativeLint::default();
    let Ok(bitmap) = ws.bitmap() else { return out };
    let mut by_lang: BTreeMap<&'static str, Vec<(ComponentId, String)>> = BTreeMap::new();
    for e in bitmap.entries.iter().filter(|e| ids.contains(&e.id())) {
        if let Some(env) = crate::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir())) {
            by_lang.entry(env.toolchain().name()).or_default().push((e.id(), crate::core_envs::normalize(e.root_dir())));
        }
    }
    for (lang, comps) in by_lang {
        match lang {
            "cargo" => clippy(ws, &comps, fix, &mut out),
            "python" => ruff(ws, &comps, fix, &mut out),
            _ => java(ws, &comps, &mut out),
        }
    }
    out
}

fn result(id: &ComponentId, t: Toolchain, output: String, errors: usize, warnings: usize, fixable: usize, messages: Value) -> ComponentResult {
    ComponentResult {
        id: id.to_string(),
        env: crate::core_envs::env_id(t),
        output,
        errors,
        warnings,
        fixable,
        unformatted: Vec::new(),
        legacy: json!({ "messages": messages, "errorCount": errors, "warningCount": warnings }),
        env_version: String::new(),
        build_lints: None,
    }
}

// ---- Rust ----------------------------------------------------------------------------------------------------------

fn clippy(ws: &Workspace, comps: &[(ComponentId, String)], fix: bool, out: &mut NativeLint) {
    let Some(cargo) = crate::tools::find(crate::tools::Tool::Cargo) else {
        out.skipped.extend(comps.iter().map(|(id, _)| (id.clone(), crate::tools::missing(crate::tools::Tool::Cargo, "linting crates"))));
        return;
    };
    let has_clippy = Command::new(&cargo).args(["clippy", "--version"]).output().is_ok_and(|o| o.status.success());
    if !has_clippy {
        out.skipped.extend(comps.iter().map(|(id, _)| (id.clone(), "clippy isn't installed (rustup component add clippy)".to_string())));
        return;
    }
    // crate name → component, and one run per Cargo workspace (its target directory shared)
    let mut by_root: BTreeMap<PathBuf, Vec<(ComponentId, String)>> = BTreeMap::new();
    for (id, dir) in comps {
        let Some(name) = crate::cargo::crate_name(&ws.root.join(dir)) else { continue };
        let root = cargo_root(&ws.root, &ws.root.join(dir));
        by_root.entry(root).or_default().push((id.clone(), name));
    }
    for (root, crates) in by_root {
        let mut cmd = Command::new(&cargo);
        cmd.args(["clippy", "--message-format=json", "--quiet"]).current_dir(&root);
        if fix {
            // (the developer's own working tree: their uncommitted changes stay theirs, fixed in place)
            cmd.args(["--fix", "--allow-dirty", "--allow-staged"]);
        }
        for (_, name) in &crates {
            cmd.args(["-p", name]);
        }
        let o = match cmd.output() {
            Ok(o) => o,
            Err(e) => {
                out.skipped.extend(crates.iter().map(|(id, _)| (id.clone(), format!("cargo clippy didn't start: {e}"))));
                continue;
            }
        };
        let stderr = String::from_utf8_lossy(&o.stderr).to_string();
        out.results.extend(clippy_results(&String::from_utf8_lossy(&o.stdout), o.status.success(), &stderr, &crates));
    }
}

/// A crate's findings in a clippy run: (rendered output, errors, warnings, fixable, messages).
type ClippyFindings = (String, usize, usize, usize, Vec<Value>);

/// Each crate's result from a clippy run's JSON messages (`stdout`), whether it succeeded and its `stderr`. A crate
/// clippy didn't finish checking - no `compiler-artifact` for one of its own targets in a failed run (its build
/// script failed, a dependency didn't build, a manifest it can't read) - is never reported clean: it failed with
/// clippy's output, whatever the other crates' findings.
fn clippy_results(stdout: &str, success: bool, stderr: &str, crates: &[(ComponentId, String)]) -> Vec<ComponentResult> {
    let mut per: BTreeMap<String, ClippyFindings> = BTreeMap::new();
    let mut checked: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for line in stdout.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        // the crate a message is about: its package id's name (`path+file:///…/money#0.1.0`, `money 0.1.0 (…)`)
        let pkg = v["package_id"].as_str().unwrap_or_default();
        let Some((_, name)) = crates.iter().find(|(_, n)| pkg_name_is(pkg, n)) else { continue };
        if v["reason"] == "compiler-artifact" {
            // (one of its own targets checked - not only its build script compiled)
            if v["target"]["kind"].as_array().is_some_and(|k| k.iter().any(|k| k != "custom-build")) {
                checked.insert(name.clone());
            }
            continue;
        }
        if v["reason"] != "compiler-message" {
            continue;
        }
        let level = v["message"]["level"].as_str().unwrap_or_default();
        if !matches!(level, "warning" | "error") || v["message"]["message"].as_str().is_some_and(|m| m.contains("warnings emitted") || m.contains("warning emitted") || m.starts_with("aborting due to")) {
            continue;
        }
        let e = per.entry(name.clone()).or_default();
        e.0.push_str(v["message"]["rendered"].as_str().unwrap_or_default());
        if level == "error" {
            e.1 += 1;
        } else {
            e.2 += 1;
        }
        if v["message"]["children"].as_array().is_some_and(|c| c.iter().any(|c| c["spans"].as_array().is_some_and(|s| s.iter().any(|s| s["suggested_replacement"].is_string())))) {
            e.3 += 1;
        }
        e.4.push(json!({ "level": level, "message": v["message"]["message"], "code": v["message"]["code"]["code"] }));
    }
    crates
        .iter()
        .map(|(id, name)| {
            let (output, errors, warnings, fixable, mut messages) = per.remove(name).unwrap_or_default();
            if !success && errors == 0 && !checked.contains(name) {
                messages.push(json!({ "level": "error", "message": "cargo clippy didn't finish checking it" }));
                return result(id, Toolchain::Cargo, format!("{output}{}", tail(stderr)), 1, warnings, fixable, Value::Array(messages));
            }
            result(id, Toolchain::Cargo, output, errors, warnings, fixable, Value::Array(messages))
        })
        .collect()
}

fn pkg_name_is(package_id: &str, name: &str) -> bool {
    // `path+file:///a/b/money#0.1.0`, `path+file:///a/b/x#money@0.1.0`, legacy `money 0.1.0 (path+file://…)`
    if package_id.split_whitespace().next() == Some(name) && package_id.contains(' ') {
        return true;
    }
    let tail = package_id.rsplit('/').next().unwrap_or(package_id);
    let (base, frag) = tail.split_once('#').unwrap_or((tail, ""));
    let frag_name = frag.split('@').next().unwrap_or("");
    if frag.contains('@') { frag_name == name } else { base == name || base.replace('-', "_") == name.replace('-', "_") }
}

/// The Cargo workspace a crate builds in: the nearest Cargo.toml with `[workspace]` above it (up to the
/// workspace root), else the crate's own folder.
fn cargo_root(ws_root: &Path, dir: &Path) -> PathBuf {
    for anc in dir.ancestors() {
        if std::fs::read_to_string(anc.join("Cargo.toml")).is_ok_and(|s| s.lines().any(|l| l.trim() == "[workspace]")) {
            return anc.to_path_buf();
        }
        if anc == ws_root {
            break;
        }
    }
    dir.to_path_buf()
}

// ---- Python --------------------------------------------------------------------------------------------------------

/// Whether the repository configures ruff for a project: its own pyproject's `[tool.ruff]`, a ruff.toml in it or
/// above it, the root pyproject's.
fn ruff_configured(ws_root: &Path, dir: &Path) -> bool {
    for anc in dir.ancestors() {
        if anc.join("ruff.toml").is_file() || anc.join(".ruff.toml").is_file() {
            return true;
        }
        if crate::python::read_pyproject(anc).is_some_and(|v| v.get("tool").and_then(|t| t.get("ruff")).is_some()) {
            return true;
        }
        if anc == ws_root {
            break;
        }
    }
    false
}

fn ruff_binary(ws_root: &Path) -> Option<PathBuf> {
    let venv = ws_root.join(".venv").join(if cfg!(windows) { "Scripts/ruff.exe" } else { "bin/ruff" });
    if venv.is_file() {
        return Some(venv);
    }
    crate::platform::which("ruff")
}

fn ruff(ws: &Workspace, comps: &[(ComponentId, String)], fix: bool, out: &mut NativeLint) {
    let Some(ruff) = ruff_binary(&ws.root) else {
        for (id, dir) in comps {
            let why = if ruff_configured(&ws.root, &ws.root.join(dir)) {
                "its repository configures ruff, which isn't installed (pip install ruff, uv tool install ruff, brew install ruff)"
            } else {
                "no Python linter configured or installed (ruff: pip install ruff, uv tool install ruff, brew install ruff)"
            };
            out.skipped.push((id.clone(), why.to_string()));
        }
        return;
    };
    let mut cmd = Command::new(&ruff);
    cmd.args(["check", "--output-format", "json", "--no-cache", "--exit-zero"]).current_dir(&ws.root);
    if fix {
        cmd.arg("--fix");
    }
    for (_, dir) in comps {
        cmd.arg(if dir.is_empty() { "." } else { dir });
    }
    let o = match cmd.output() {
        Ok(o) => o,
        Err(e) => {
            out.skipped.extend(comps.iter().map(|(id, _)| (id.clone(), format!("ruff didn't start: {e}"))));
            return;
        }
    };
    // (--exit-zero: a non-zero exit is ruff itself failing - a config it can't read - never "clean")
    if !o.status.success() {
        let why = tail(&String::from_utf8_lossy(&o.stderr));
        for (id, _) in comps {
            out.results.push(result(id, Toolchain::Python, why.clone(), 1, 0, 0, json!([{ "message": "ruff failed" }])));
        }
        return;
    }
    let findings: Vec<Value> = serde_json::from_slice(&o.stdout).unwrap_or_default();
    for (id, dir) in comps {
        let abs = ws.root.join(dir);
        // configured by the repository: its findings fail lint; ruff's defaults on a project that never asked for
        // them: warnings
        let errors_count = ruff_configured(&ws.root, &abs);
        let mine: Vec<&Value> = findings.iter().filter(|f| f["filename"].as_str().is_some_and(|p| Path::new(p).starts_with(&abs))).collect();
        let mut output = String::new();
        let mut fixable = 0;
        for f in &mine {
            let file = f["filename"].as_str().map(|p| Path::new(p).strip_prefix(&ws.root).map(|r| r.display().to_string()).unwrap_or_else(|_| p.to_string())).unwrap_or_default();
            output.push_str(&format!("{file}:{}:{}: {} {}\n", f["location"]["row"], f["location"]["column"], f["code"].as_str().unwrap_or(""), f["message"].as_str().unwrap_or("")));
            if !f["fix"].is_null() {
                fixable += 1;
            }
        }
        let (errors, warnings) = if errors_count { (mine.len(), 0) } else { (0, mine.len()) };
        out.results.push(result(id, Toolchain::Python, output, errors, warnings, fixable, Value::Array(mine.into_iter().cloned().collect())));
    }
}

// ---- Java / Kotlin -------------------------------------------------------------------------------------------------

/// The lint tasks a module's build applies: (what runs, how its findings are told).
fn java_linters(ws_root: &Path, dir: &Path) -> Vec<&'static str> {
    let mut out = Vec::new();
    if let Some(pom) = crate::java::read_pom(dir) {
        let root_plugins = crate::java::build_root(ws_root, dir).and_then(|r| crate::java::read_pom(&r)).map(|p| p.plugins).unwrap_or_default();
        if pom.plugins.iter().chain(root_plugins.iter()).any(|p| p == "maven-checkstyle-plugin") {
            out.push("checkstyle");
        }
        return out;
    }
    let read = |d: &Path| crate::java::gradle_build_file(d).and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let build = format!("{}\n{}", read(dir), crate::java::build_root(ws_root, dir).map(|r| read(&r)).unwrap_or_default());
    if build.contains("checkstyle") {
        out.push("checkstyle");
    }
    if build.contains("ktlint") {
        out.push("ktlint");
    }
    if build.contains("detekt") {
        out.push("detekt");
    }
    out
}

fn java(ws: &Workspace, comps: &[(ComponentId, String)], out: &mut NativeLint) {
    for (id, dir) in comps {
        let abs = ws.root.join(dir);
        let linters = java_linters(&ws.root, &abs);
        if linters.is_empty() {
            out.skipped.push((id.clone(), "its build applies no linter (checkstyle, ktlint, detekt)".into()));
            continue;
        }
        let Some(root) = crate::java::build_root(&ws.root, &abs) else { continue };
        let rel = abs.strip_prefix(&root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let rel = if rel.is_empty() { ".".to_string() } else { rel };
        let maven = root.join(crate::java::POM).is_file();
        let mut cmd = match crate::java::command(&root, if maven { crate::java::BuildTool::Maven } else { crate::java::BuildTool::Gradle }) {
            Ok(c) => c,
            Err(e) => {
                out.skipped.push((id.clone(), format!("{e:#}")));
                continue;
            }
        };
        if maven {
            cmd.args(["checkstyle:check", "-pl", &rel]);
        } else {
            let tasks: Vec<String> = linters
                .iter()
                .map(|l| match *l {
                    "checkstyle" => "checkstyleMain",
                    "ktlint" => "ktlintCheck",
                    _ => "detekt",
                })
                .flat_map(|t| crate::java::tasks(&root, &[rel.clone()], t))
                .collect();
            cmd.args(tasks).arg("--continue");
        }
        let o = match cmd.output() {
            Ok(o) => o,
            Err(e) => {
                out.skipped.push((id.clone(), format!("the build tool didn't start: {e}")));
                continue;
            }
        };
        let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        // checkstyle's `[ERROR] File.java:[3,1] …` / `[WARN] File.java:[3,1] …`; ktlint's and detekt's `File.kt:3:1: …`
        let errors = text.lines().filter(|l| l.contains("[ERROR]") && finding_at(l)).count();
        let warnings = text.lines().filter(|l| (l.contains("[WARN") && finding_at(l)) || (!l.contains('[') && finding_at(l))).count();
        let errors = if !o.status.success() && errors == 0 && warnings == 0 { 1 } else { errors };
        let findings: Vec<&str> = text.lines().filter(|l| l.contains(".java") || l.contains(".kt")).take(200).collect();
        // (the build tool failed before linting - a pom it can't read, a plugin it can't fetch: its last lines say why)
        let output = if !findings.is_empty() {
            findings.join("\n") + "\n"
        } else if !o.status.success() {
            let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty() && !l.contains("[Help ") && !l.contains("re-run Maven") && !l.contains("-e switch")).collect();
            lines[lines.len().saturating_sub(12)..].join("\n") + "\n"
        } else {
            String::new()
        };
        out.results.push(result(id, Toolchain::Java, output, errors, warnings, 0, json!(linters)));
    }
}

/// A linter's finding line: a `.java` / `.kt` file followed by its line (`:[3,1]` checkstyle's, `:3:1` ktlint's and
/// detekt's) - not any line naming a source file.
fn finding_at(line: &str) -> bool {
    [".java:", ".kt:"].iter().any(|ext| {
        line.match_indices(ext).any(|(i, _)| {
            let rest = &line[i + ext.len()..];
            let rest = rest.strip_prefix('[').unwrap_or(rest);
            rest.chars().next().is_some_and(|c| c.is_ascii_digit())
        })
    })
}

/// A tool's output, its last lines (what it said when it failed).
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(12)..].join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finding_names_its_file_and_line() {
        assert!(finding_at("[WARN] src/main/java/A.java:[3,1] (javadoc) Missing"));
        assert!(finding_at("src/main/kotlin/A.kt:3:1: Unexpected blank line"));
        assert!(!finding_at("Compiling src/main/java/A.java: done"));
        assert!(!finding_at("> Task :app:compileKotlin (A.kt: up to date)"));
    }

    #[test]
    fn a_crate_clippy_didnt_finish_is_never_clean() {
        // `bad`'s build script fails while `good` checks with a warning: the run fails, only `good` was checked
        let crates = vec![(ComponentId::new("acme.rs", "good"), "good".to_string()), (ComponentId::new("acme.rs", "bad"), "bad".to_string())];
        let stdout = [
            r#"{"reason":"compiler-artifact","package_id":"path+file:///w/bad#0.1.0","target":{"kind":["custom-build"],"name":"build-script-build"},"fresh":false}"#,
            r#"{"reason":"compiler-message","package_id":"path+file:///w/good#0.1.0","message":{"level":"warning","message":"unused variable: `x`","rendered":"warning: unused variable: `x`\n","code":{"code":"unused_variables"},"children":[]}}"#,
            r#"{"reason":"compiler-message","package_id":"path+file:///w/good#0.1.0","message":{"level":"warning","message":"1 warning emitted","rendered":"","code":null,"children":[]}}"#,
            r#"{"reason":"compiler-artifact","package_id":"path+file:///w/good#0.1.0","target":{"kind":["lib"],"name":"good"},"fresh":false}"#,
            r#"{"reason":"build-finished","success":false}"#,
        ]
        .join("\n");
        let stderr = "error: failed to run custom build command for `bad v0.1.0 (/w/bad)`\n";
        let r = clippy_results(&stdout, false, stderr, &crates);
        assert_eq!((r[0].errors, r[0].warnings), (0, 1), "good: its warning, checked");
        assert_eq!((r[1].errors, r[1].warnings), (1, 0), "bad: failed, never 0 errors");
        assert!(r[1].output.contains("failed to run custom build command"), "{}", r[1].output);
        // a run that succeeded: every crate as its findings say
        let ok = [stdout.lines().nth(1).unwrap(), r#"{"reason":"build-finished","success":true}"#].join("\n");
        let r = clippy_results(&ok, true, "", &crates);
        assert_eq!((r[0].errors, r[0].warnings, r[1].errors, r[1].warnings), (0, 1, 0, 0));
        // a run that failed before checking anything (a manifest it can't read): each crate failed
        let r = clippy_results("", false, "error: failed to parse manifest\n", &crates);
        assert!(r.iter().all(|r| r.errors == 1 && r.output.contains("failed to parse manifest")));
    }

    #[test]
    fn package_ids_name_their_crate() {
        assert!(pkg_name_is("path+file:///a/b/money#0.1.0", "money"));
        assert!(pkg_name_is("path+file:///a/b/crates/x#money@0.1.0", "money"));
        assert!(pkg_name_is("money 0.1.0 (path+file:///a/b/money)", "money"));
        assert!(!pkg_name_is("path+file:///a/b/money#0.1.0", "mon"));
        assert!(pkg_name_is("path+file:///a/b/bit-core#0.1.0", "bit-core"));
    }
}
